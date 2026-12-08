//! `KubeReactor` against a fake API server that answers 503 wherever it is told to, as an
//! APIService whose backend is gone does, and 404 where a test says.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use jig_core::{
    kube_reactor::KubeReactor,
    reactor::{KindRef, Reactor, ResourceRef},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

const CORE: &str = r#"{"kind":"APIVersions","versions":["v1"],"serverAddressByClientCIDRs":[]}"#;
const GROUPS: &str = r#"{"kind":"APIGroupList","apiVersion":"v1","groups":[
  {"name":"broken.example.com","versions":[{"groupVersion":"broken.example.com/v1alpha1","version":"v1alpha1"}],"preferredVersion":{"groupVersion":"broken.example.com/v1alpha1","version":"v1alpha1"}},
  {"name":"zookeeper.stackable.tech","versions":[{"groupVersion":"zookeeper.stackable.tech/v1alpha1","version":"v1alpha1"}],"preferredVersion":{"groupVersion":"zookeeper.stackable.tech/v1alpha1","version":"v1alpha1"}}
]}"#;
const ZOOKEEPER: &str = r#"{"kind":"APIResourceList","apiVersion":"v1","groupVersion":"zookeeper.stackable.tech/v1alpha1","resources":[{"name":"zookeeperclusters","singularName":"zookeepercluster","namespaced":true,"kind":"ZookeeperCluster","verbs":["delete","deletecollection","get","list","patch","create","update","watch"]}]}"#;
const UNAVAILABLE: &str = r#"{"kind":"Status","apiVersion":"v1","status":"Failure","message":"service unavailable","reason":"ServiceUnavailable","code":503}"#;

/// `NotFound` for an object, as the API server answers for a name it does not have.
const NOT_FOUND: &str = r#"{"kind":"Status","apiVersion":"v1","status":"Failure","message":"zookeeperclusters \"zk\" not found","reason":"NotFound","code":404}"#;
const INVALID: &str = r#"{"kind":"Status","apiVersion":"v1","status":"Failure","message":"spec.replicas: Invalid value: -1","reason":"Invalid","code":422}"#;
const FORBIDDEN: &str = r#"{"kind":"Status","apiVersion":"v1","status":"Failure","message":"zookeeperclusters \"zk\" is forbidden","reason":"Forbidden","code":403}"#;
/// A 404 that is not a `NotFound` status, as for a path the API server no longer serves.
const NO_ROUTE: &str = "404 page not found";
const ZK_PATH: &str = "/apis/zookeeper.stackable.tech/v1alpha1/namespaces/ns/zookeeperclusters/zk";
const ZK_DISCOVERY: &str = "/apis/zookeeper.stackable.tech/v1alpha1";

/// What the fake server answers a method and path with, or `None` for its default.
type Answer = fn(&str, &str) -> Option<(&'static str, &'static str)>;

/// Serves `/api`, `/apis` and the ZooKeeper group when `lists` is true and 503 for every other path, one request per
/// connection. Returns the URL and the number of requests answered so far.
async fn fake_api_server(lists: bool) -> (String, Arc<AtomicUsize>) {
    let (url, requests, _) = fake_api_server_answering(lists, |_, _| None).await;
    (url, requests)
}

/// [`fake_api_server`] with `answer` consulted first. Also returns every request as
/// `METHOD path`, in order.
async fn fake_api_server_answering(
    lists: bool,
    answer: Answer,
) -> (String, Arc<AtomicUsize>, Arc<std::sync::Mutex<Vec<String>>>) {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = log.clone();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a local port must be free");
    let url = format!("http://{}", listener.local_addr().expect("bound"));
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut buffer = vec![0; 8192];
            let mut read = 0;
            while !buffer[..read].windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buffer[read..]).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => read += n,
                }
            }
            counter.fetch_add(1, Ordering::SeqCst);
            let request = String::from_utf8_lossy(&buffer[..read]);
            let method = request.split_whitespace().next().unwrap_or_default();
            let path = request
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .split('?')
                .next()
                .unwrap_or_default()
                .to_string();
            seen.lock()
                .expect("the lock must not be poisoned")
                .push(format!("{method} {path}"));
            let (status, body) = match (answer(method, &path), path.as_str()) {
                (Some(answered), _) => answered,
                (None, "/api") if lists => ("200 OK", CORE),
                (None, "/apis") if lists => ("200 OK", GROUPS),
                (None, ZK_DISCOVERY) if lists => ("200 OK", ZOOKEEPER),
                (None, _) => ("503 Service Unavailable", UNAVAILABLE),
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    (url, requests, log)
}

