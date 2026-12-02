//! An API server that holds nothing, so `jig run` can run a case of `run:` steps end to end.
//!
//! Every list is empty, every named object is `NotFound`, a write answers with what it was sent,
//! and a delete succeeds. A teardown therefore finds nothing left and ends at once. The server
//! records each request, which is how a test sees which cases created a namespace.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// A resource's plural, its kind, and whether it is namespaced.
type Resource = (&'static str, &'static str, bool);

/// Served by discovery, so jig finds every kind it asks for before or after a case.
const RESOURCES: &[(&str, &[Resource])] = &[
    (
        "v1",
        &[
            ("namespaces", "Namespace", false),
            ("pods", "Pod", true),
            ("events", "Event", true),
            ("configmaps", "ConfigMap", true),
            ("secrets", "Secret", true),
            ("services", "Service", true),
            ("serviceaccounts", "ServiceAccount", true),
        ],
    ),
    (
        "apps/v1",
        &[
            ("deployments", "Deployment", true),
            ("statefulsets", "StatefulSet", true),
            ("daemonsets", "DaemonSet", true),
            ("replicasets", "ReplicaSet", true),
        ],
    ),
    ("batch/v1", &[("jobs", "Job", true)]),
    ("coordination.k8s.io/v1", &[("leases", "Lease", true)]),
    (
        "apiextensions.k8s.io/v1",
        &[(
            "customresourcedefinitions",
            "CustomResourceDefinition",
            false,
        )],
    ),
];

pub struct FakeCluster {
    pub kubeconfig: PathBuf,
    requests: Arc<Mutex<Vec<String>>>,
}

impl FakeCluster {
    /// `name` keeps the kubeconfig of one test apart from another's.
    pub fn start(name: &str) -> Self {
        Self::start_hanging(name, None)
    }

    /// Like [`Self::start`], but a request whose `METHOD path` starts with `hang_on` is recorded
    /// and never answered.
    #[allow(
        dead_code,
        reason = "not every test crate that includes this module starts one"
    )]
    pub fn start_hanging(name: &str, hang_on: Option<&'static str>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port must be free");
        let port = listener
            .local_addr()
            .expect("the listener has an address")
            .port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let recorded = recorded.clone();
                std::thread::spawn(move || serve(stream, &recorded, hang_on));
            }
        });

        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        std::fs::create_dir_all(&dir).expect("the target directory must be writable");
        let kubeconfig = dir.join("kubeconfig.yaml");
        std::fs::write(
            &kubeconfig,
            format!(
                "apiVersion: v1\nkind: Config\n\
                 clusters: [{{name: fake, cluster: {{server: \"http://127.0.0.1:{port}\"}}}}]\n\
                 contexts: [{{name: fake, context: {{cluster: fake, user: fake}}}}]\n\
                 current-context: fake\n\
                 users: [{{name: fake, user: {{token: fake}}}}]\n"
            ),
        )
        .expect("the kubeconfig must be writable");
        Self {
            kubeconfig,
            requests,
        }
    }

    /// Each request as `METHOD path?body`, in order.
    #[allow(
        dead_code,
        reason = "not every test crate that includes this module reads it"
    )]
    pub fn requests(&self) -> Vec<String> {
        self.requests
            .lock()
            .expect("the lock must not be poisoned")
            .clone()
    }

    /// The `jig.stackable.tech/case` label of each namespace created, in order.
    #[allow(
        dead_code,
        reason = "not every test crate that includes this module reads it"
    )]
    pub fn cases_started(&self) -> Vec<String> {
        self.requests
            .lock()
            .expect("the lock must not be poisoned")
            .iter()
            .filter_map(|request| request.strip_prefix("POST /api/v1/namespaces?"))
            .filter_map(|body| {
                let namespace: serde_json::Value = serde_json::from_str(body).ok()?;
                namespace["metadata"]["labels"]["jig.stackable.tech/case"]
                    .as_str()
                    .map(str::to_string)
            })
            .collect()
    }
}

fn serve(stream: TcpStream, recorded: &Mutex<Vec<String>>, hang_on: Option<&str>) {
    let mut writer = stream.try_clone().expect("a TCP stream can be cloned");
    let mut reader = BufReader::new(stream);
    loop {
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
            return;
        }
        let mut parts = request_line.split_whitespace();
        let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
            return;
        };
        let (method, target) = (method.to_string(), target.to_string());

        let mut length = 0;
        let mut chunked = false;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).unwrap_or(0) == 0 {
                return;
            }
            let header = header.trim_end();
            if header.is_empty() {
                break;
            }
            let (name, value) = header.split_once(':').unwrap_or((header, ""));
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
            if name.eq_ignore_ascii_case("transfer-encoding") && value.contains("chunked") {
                chunked = true;
            }
        }
        let body = if chunked {
            read_chunked(&mut reader)
        } else {
            let mut body = vec![0; length];
            if reader.read_exact(&mut body).is_err() {
                return;
            }
            body
        };
        let body = String::from_utf8_lossy(&body).into_owned();

        let path = target.split('?').next().unwrap_or_default();
        // As `METHOD path?body`, the query left out, which `cases_started` reads.
        recorded
            .lock()
            .expect("the lock must not be poisoned")
            .push(format!("{method} {path}?{body}"));
        if hang_on.is_some_and(|prefix| format!("{method} {path}").starts_with(prefix)) {
            std::thread::sleep(std::time::Duration::from_mins(10));
            return;
        }
        let (status, answer) = answer(&method, path, &body);
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{answer}",
            answer.len()
        );
        if writer.write_all(response.as_bytes()).is_err() {
            return;
        }
    }
}

