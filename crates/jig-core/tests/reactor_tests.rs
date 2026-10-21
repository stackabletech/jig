use jig_core::reactor::{MockReactor, Reactor};

#[tokio::test]
async fn mock_reactor_apply_succeeds() {
    let reactor = MockReactor::new();
    let resource: yaml_serde::Value =
        yaml_serde::from_str("apiVersion: v1\nkind: Pod\nmetadata:\n  name: test").unwrap();
    let result = reactor.apply("test-ns", &resource).await;
    assert!(result.is_ok());
    assert_eq!(reactor.applied_resources().len(), 1);
}

#[tokio::test]
async fn mock_reactor_get_returns_configured_value() {
    let reactor = MockReactor::new();
    let resource: yaml_serde::Value = yaml_serde::from_str("status:\n  readyReplicas: 2").unwrap();
    reactor.set_resource("apps/v1", "StatefulSet", "my-sts", resource.clone());
    let result = reactor
        .get("ns", "apps/v1", "StatefulSet", "my-sts")
        .await
        .unwrap();
    assert_eq!(result, resource);
}

#[tokio::test]
async fn mock_reactor_run_command_returns_configured_result() {
    let reactor = MockReactor::new();
    reactor.set_command_result("echo hello", 0, "hello\n", "");
    let result = reactor
        .run_command(
            "echo hello",
            std::path::Path::new("."),
            jig_core::reactor::Stdin::Closed,
            None,
        )
        .await
        .unwrap();
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout, "hello\n");
}

#[tokio::test]
async fn mock_reactor_namespace_lifecycle() {
    let reactor = MockReactor::new();
    reactor.create_namespace("test-ns", &[]).await.unwrap();
    reactor.delete_namespace("test-ns").await.unwrap();
    assert_eq!(reactor.created_namespaces(), vec!["test-ns"]);
    assert_eq!(reactor.deleted_namespaces(), vec!["test-ns"]);
}