fn zk() -> ResourceRef {
    ResourceRef {
        kind: KindRef::new("zookeeper.stackable.tech/v1alpha1", "ZookeeperCluster"),
        name: "zk".to_string(),
    }
}

fn discoveries(log: &std::sync::Mutex<Vec<String>>) -> usize {
    log.lock()
        .expect("the lock must not be poisoned")
        .iter()
        .filter(|request| *request == &format!("GET {ZK_DISCOVERY}"))
        .count()
}

/// An assertion polls through "not found" for as long as an object takes to appear, so the message
/// is the short one the failure report shows.
#[tokio::test]
async fn getting_an_object_that_is_not_there_says_so_briefly() {
    let (url, _, _) = fake_api_server_answering(true, |method, path| {
        (method == "GET" && path == ZK_PATH).then_some(("404 Not Found", NOT_FOUND))
    })
    .await;

    let error = reactor(&url)
        .get(
            "ns",
            "zookeeper.stackable.tech/v1alpha1",
            "ZookeeperCluster",
            "zk",
        )
        .await
        .unwrap_err();

    assert_eq!(format!("{error:#}"), "ZookeeperCluster/zk not found");
}

/// A 404 that is not `NotFound` means the cached discovery is stale, so the kind is looked up again.
#[tokio::test]
async fn getting_through_a_path_the_server_no_longer_serves_rediscovers_the_kind() {
    let (url, _, log) = fake_api_server_answering(true, |method, path| {
        (method == "GET" && path == ZK_PATH).then_some(("404 Not Found", NO_ROUTE))
    })
    .await;

    let error = reactor(&url)
        .get(
            "ns",
            "zookeeper.stackable.tech/v1alpha1",
            "ZookeeperCluster",
            "zk",
        )
        .await
        .unwrap_err();

    assert!(
        format!("{error:#}").starts_with("failed to get ZookeeperCluster/zk"),
        "{error:#}"
    );
    assert_eq!(discoveries(&log), 2, "{:?}", log.lock().unwrap());
}

#[tokio::test]
async fn patching_an_object_that_is_not_there_says_so_briefly() {
    let (url, _, _) = fake_api_server_answering(true, |method, path| {
        (method == "PATCH" && path == ZK_PATH).then_some(("404 Not Found", NOT_FOUND))
    })
    .await;
    let patch = yaml_serde::from_str(
        "apiVersion: zookeeper.stackable.tech/v1alpha1\nkind: ZookeeperCluster\nmetadata:\n  name: zk\nspec:\n  clusterOperation:\n    stopped: true\n",
    )
    .unwrap();

    let error = reactor(&url).patch("ns", &patch).await.unwrap_err();

    assert_eq!(
        format!("{error:#}"),
        "ZookeeperCluster/zk not found, so there is nothing to patch"
    );
}

/// The API server's message is what a reader needs. kube's own Display repeats it and appends a
/// Debug dump of the whole `Status`.
#[tokio::test]
async fn a_rejected_apply_or_patch_reads_as_the_api_servers_message() {
    let (url, _, _) = fake_api_server_answering(true, |method, path| {
        (method == "PATCH" && path == ZK_PATH).then_some(("422 Unprocessable Entity", INVALID))
    })
    .await;
    let object = yaml_serde::from_str(
        "apiVersion: zookeeper.stackable.tech/v1alpha1\nkind: ZookeeperCluster\nmetadata:\n  name: zk\nspec:\n  replicas: -1\n",
    )
    .unwrap();
    let reactor = reactor(&url);

    let applied = reactor.apply("ns", &object).await.unwrap_err();
    let patched = reactor.patch("ns", &object).await.unwrap_err();

    assert_eq!(
        format!("{applied:#}"),
        "failed to apply ZookeeperCluster/zk: spec.replicas: Invalid value: -1"
    );
    assert_eq!(
        format!("{patched:#}"),
        "failed to patch ZookeeperCluster/zk: spec.replicas: Invalid value: -1"
    );
}