fn read_chunked(reader: &mut BufReader<TcpStream>) -> Vec<u8> {
    let mut body = Vec::new();
    loop {
        let mut size = String::new();
        if reader.read_line(&mut size).unwrap_or(0) == 0 {
            return body;
        }
        let size = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
        let mut chunk = vec![0; size + 2];
        if reader.read_exact(&mut chunk).is_err() || size == 0 {
            return body;
        }
        body.extend_from_slice(&chunk[..size]);
    }
}

fn answer(method: &str, path: &str, body: &str) -> (&'static str, String) {
    let not_found = r#"{"kind":"Status","apiVersion":"v1","status":"Failure","reason":"NotFound","code":404,"message":"not found"}"#;
    match (method, path) {
        ("GET", "/version") => (
            "200 OK",
            r#"{"major":"1","minor":"33","gitVersion":"v1.33.0"}"#.to_string(),
        ),
        ("GET", "/api") => (
            "200 OK",
            r#"{"kind":"APIVersions","versions":["v1"],"serverAddressByClientCIDRs":[]}"#
                .to_string(),
        ),
        ("GET", "/apis") => {
            let groups: Vec<serde_json::Value> = RESOURCES
                .iter()
                .filter_map(|(group_version, _)| group_version.split_once('/'))
                .map(|(group, version)| {
                    let preferred = serde_json::json!({
                        "groupVersion": format!("{group}/{version}"),
                        "version": version,
                    });
                    serde_json::json!({
                        "name": group,
                        "versions": [preferred],
                        "preferredVersion": preferred,
                    })
                })
                .collect();
            (
                "200 OK",
                serde_json::json!({"kind": "APIGroupList", "apiVersion": "v1", "groups": groups})
                    .to_string(),
            )
        }
        ("GET", _) => {
            if let Some((group_version, resources)) = RESOURCES.iter().find(|(group_version, _)| {
                path == format!("/api/{group_version}") || path == format!("/apis/{group_version}")
            }) {
                let resources: Vec<serde_json::Value> = resources
                    .iter()
                    .map(|(name, kind, namespaced)| {
                        serde_json::json!({
                            "name": name,
                            "singularName": "",
                            "namespaced": namespaced,
                            "kind": kind,
                            "verbs": ["create", "delete", "deletecollection", "get", "list", "patch", "update", "watch"],
                        })
                    })
                    .collect();
                return (
                    "200 OK",
                    serde_json::json!({
                        "kind": "APIResourceList",
                        "apiVersion": "v1",
                        "groupVersion": group_version,
                        "resources": resources,
                    })
                    .to_string(),
                );
            }
            // `/api/v1` is two segments and `/apis/<group>/<version>` three, and what follows is
            // `[namespaces/<ns>/]<plural>[/<name>]`: a list when it has an odd number of segments.
            let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
            let prefix = if segments.first() == Some(&"api") {
                2
            } else {
                3
            };
            if segments.len().saturating_sub(prefix) % 2 == 1 {
                (
                    "200 OK",
                    r#"{"kind":"List","apiVersion":"v1","metadata":{"resourceVersion":"1"},"items":[]}"#
                        .to_string(),
                )
            } else {
                ("404 Not Found", not_found.to_string())
            }
        }
        ("POST" | "PUT" | "PATCH", _) => {
            let mut object: serde_json::Value =
                serde_json::from_str(body).unwrap_or_else(|_| serde_json::json!({}));
            if let Some(object) = object.as_object_mut() {
                let metadata = object
                    .entry("metadata")
                    .or_insert_with(|| serde_json::json!({}));
                metadata["uid"] = serde_json::json!("fake");
                metadata["resourceVersion"] = serde_json::json!("1");
            }
            let status = if method == "POST" {
                "201 Created"
            } else {
                "200 OK"
            };
            (status, object.to_string())
        }
        ("DELETE", _) => (
            "200 OK",
            r#"{"kind":"Status","apiVersion":"v1","status":"Success","code":200}"#.to_string(),
        ),
        _ => ("404 Not Found", not_found.to_string()),
    }
}
