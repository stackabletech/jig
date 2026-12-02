//! `kubeconfig::pin`: the copy of the kubeconfig every command of a run gets.

use jig_core::kubeconfig::pin;
use kube::config::Kubeconfig;

fn two_contexts(dir: &std::path::Path) -> Kubeconfig {
    std::fs::write(dir.join("ca.crt"), "the CA").expect("the scratch directory is writable");
    std::fs::write(dir.join("client.crt"), "the certificate")
        .expect("the scratch directory is writable");
    std::fs::write(dir.join("client.key"), "the key").expect("the scratch directory is writable");
    Kubeconfig::from_yaml(&format!(
        r"
apiVersion: v1
kind: Config
current-context: test
clusters:
  - name: test
    cluster:
      server: https://test.example:6443
      certificate-authority: {dir}/ca.crt
  - name: test2
    cluster:
      server: https://test2.example:6443
contexts:
  - name: test
    context: {{cluster: test, user: alice, namespace: default}}
  - name: test2
    context: {{cluster: test2, user: robot}}
users:
  - name: alice
    user:
      client-certificate: {dir}/client.crt
      client-key: {dir}/client.key
  - name: robot
    user:
      tokenFile: /var/run/robot/token
",
        dir = dir.display()
    ))
    .expect("a valid kubeconfig")
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::create_dir_all(&dir).expect("the target directory is writable");
    dir
}

fn decoded(data: &str) -> String {
    let bytes: k8s_openapi::ByteString = serde_json::from_value(data.into()).expect("base64");
    String::from_utf8(bytes.0).expect("UTF-8")
}

#[test]
fn the_current_context_is_kept_alone_with_its_files_inlined() {
    let dir = scratch("pin-current");
    let pinned = pin(&two_contexts(&dir), None).unwrap();

    assert_eq!(pinned.current_context.as_deref(), Some("test"));
    assert_eq!(
        pinned
            .contexts
            .iter()
            .map(|context| context.name.as_str())
            .collect::<Vec<_>>(),
        ["test"]
    );
    let cluster = pinned.clusters[0].cluster.as_ref().unwrap();
    assert_eq!(pinned.clusters.len(), 1);
    assert!(cluster.certificate_authority.is_none());
    assert_eq!(
        decoded(cluster.certificate_authority_data.as_deref().unwrap()),
        "the CA"
    );
    assert_eq!(pinned.auth_infos.len(), 1);
    let user = pinned.auth_infos[0].auth_info.as_ref().unwrap();
    assert!(user.client_certificate.is_none() && user.client_key.is_none());
    assert_eq!(
        decoded(user.client_certificate_data.as_deref().unwrap()),
        "the certificate"
    );

    // What the commands read: the key is in the file, and nothing of the other context is.
    let written = yaml_serde::to_string(&pinned).unwrap();
    let reread = Kubeconfig::from_yaml(&written).unwrap();
    let key = serde_json::to_value(&reread.auth_infos[0].auth_info).unwrap();
    assert_eq!(decoded(key["client-key-data"].as_str().unwrap()), "the key");
    assert!(!written.contains("test2"), "{written}");
}

#[test]
fn a_named_context_replaces_the_current_one_and_keeps_a_token_file_as_a_path() {
    let dir = scratch("pin-named");
    let pinned = pin(&two_contexts(&dir), Some("test2")).unwrap();

    assert_eq!(pinned.current_context.as_deref(), Some("test2"));
    assert_eq!(
        pinned.clusters[0]
            .cluster
            .as_ref()
            .unwrap()
            .server
            .as_deref(),
        Some("https://test2.example:6443")
    );
    let user = pinned.auth_infos[0].auth_info.as_ref().unwrap();
    assert_eq!(user.token_file.as_deref(), Some("/var/run/robot/token"));
}

#[test]
fn a_context_the_kubeconfig_does_not_have_names_those_it_has() {
    let dir = scratch("pin-unknown");
    let error = pin(&two_contexts(&dir), Some("prod")).unwrap_err();
    assert_eq!(
        error.to_string(),
        "the kubeconfig has no context 'prod'; it has test, test2"
    );
}

#[test]
fn no_current_context_asks_for_one() {
    let dir = scratch("pin-none");
    let mut kubeconfig = two_contexts(&dir);
    kubeconfig.current_context = None;
    let error = pin(&kubeconfig, None).unwrap_err();
    assert_eq!(
        error.to_string(),
        "the kubeconfig sets no current context, so name one with --context; it has test, test2"
    );
}

#[test]
fn a_file_the_kubeconfig_names_that_is_gone_is_named() {
    let dir = scratch("pin-missing");
    let kubeconfig = two_contexts(&dir);
    std::fs::remove_file(dir.join("client.key")).unwrap();
    let error = pin(&kubeconfig, None).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "failed to read {}/client.key, which the kubeconfig names",
            dir.display()
        )
    );
}

/// kubectl reads the `-data` field when a kubeconfig sets it beside the file, so the copy keeps it.
#[test]
fn data_set_beside_a_file_wins_over_the_file() {
    let dir = scratch("pin-both");
    let mut kubeconfig = two_contexts(&dir);
    let cluster = kubeconfig.clusters[0].cluster.as_mut().unwrap();
    cluster.certificate_authority_data = Some("aW5saW5lZCBDQQ==".to_string());
    let user = kubeconfig.auth_infos[0].auth_info.as_mut().unwrap();
    user.client_certificate_data = Some("aW5saW5lZCBjZXJ0".to_string());
    std::fs::remove_file(dir.join("ca.crt")).unwrap();

    let pinned = pin(&kubeconfig, None).unwrap();

    let cluster = pinned.clusters[0].cluster.as_ref().unwrap();
    assert!(cluster.certificate_authority.is_none());
    assert_eq!(
        decoded(cluster.certificate_authority_data.as_deref().unwrap()),
        "inlined CA"
    );
    let user = pinned.auth_infos[0].auth_info.as_ref().unwrap();
    assert!(user.client_certificate.is_none());
    assert_eq!(
        decoded(user.client_certificate_data.as_deref().unwrap()),
        "inlined cert"
    );
}