#[tokio::test]
async fn a_refused_get_reads_as_the_api_servers_message() {
    let (url, _, _) = fake_api_server_answering(true, |method, path| {
        (method == "GET" && path == ZK_PATH).then_some(("403 Forbidden", FORBIDDEN))
    })
    .await;

    let error = reactor(&url)
        .get(
            "ns",
            "zookeeper.stackable.tech/v1alpha1",
            "ZookeeperCluster",
            "zk",
        )
        .await
        .unwrap_err();

    assert_eq!(
        format!("{error:#}"),
        "failed to get ZookeeperCluster/zk: zookeeperclusters \"zk\" is forbidden"
    );
}

/// The API server sets apiVersion and kind on the list and not on its items, so `list` fills them
/// in, as every assertion matches both.
#[tokio::test]
async fn a_listed_object_carries_its_type() {
    let (url, _, _) = fake_api_server_answering(true, |method, path| {
        (method == "GET"
            && path == "/apis/zookeeper.stackable.tech/v1alpha1/namespaces/ns/zookeeperclusters")
            .then_some((
                "200 OK",
                r#"{"kind":"ZookeeperClusterList","apiVersion":"zookeeper.stackable.tech/v1alpha1","metadata":{},"items":[{"metadata":{"name":"zk"}}]}"#,
            ))
    })
    .await;

    let listed = reactor(&url)
        .list(
            "ns",
            "zookeeper.stackable.tech/v1alpha1",
            "ZookeeperCluster",
            None,
        )
        .await
        .expect("the list must succeed");

    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].get("apiVersion").and_then(|v| v.as_str()),
        Some("zookeeper.stackable.tech/v1alpha1")
    );
    assert_eq!(
        listed[0].get("kind").and_then(|v| v.as_str()),
        Some("ZookeeperCluster")
    );
}

/// Owner-reference GC runs concurrently with teardown, so an object already gone is success.
#[tokio::test]
async fn deleting_an_object_already_gone_succeeds() {
    let (url, _, _) = fake_api_server_answering(true, |method, path| {
        (method == "DELETE" && path == ZK_PATH).then_some(("404 Not Found", NOT_FOUND))
    })
    .await;

    reactor(&url).delete("ns", &zk()).await.unwrap();
}

/// Not "already gone": the request never reached an object, which is how a cluster-scoped object
/// addressed through a namespace looks, and treating it as success leaves the object behind.
#[tokio::test]
async fn deleting_through_a_path_the_server_does_not_serve_fails() {
    let (url, _, log) = fake_api_server_answering(true, |method, path| {
        (method == "DELETE" && path == ZK_PATH).then_some(("404 Not Found", NO_ROUTE))
    })
    .await;

    let error = reactor(&url).delete("ns", &zk()).await.unwrap_err();

    assert!(
        format!("{error:#}").starts_with("failed to delete ZookeeperCluster/zk: "),
        "{error:#}"
    );
    assert_eq!(discoveries(&log), 2, "{:?}", log.lock().unwrap());
}

/// A namespace someone else deleted is gone, which is what teardown wanted.
#[tokio::test]
async fn deleting_a_namespace_already_gone_succeeds() {
    let (url, _, _) = fake_api_server_answering(true, |method, path| {
        (method == "DELETE" && path == "/api/v1/namespaces/jig-gone").then_some((
            "404 Not Found",
            r#"{"kind":"Status","apiVersion":"v1","status":"Failure","message":"namespaces \"jig-gone\" not found","reason":"NotFound","code":404}"#,
        ))
    })
    .await;

    reactor(&url).delete_namespace("jig-gone").await.unwrap();
}

#[tokio::test]
async fn an_object_that_is_not_there_does_not_exist() {
    let (url, _, _) = fake_api_server_answering(true, |method, path| {
        (method == "GET" && path == ZK_PATH).then_some(("404 Not Found", NOT_FOUND))
    })
    .await;

    let exists = reactor(&url)
        .resource_exists(
            "ns",
            "zookeeper.stackable.tech/v1alpha1",
            "ZookeeperCluster",
            "zk",
        )
        .await
        .unwrap();

    assert!(!exists);
}

