//! `KubeReactor` against a fake API server that answers 503 wherever it is told to, as an
//! APIService whose backend is gone does.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use jig_core::{kube_reactor::KubeReactor, reactor::Reactor};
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

/// Serves `/api`, `/apis` and the ZooKeeper group when `lists` is true and 503 for every other path, one request per
/// connection. Returns the URL and the number of requests answered so far.
async fn fake_api_server(lists: bool) -> (String, Arc<AtomicUsize>) {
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
            let path = request
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .split('?')
                .next()
                .unwrap_or_default()
                .to_string();
            let (status, body) = match path.as_str() {
                "/api" if lists => ("200 OK", CORE),
                "/apis" if lists => ("200 OK", GROUPS),
                "/apis/zookeeper.stackable.tech/v1alpha1" if lists => ("200 OK", ZOOKEEPER),
                _ => ("503 Service Unavailable", UNAVAILABLE),
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    (url, requests)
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
