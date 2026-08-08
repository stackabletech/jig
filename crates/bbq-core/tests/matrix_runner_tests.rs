use bbq_core::config::{Config, Scenario};
use bbq_core::executor::{CleanupMode, RunOptions};
use bbq_core::matrix_runner::{MatrixOptions, MatrixRunner};
use bbq_core::reactor::MockReactor;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn default_opts() -> RunOptions {
    RunOptions {
        assertions_enabled: true,
        cleanup: CleanupMode::Always,
        fail_fast: false,
        timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(50),
        cleanup_timeout: Duration::from_secs(60),
    }
}

#[tokio::test]
async fn matrix_runner_runs_all_combinations() {
    let config: Config = serde_yaml::from_str(
        r#"
consts: {}
dimensions:
  use_tls:
    type: bool
"#,
    )
    .unwrap();

    let scenario: Scenario = serde_yaml::from_str(
        r#"
dimensions:
  - use_tls
tasks:
  - id: setup
    steps: []
"#,
    )
    .unwrap();

    let reactor = Arc::new(MockReactor::new());
    let matrix_opts = MatrixOptions { parallel: 1 };

    let combinations = vec![
        {
            let mut m = HashMap::new();
            m.insert("use_tls".to_string(), serde_yaml::Value::Bool(true));
            m
        },
        {
            let mut m = HashMap::new();
            m.insert("use_tls".to_string(), serde_yaml::Value::Bool(false));
            m
        },
    ];

    let result = MatrixRunner::run(
        "test",
        &scenario,
        &config,
        Path::new("tests/fixtures/simple/tests/smoke"),
        &default_opts(),
        &matrix_opts,
        &combinations,
        reactor,
    )
    .await
    .unwrap();

    assert_eq!(result.passed, 2);
    assert_eq!(result.failed, 0);
    assert_eq!(result.total, 2);
}

#[tokio::test]
async fn matrix_runner_fail_fast_stops_early() {
    let config: Config = serde_yaml::from_str(
        r#"
consts: {}
dimensions:
  use_tls:
    type: bool
"#,
    )
    .unwrap();

    let scenario: Scenario = serde_yaml::from_str(
        r#"
dimensions:
  - use_tls
tasks:
  - id: zk
    steps:
      - manifests: zookeeper.yaml
"#,
    )
    .unwrap();

    let reactor = Arc::new(MockReactor::new());

    let mut opts = default_opts();
    opts.fail_fast = true;
    opts.timeout = Duration::from_millis(200);

    let matrix_opts = MatrixOptions { parallel: 1 };

    let combinations = vec![
        {
            let mut m = HashMap::new();
            m.insert("use_tls".to_string(), serde_yaml::Value::Bool(true));
            m
        },
        {
            let mut m = HashMap::new();
            m.insert("use_tls".to_string(), serde_yaml::Value::Bool(false));
            m
        },
    ];

    let result = MatrixRunner::run(
        "test",
        &scenario,
        &config,
        Path::new("tests/fixtures/simple/tests/smoke"),
        &opts,
        &matrix_opts,
        &combinations,
        reactor,
    )
    .await
    .unwrap();

    assert!(result.failed >= 1);
    assert_eq!(result.total, 2);
}