/// An `absent` assertion must not pass because the API server did not answer.
#[tokio::test]
async fn an_object_the_server_cannot_answer_for_is_an_error_not_absent() {
    let (url, _, _) = fake_api_server_answering(true, |_, _| None).await;

    let result = reactor(&url)
        .resource_exists(
            "ns",
            "zookeeper.stackable.tech/v1alpha1",
            "ZookeeperCluster",
            "zk",
        )
        .await;

    assert!(result.is_err(), "{result:?}");
}

fn reactor(url: &str) -> KubeReactor {
    let config = kube::Config::new(url.parse().expect("the fixture must be valid"));
    KubeReactor::from_config(config).expect("an offline client must be buildable")
}

#[tokio::test]
async fn api_groups_does_not_ask_a_group_for_its_resources() {
    let (url, _) = fake_api_server(true).await;

    let groups = tokio::time::timeout(Duration::from_secs(20), reactor(&url).api_groups())
        .await
        .expect("listing the groups must not wait on a group that answers 503")
        .expect("a group that answers 503 must not fail the listing");

    assert_eq!(
        groups,
        [
            "v1",
            "broken.example.com/v1alpha1",
            "zookeeper.stackable.tech/v1alpha1"
        ]
    );
}

#[tokio::test]
async fn discover_kinds_asks_only_the_matching_groups() {
    let (url, _) = fake_api_server(true).await;

    let kinds = tokio::time::timeout(
        Duration::from_secs(20),
        reactor(&url).discover_kinds("stackable.tech"),
    )
    .await
    .expect("discovery must not wait on a group that answers 503")
    .expect("a non-matching group that answers 503 must not fail discovery");

    assert_eq!(kinds.len(), 1, "{kinds:?}");
    assert_eq!(kinds[0].kind, "ZookeeperCluster");
}

#[tokio::test]
async fn a_request_answered_with_503_gives_up_within_seconds() {
    let (url, requests) = fake_api_server(false).await;
    let start = Instant::now();

    let result = tokio::time::timeout(Duration::from_secs(20), reactor(&url).api_groups())
        .await
        .expect("a 503 must not be retried for minutes");

    assert!(result.is_err());
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(
        requests.load(Ordering::SeqCst),
        4,
        "one request and three retries"
    );
}

/// A group that prefers a version serving only some of its kinds, as trino.stackable.tech does.
const TRINO_GROUPS: &str = r#"{"kind":"APIGroupList","apiVersion":"v1","groups":[
  {"name":"trino.stackable.tech","versions":[{"groupVersion":"trino.stackable.tech/v1alpha2","version":"v1alpha2"},{"groupVersion":"trino.stackable.tech/v1alpha1","version":"v1alpha1"}],"preferredVersion":{"groupVersion":"trino.stackable.tech/v1alpha2","version":"v1alpha2"}}
]}"#;
const TRINO_V1ALPHA2: &str = r#"{"kind":"APIResourceList","apiVersion":"v1","groupVersion":"trino.stackable.tech/v1alpha2","resources":[{"name":"trinocatalogs","singularName":"trinocatalog","namespaced":true,"kind":"TrinoCatalog","verbs":["delete","deletecollection","get","list","patch","create","update","watch"]}]}"#;
const TRINO_V1ALPHA1: &str = r#"{"kind":"APIResourceList","apiVersion":"v1","groupVersion":"trino.stackable.tech/v1alpha1","resources":[{"name":"trinoclusters","singularName":"trinocluster","namespaced":true,"kind":"TrinoCluster","verbs":["delete","deletecollection","get","list","patch","create","update","watch"]},{"name":"trinocatalogs","singularName":"trinocatalog","namespaced":true,"kind":"TrinoCatalog","verbs":["delete","deletecollection","get","list","patch","create","update","watch"]}]}"#;
const CORE_V1_EMPTY: &str =
    r#"{"kind":"APIResourceList","apiVersion":"v1","groupVersion":"v1","resources":[]}"#;
const TRINO_CLUSTERS: &str = r#"{"kind":"TrinoClusterList","apiVersion":"trino.stackable.tech/v1alpha1","metadata":{"resourceVersion":"1"},"items":[{"apiVersion":"trino.stackable.tech/v1alpha1","kind":"TrinoCluster","metadata":{"name":"trino","namespace":"ns"}}]}"#;
const NO_TRINO_CATALOGS: &str = r#"{"kind":"TrinoCatalogList","apiVersion":"trino.stackable.tech/v1alpha2","metadata":{"resourceVersion":"1"},"items":[]}"#;

fn trino_answer(method: &str, path: &str) -> Option<(&'static str, &'static str)> {
    if method != "GET" {
        return None;
    }
    match path {
        "/apis" => Some(("200 OK", TRINO_GROUPS)),
        "/api/v1" => Some(("200 OK", CORE_V1_EMPTY)),
        "/apis/trino.stackable.tech/v1alpha2" => Some(("200 OK", TRINO_V1ALPHA2)),
        "/apis/trino.stackable.tech/v1alpha1" => Some(("200 OK", TRINO_V1ALPHA1)),
        "/apis/trino.stackable.tech/v1alpha1/namespaces/ns/trinoclusters" => {
            Some(("200 OK", TRINO_CLUSTERS))
        }
        "/apis/trino.stackable.tech/v1alpha2/namespaces/ns/trinocatalogs" => {
            Some(("200 OK", NO_TRINO_CATALOGS))
        }
        _ => None,
    }
}

/// The same group as aggregated discovery describes it, as an API server from 1.26 on answers a
/// full discovery. The first version listed is the preferred one.
const TRINO_AGGREGATED: &str = r#"{"kind":"APIGroupDiscoveryList","apiVersion":"apidiscovery.k8s.io/v2","metadata":{},"items":[
  {"metadata":{"name":"trino.stackable.tech"},"versions":[
    {"version":"v1alpha2","freshness":"Current","resources":[{"resource":"trinocatalogs","responseKind":{"group":"trino.stackable.tech","version":"v1alpha2","kind":"TrinoCatalog"},"scope":"Namespaced","singularResource":"trinocatalog","verbs":["delete","get","list"]}]},
    {"version":"v1alpha1","freshness":"Current","resources":[
      {"resource":"trinoclusters","responseKind":{"group":"trino.stackable.tech","version":"v1alpha1","kind":"TrinoCluster"},"scope":"Namespaced","singularResource":"trinocluster","verbs":["delete","get","list"]},
      {"resource":"trinocatalogs","responseKind":{"group":"trino.stackable.tech","version":"v1alpha1","kind":"TrinoCatalog"},"scope":"Namespaced","singularResource":"trinocatalog","verbs":["delete","get","list"]}]}
  ]}
]}"#;
const CORE_AGGREGATED: &str = r#"{"kind":"APIGroupDiscoveryList","apiVersion":"apidiscovery.k8s.io/v2","metadata":{},"items":[]}"#;

fn trino_answer_aggregated(method: &str, path: &str) -> Option<(&'static str, &'static str)> {
    match (method, path) {
        ("GET", "/apis") => Some(("200 OK", TRINO_AGGREGATED)),
        ("GET", "/api") => Some(("200 OK", CORE_AGGREGATED)),
        _ => trino_answer(method, path),
    }
}

/// Teardown and `jig cleanup` delete the Stackable objects of every kind this returns, so a kind
/// the preferred version does not serve would be left to its operator, which recreates what the
/// sweep deletes.
#[tokio::test]
async fn discover_kinds_includes_a_kind_the_preferred_version_does_not_serve() {
    let (url, _, _) = fake_api_server_answering(true, trino_answer).await;

    let mut kinds = reactor(&url)
        .discover_kinds("stackable.tech")
        .await
        .expect("discovery must succeed");
    kinds.sort_by(|a, b| a.kind.cmp(&b.kind));

    assert_eq!(
        kinds,
        [
            KindRef::new("trino.stackable.tech/v1alpha2", "TrinoCatalog"),
            KindRef::new("trino.stackable.tech/v1alpha1", "TrinoCluster"),
        ]
    );
}

/// What decides whether a kept namespace is empty, and what `--dump-dir` saves, reads the same
/// kinds.
#[tokio::test]
async fn namespace_contents_lists_a_kind_the_preferred_version_does_not_serve() {
    let (url, _, _) = fake_api_server_answering(true, trino_answer_aggregated).await;

    let contents = reactor(&url)
        .namespace_contents("ns")
        .await
        .expect("listing must succeed");

    assert_eq!(contents, ["TrinoCluster/trino"]);
}
