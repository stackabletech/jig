use std::{path::Path, time::Duration};

use jig_core::config::{Config, RunConfig, Scenario, Step, TeardownPolicy, teardown_policy};
use rstest::rstest;

#[test]
fn parse_dimensions_bool_type() {
    let yaml = r"
consts: {}
dimensions:
  use_server_tls:
    type: bool
  openshift:
    type: bool
";
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    let dim = &config.dimensions["use_server_tls"];
    assert_eq!(
        dim.values,
        vec![
            yaml_serde::Value::Bool(false),
            yaml_serde::Value::Bool(true)
        ]
    );
    assert_eq!(dim.default, yaml_serde::Value::Bool(false));
}

#[test]
fn parse_scenario_with_dimensions() {
    let yaml = r"
dimensions:
  - use_server_tls
  - openshift

tasks:
  - id: setup
    steps:
      - manifests: setup.yaml
";
    let scenario: Scenario = yaml_serde::from_str(yaml).unwrap();
    let names: Vec<&str> = scenario
        .dimensions
        .iter()
        .map(|d| d.name.as_str())
        .collect();
    assert_eq!(names, vec!["use_server_tls", "openshift"]);
}

#[test]
fn parse_scenario_without_dimensions() {
    let yaml = r"
tasks:
  - id: setup
    steps:
      - manifests: setup.yaml
";
    let scenario: Scenario = yaml_serde::from_str(yaml).unwrap();
    assert!(scenario.dimensions.is_empty());
}

#[test]
fn parse_task_with_if_condition() {
    let yaml = r"
tasks:
  - id: install-certs
    if: dimensions.use_server_tls
    steps:
      - manifests: certs.yaml
  - id: setup
    steps:
      - manifests: setup.yaml
";
    let scenario: Scenario = yaml_serde::from_str(yaml).unwrap();
    assert_eq!(
        scenario.tasks[0].if_condition,
        Some("dimensions.use_server_tls".to_string())
    );
    assert_eq!(scenario.tasks[1].if_condition, None);
}

#[test]
fn parse_dimensions_explicit_values() {
    let yaml = r#"
consts: {}
dimensions:
  zookeeper_version:
    values: ["3.9.3", "3.9.4"]
    default: "3.9.4"
"#;
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    let dim = &config.dimensions["zookeeper_version"];
    assert_eq!(dim.values.len(), 2);
    assert_eq!(dim.default, yaml_serde::Value::String("3.9.4".into()));
}

#[test]
fn parse_global_config() {
    let config = Config::from_file(Path::new("tests/fixtures/simple/jig.yaml")).unwrap();
    assert_eq!(config.consts.get("zookeeper_version").unwrap(), "3.9.4");
    assert_eq!(config.consts.get("hdfs_version").unwrap(), "3.4.2");
}

#[test]
fn name_declared_as_both_const_and_dimension_is_an_error() {
    // The zk-smoke false-pass class: a template reads consts.zookeeper_version while a dimension
    // of the same name varies, so every combination renders identically and all N runs pass.
    let err =
        Config::from_file(Path::new("tests/fixtures/const-dimension-collision.yaml")).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("zookeeper_version"),
        "error should name the colliding key: {msg}"
    );
}

/// Tera reads `consts.trino-version` as `consts.trino` minus `version`.
#[rstest]
#[case::dimension(
    "dimensions:\n  trino-version: {values: [\"481\"], default: \"481\"}",
    "dimension 'trino-version'",
    Some("trino_version")
)]
#[case::const_key(
    "consts:\n  coordinator-heap: \"3276\"",
    "const 'coordinator-heap'",
    Some("coordinator_heap")
)]
#[case::leading_digit("consts:\n  2nd-node: x", "const '2nd-node'", None)]
#[case::dot("consts:\n  a.b: x", "const 'a.b'", None)]
fn a_name_a_template_cannot_read_is_an_error(
    #[case] yaml: &str,
    #[case] named: &str,
    #[case] suggestion: Option<&str>,
) {
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    let msg = format!("{:#}", config.validate().unwrap_err());
    assert!(msg.contains(named), "{msg}");
    match suggestion {
        Some(suggestion) => assert!(
            msg.contains(&format!("Rename it to '{suggestion}'")),
            "{msg}"
        ),
        None => assert!(!msg.contains("Rename it"), "{msg}"),
    }
}

/// `vars:` is read only once the task runs, so without this the cluster read comes first.
#[test]
fn a_hyphenated_var_is_an_error() {
    let msg = format!(
        "{:#}",
        Scenario::from_file(Path::new("tests/fixtures/hyphenated-var-scenario.yaml")).unwrap_err()
    );
    assert!(
        msg.contains("task 'check'")
            && msg.contains("var 'server-addr'")
            && msg.contains("'server_addr'"),
        "{msg}"
    );
}

#[test]
fn a_hyphenated_const_in_a_scenario_is_an_error() {
    let msg = format!(
        "{:#}",
        Scenario::from_file(Path::new("tests/fixtures/hyphenated-const-scenario.yaml"))
            .unwrap_err()
    );
    assert!(
        msg.contains("const 'coordinator-heap'") && msg.contains("'coordinator_heap'"),
        "{msg}"
    );
}

#[test]
fn parse_check_step() {
    let yaml = r"
tasks:
  - id: verify
    steps:
      - check: kubectl get pods
";
    let scenario: Scenario = yaml_serde::from_str(yaml).unwrap();
    match &scenario.tasks[0].steps[0] {
        Step::Check(step) => {
            assert_eq!(step.command.as_shell(), Some("kubectl get pods"));
            assert_eq!(step.timeout, None);
        }
        other => panic!("expected Check step, got {other:?}"),
    }
}

#[test]
fn parse_step_with_timeout() {
    let yaml = r"
tasks:
  - id: verify
    steps:
      - check: kubectl get pods
        timeout: 90s
";
    let scenario: Scenario = yaml_serde::from_str(yaml).unwrap();
    match &scenario.tasks[0].steps[0] {
        Step::Check(step) => assert_eq!(step.timeout, Some(Duration::from_secs(90))),
        other => panic!("expected Check step, got {other:?}"),
    }
}

#[test]
fn unknown_key_in_step_is_an_error() {
    let yaml = r"
tasks:
  - id: verify
    steps:
      - run: kubectl get pods
        retires: 3
";
    let err = yaml_serde::from_str::<Scenario>(yaml).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("retires"),
        "error should name the unknown key: {msg}"
    );
}

#[test]
fn step_with_two_step_types_is_an_error() {
    let yaml = r"
tasks:
  - id: verify
    steps:
      - run: kubectl get pods
        check: kubectl get sts
";
    let err = yaml_serde::from_str::<Scenario>(yaml).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("exactly one"),
        "error should say a step needs exactly one type: {msg}"
    );
}

#[test]
fn unknown_key_in_config_is_an_error() {
    let yaml = r"
consts: {}
presetz:
  dev:
    set: {}
";
    let err = yaml_serde::from_str::<Config>(yaml).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("presetz"),
        "error should name the unknown key: {msg}"
    );
}

#[test]
fn unknown_key_in_scenario_is_an_error() {
    let yaml = r"
taskz:
  - id: setup
tasks: []
";
    let err = yaml_serde::from_str::<Scenario>(yaml).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("taskz"),
        "error should name the unknown key: {msg}"
    );
}

#[test]
fn misspelled_task_timeout_is_an_error() {
    let yaml = r"
tasks:
  - id: setup
    timeoout: 10m
    steps:
      - manifests: setup.yaml
";
    let err = yaml_serde::from_str::<Scenario>(yaml).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("timeoout"),
        "error should name the unknown key: {msg}"
    );
}

#[test]
fn parse_global_config_empty_consts() {
    let yaml = "consts: {}";
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    assert!(config.consts.is_empty());
}

#[test]
fn parse_preset_with_set() {
    let yaml = r#"
consts: {}
dimensions:
  use_server_tls:
    type: bool
presets:
  nightly:
    set:
      use_server_tls: "true"
"#;
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    let preset = &config.presets["nightly"];
    assert_eq!(preset.set["use_server_tls"], "true");
    assert!(preset.cases.is_none());
}

#[test]
fn parse_preset_with_cases() {
    let yaml = r#"
consts: {}
presets:
  smoke:
    cases:
      - zk-smoke
    set:
      use_server_tls: "true"
"#;
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    let preset = &config.presets["smoke"];
    assert_eq!(
        preset.cases.as_ref().unwrap(),
        &vec!["zk-smoke".to_string()]
    );
}

#[test]
fn parse_preset_with_others() {
    let yaml = r"
consts: {}
presets:
  smoke_latest:
    others: last
";
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    assert_eq!(
        config.presets["smoke_latest"].others.as_deref(),
        Some("last")
    );
}

#[test]
fn a_preset_default_key_is_refused_and_names_others() {
    let yaml = r"
consts: {}
presets:
  smoke_latest:
    default: last
";
    let error = yaml_serde::from_str::<Config>(yaml)
        .unwrap_err()
        .to_string();
    assert!(error.contains("'others:'"), "{error}");
}

#[test]
fn parse_config_without_presets() {
    let yaml = "consts: {}";
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    assert!(config.presets.is_empty());
    assert!(config.default_preset.is_none());
}

#[test]
fn parse_config_with_default_preset() {
    let yaml = r#"
consts: {}
default_preset: dev
presets:
  dev:
    set:
      openshift: "false"
"#;
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    assert_eq!(config.default_preset.as_deref(), Some("dev"));
}

#[test]
fn parse_scenario() {
    let scenario =
        Scenario::from_file(Path::new("tests/fixtures/simple/tests/smoke/smoke.yaml")).unwrap();
    assert_eq!(scenario.tasks.len(), 4);
    assert_eq!(scenario.tasks[0].id, "setup");
    assert!(scenario.tasks[0].needs.is_empty());
    assert_eq!(scenario.tasks[2].id, "hdfs");
    assert_eq!(scenario.tasks[2].needs, vec!["zookeeper"]);
    assert!(scenario.tasks[2].timeout.is_some());
}

#[test]
fn parse_scenario_step_types() {
    let scenario =
        Scenario::from_file(Path::new("tests/fixtures/simple/tests/smoke/smoke.yaml")).unwrap();

    // setup has a manifests step
    match &scenario.tasks[0].steps[0] {
        Step::Manifests(step) => assert_eq!(step.path, "setup/rbac.yaml"),
        _ => panic!("expected Manifests step"),
    }

    // check has a run step
    match &scenario.tasks[3].steps[0] {
        Step::Run(step) => assert!(
            step.command
                .as_shell()
                .unwrap()
                .contains("kubectl get pods")
        ),
        _ => panic!("expected Run step"),
    }
}

/// A case's own consts join `jig.yaml`'s, so a table can live beside the tasks that use it.
#[test]
fn case_consts_join_the_global_ones() {
    let config: Config = yaml_serde::from_str("consts: {registry: oci.example}").unwrap();
    let scenario: Scenario =
        yaml_serde::from_str("consts: {rolegroups: [{name: a}, {name: b}]}\ntasks: []").unwrap();

    let merged =
        jig_core::config::merge_consts(&RunConfig::from(config.clone()), &scenario).unwrap();

    assert_eq!(merged.len(), 2);
    assert_eq!(merged["rolegroups"].as_sequence().unwrap().len(), 2);
}

/// Shadowing is refused rather than resolved. A case quietly overriding a global would make a
/// template's meaning depend on a file the reader is not looking at.
#[test]
fn a_case_const_may_not_shadow_a_global_one() {
    let config: Config = yaml_serde::from_str("consts: {registry: oci.example}").unwrap();
    let scenario: Scenario =
        yaml_serde::from_str("consts: {registry: elsewhere}\ntasks: []").unwrap();

    let err =
        jig_core::config::merge_consts(&RunConfig::from(config.clone()), &scenario).unwrap_err();
    assert!(
        format!("{err}").contains("both jig.yaml and this case"),
        "{err}"
    );
}

/// Same silent-false-pass the global const/dimension check exists to prevent: templates reading
/// `consts.x` would ignore the dimension and every combination would render identically.
#[test]
fn a_case_const_may_not_shadow_a_dimension() {
    let config: Config =
        yaml_serde::from_str("dimensions:\n  trino_version: {values: [\"1\"], default: \"1\"}")
            .unwrap();
    let scenario: Scenario =
        yaml_serde::from_str("consts: {trino_version: \"2\"}\ntasks: []").unwrap();

    let err =
        jig_core::config::merge_consts(&RunConfig::from(config.clone()), &scenario).unwrap_err();
    assert!(
        format!("{err}").contains("every combination would be identical"),
        "{err}"
    );
}

/// A step label is one row of a subtree, not the command. `wont-hold`'s `run:` is a 120-character
/// `setsid bash -c '…'`; printed whole it buried the three steps around it.
#[test]
fn a_step_label_is_short_enough_to_be_a_row() {
    let scenario: Scenario = yaml_serde::from_str(
        "tasks:\n  - id: t\n    steps:\n      - run: setsid bash -c 'sleep 5; kubectl patch cm drifting -n {{ namespace }} --type=merge -p \"x\"' > /dev/null 2>&1 &\n      - manifests: quiet.yaml\n      - helm: {release: minio, chart: minio}\n",
    )
    .unwrap();
    let labels: Vec<String> = scenario.tasks[0]
        .steps
        .iter()
        .map(jig_core::config::Step::label)
        .collect();

    assert!(
        labels[0].len() <= 52,
        "too long to be a row: {:?}",
        labels[0]
    );
    assert!(
        labels[0].ends_with('…'),
        "and it should say it was cut: {:?}",
        labels[0]
    );
    assert!(labels[0].starts_with("run setsid bash"), "{:?}", labels[0]);
    // Short ones are left alone.
    assert_eq!(labels[1], "manifests quiet.yaml");
    assert_eq!(labels[2], "helm minio");
}

/// `timeout:` goes beside `helm:` as on every other step. Inside the mapping it would be a second
/// spelling of the same key, so it is refused.
#[test]
fn a_helm_step_takes_its_timeout_beside_the_mapping_only() {
    let scenario: Scenario = yaml_serde::from_str(
        "tasks:\n  - id: t\n    steps:\n      - helm: {release: minio, chart: minio}\n        timeout: 1m\n",
    )
    .unwrap();
    assert_eq!(
        scenario.tasks[0].steps[0].timeout(),
        Some(std::time::Duration::from_mins(1))
    );

    let error = yaml_serde::from_str::<Scenario>(
        "tasks:\n  - id: t\n    steps:\n      - helm: {release: minio, chart: minio, timeout: 5m}\n",
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("'timeout' goes beside 'helm:'"),
        "{error}"
    );
}

/// The patch body is held unrendered, so what comes back out is what went in.
#[test]
fn a_patch_step_keeps_its_body_verbatim() {
    let yaml = r#"
tasks:
  - id: stop
    steps:
      - patch:
          apiVersion: trino.stackable.tech/v1alpha1
          kind: TrinoCluster
          metadata:
            name: "{{ namespace }}-trino"
          spec:
            clusterOperation:
              stopped: true
"#;
    let scenario: Scenario = yaml_serde::from_str(yaml).unwrap();
    let Step::Patch(step) = &scenario.tasks[0].steps[0] else {
        panic!("expected a patch step");
    };

    assert_eq!(step.target(), "TrinoCluster/{{ namespace }}-trino");
    assert_eq!(
        step.body
            .get("spec")
            .and_then(|spec| spec.get("clusterOperation"))
            .and_then(|op| op.get("stopped"))
            .and_then(yaml_serde::Value::as_bool),
        Some(true)
    );
}

/// Identity is checked at parse time. A patch missing its `kind` would otherwise fail mid-run,
/// after every fixture it depends on has been stood up.
#[test]
fn a_patch_without_identity_is_a_parse_error() {
    let cases = [
        (
            "kind",
            "apiVersion: v1\n          metadata:\n            name: x",
        ),
        (
            "apiVersion",
            "kind: ConfigMap\n          metadata:\n            name: x",
        ),
        ("metadata.name", "apiVersion: v1\n          kind: ConfigMap"),
    ];

    for (missing, body) in cases {
        let yaml = format!(
            "tasks:\n  - id: t\n    steps:\n      - patch:\n          {body}\n          data:\n            a: b\n"
        );
        let err = yaml_serde::from_str::<Scenario>(&yaml)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(missing),
            "error for a patch missing {missing} should say so: {err}"
        );
    }
}

/// YAML anchors share the selector between the steps of a sweep, so they have to survive parsing.
#[test]
fn a_delete_step_reads_its_target_and_window() {
    let yaml = r"
tasks:
  - id: sweep
    steps:
      - delete:
          apiVersion: policy/v1
          kind: PodDisruptionBudget
          metadata: &owned
            labels:
              app.kubernetes.io/instance: test-zk
              app.kubernetes.io/managed-by: zookeeper.stackable.tech_zookeepercluster
            ownerReferences:
              - kind: ZookeeperCluster
                name: test-zk
        recreated: 30s
      - delete: {apiVersion: v1, kind: Service, metadata: *owned}
      - delete: {apiVersion: v1, kind: ConfigMap, metadata: {name: test-zk}}
";
    let scenario: Scenario = yaml_serde::from_str(yaml).unwrap();
    let targets: Vec<(String, Option<Duration>)> = scenario.tasks[0]
        .steps
        .iter()
        .map(|step| {
            let Step::Delete(step) = step else {
                panic!("expected a delete step");
            };
            (step.target(), step.recreated)
        })
        .collect();

    let selector = "app.kubernetes.io/instance=test-zk,\
                    app.kubernetes.io/managed-by=zookeeper.stackable.tech_zookeepercluster";
    assert_eq!(
        targets,
        [
            (
                format!("PodDisruptionBudget -l {selector}"),
                Some(Duration::from_secs(30))
            ),
            (format!("Service -l {selector}"), None),
            ("ConfigMap/test-zk".to_string(), None),
        ]
    );
}

/// A delete target is checked before the run, since a mistake in it otherwise fails after the
/// fixtures are up, or matches more than was meant.
#[rstest]
#[case::no_kind("{apiVersion: v1, metadata: {name: x}}", "'kind'")]
#[case::no_selection(
    "{apiVersion: v1, kind: ConfigMap, metadata: {}}",
    "'metadata.name' or 'metadata.labels'"
)]
#[case::no_metadata(
    "{apiVersion: v1, kind: ConfigMap}",
    "'metadata.name' or 'metadata.labels'"
)]
#[case::a_namespace(
    "{apiVersion: v1, kind: ConfigMap, metadata: {name: x, namespace: y}}",
    "run's namespace"
)]
#[case::a_body(
    "{apiVersion: v1, kind: ConfigMap, metadata: {name: x}, data: {a: b}}",
    "\"data\""
)]
#[case::an_unquoted_label(
    "{apiVersion: v1, kind: ConfigMap, metadata: {labels: {a: true}}}",
    "quote it"
)]
#[case::an_owner_without_a_name(
    "{apiVersion: v1, kind: ConfigMap, metadata: {name: x, ownerReferences: [{kind: A}]}}",
    "'kind' and 'name'"
)]
fn a_malformed_delete_target_is_a_parse_error(#[case] target: &str, #[case] expected: &str) {
    let yaml = format!("tasks:\n  - id: t\n    steps:\n      - delete: {target}\n");
    let err = yaml_serde::from_str::<Scenario>(&yaml)
        .unwrap_err()
        .to_string();
    assert!(err.contains(expected), "expected {expected:?} in: {err}");
}

#[rstest]
#[case::remains_on_a_delete(
    "delete: {apiVersion: v1, kind: ConfigMap, metadata: {name: x}}\n        remains: 5s",
    "'remains' is not valid on a 'delete' step"
)]
#[case::recreated_elsewhere(
    "run: 'true'\n        recreated: 5s",
    "'recreated' is only valid on a 'delete' step"
)]
#[case::a_zero_window(
    "delete: {apiVersion: v1, kind: ConfigMap, metadata: {name: x}}\n        recreated: 0s",
    "no time"
)]
fn recreated_belongs_to_a_delete_and_remains_does_not(#[case] step: &str, #[case] expected: &str) {
    let yaml = format!("tasks:\n  - id: t\n    steps:\n      - {step}\n");
    let err = yaml_serde::from_str::<Scenario>(&yaml)
        .unwrap_err()
        .to_string();
    assert!(err.contains(expected), "expected {expected:?} in: {err}");
}

/// `remains:` describes something that has to keep being true. A patch applies once, so a
/// `remains:` on it would silently do nothing — the vacuous assertion the whole feature exists
/// to remove.
#[test]
fn remains_on_a_patch_is_an_error() {
    let yaml = r"
tasks:
  - id: t
    steps:
      - patch:
          apiVersion: v1
          kind: ConfigMap
          metadata:
            name: x
          data:
            a: b
        remains: 10s
";
    let err = yaml_serde::from_str::<Scenario>(yaml)
        .unwrap_err()
        .to_string();
    assert!(err.contains("remains"), "error should name remains: {err}");
}

/// Declared namespace labels. The concrete need: twelve cases each opening with a `kubectl patch`
/// that adds `pod-security.kubernetes.io/enforce: privileged` on OpenShift.
#[test]
fn namespace_labels_parse_with_a_condition() {
    let config: Config = yaml_serde::from_str(
        "namespace:\n  labels:\n    - name: pod-security.kubernetes.io/enforce\n      \
         value: privileged\n      if: facts.cluster.openshift\n    - name: team\n      value: platform",
    )
    .unwrap();

    assert_eq!(config.namespace.labels.len(), 2);
    assert_eq!(
        config.namespace.labels[0].name,
        "pod-security.kubernetes.io/enforce"
    );
    assert_eq!(config.namespace.labels[0].value, "privileged");
    assert_eq!(
        config.namespace.labels[0].if_condition.as_deref(),
        Some("facts.cluster.openshift")
    );
    // Absent means unconditional, not false.
    assert!(config.namespace.labels[1].if_condition.is_none());
}

#[test]
fn a_config_without_a_namespace_block_declares_no_labels() {
    let config: Config = yaml_serde::from_str("consts: {}").unwrap();
    assert!(config.namespace.labels.is_empty());
}

/// A misspelled key inside the block is an error rather than silently ignored, like everywhere else
/// in a jig config.
#[test]
fn an_unknown_namespace_key_is_rejected() {
    let error = yaml_serde::from_str::<Config>("namespace:\n  generate: true\n")
        .expect_err("generate: is not a jig key");
    assert!(format!("{error}").contains("generate"), "{error}");
}

#[test]
fn a_namespace_label_needs_a_name_and_a_value() {
    assert!(
        yaml_serde::from_str::<Config>("namespace:\n  labels:\n    - name: only-a-name\n").is_err()
    );
}

/// `timeout: ""` gave a task a deadline already in the past, so every step failed on its first
/// attempt. A large one overflowed `u64` seconds: a panic in a debug build, a nonsense deadline in
/// a release one. Neither was covered, because the only duration tests were three happy paths.
#[rstest]
#[case::seconds("30s", Some(Duration::from_secs(30)))]
#[case::minutes("10m", Some(Duration::from_mins(10)))]
#[case::combined("1h30m", Some(Duration::from_mins(90)))]
#[case::spaces_trimmed("  45s  ", Some(Duration::from_secs(45)))]
#[case::empty("", None)]
#[case::whitespace_only("   ", None)]
#[case::no_unit("30", None)]
#[case::unknown_unit("30d", None)]
#[case::overflows_u64_seconds("18446744073709551h", None)]
#[case::overflows_on_the_sum("18446744073709551615s1s", None)]
fn a_duration_parses_or_is_refused(#[case] input: &str, #[case] expected: Option<Duration>) {
    let parsed = jig_core::config::parse_duration_str(input);
    match expected {
        Some(duration) => assert_eq!(parsed.expect("must parse"), duration),
        None => assert!(parsed.is_err(), "{input:?} must be refused"),
    }
}

#[test]
fn parse_cluster_scoped_allow() {
    let yaml = r"
cluster_scoped:
  allow:
    - kind: AuthenticationClass
      name: nifi-users
    - kind: ClusterRole
      apiVersion: rbac.authorization.k8s.io/v1
";
    let config: Config = yaml_serde::from_str(yaml).unwrap();
    let allow = &config.cluster_scoped.allow;
    assert_eq!(allow.len(), 2);
    assert_eq!(allow[0].kind, "AuthenticationClass");
    assert_eq!(allow[0].name.as_deref(), Some("nifi-users"));
    assert_eq!(allow[0].api_version, None);
    assert_eq!(
        allow[1].api_version.as_deref(),
        Some("rbac.authorization.k8s.io/v1")
    );
    assert_eq!(allow[1].name, None);
}

#[test]
fn cluster_scoped_allow_defaults_to_empty() {
    let config: Config = yaml_serde::from_str("consts: {}").unwrap();
    assert!(config.cluster_scoped.allow.is_empty());
}

/// `kind` is required; an absent `apiVersion` or `name` matches any, a present one must equal.
#[test]
fn allow_entry_matches_on_kind_and_optional_fields() {
    let kind_only = jig_core::config::AllowEntry {
        kind: "AuthenticationClass".to_string(),
        api_version: None,
        name: None,
    };
    assert!(kind_only.matches(
        "authentication.stackable.tech/v1alpha1",
        "AuthenticationClass",
        "anything"
    ));
    assert!(!kind_only.matches("v1", "ConfigMap", "anything"));

    let named = jig_core::config::AllowEntry {
        kind: "AuthenticationClass".to_string(),
        api_version: Some("authentication.stackable.tech/v1alpha1".to_string()),
        name: Some("nifi-users".to_string()),
    };
    assert!(named.matches(
        "authentication.stackable.tech/v1alpha1",
        "AuthenticationClass",
        "nifi-users"
    ));
    assert!(!named.matches(
        "authentication.stackable.tech/v1alpha1",
        "AuthenticationClass",
        "other"
    ));
    assert!(!named.matches(
        "authentication.stackable.tech/v1beta1",
        "AuthenticationClass",
        "nifi-users"
    ));
}

/// `render` prints only this error, and a line and column mean nothing without the file.
#[rstest]
#[case::scenario("tests/fixtures/unparseable-scenario.yaml")]
#[case::config("tests/fixtures/unparseable-config.yaml")]
fn a_file_that_does_not_parse_is_named_in_the_error(#[case] path: &str) {
    let err = if path.ends_with("scenario.yaml") {
        format!("{:#}", Scenario::from_file(Path::new(path)).unwrap_err())
    } else {
        format!("{:#}", Config::from_file(Path::new(path)).unwrap_err())
    };
    assert!(err.contains(path), "{err}");
}

#[test]
fn an_assert_step_names_its_new_key() {
    let yaml = r"
tasks:
  - id: t
    steps:
      - assert: kubectl get sts
";
    let err = yaml_serde::from_str::<Scenario>(yaml)
        .unwrap_err()
        .to_string();
    assert!(err.contains("'assert:' was renamed to 'check:'"), "{err}");
}

#[test]
fn teardown_policy_defaults_to_must_succeed_and_the_case_overrides_the_suite() {
    let suite: Config = yaml_serde::from_str("teardown: best_effort\n").unwrap();
    let plain: Scenario = yaml_serde::from_str("tasks: []\n").unwrap();
    let strict: Scenario = yaml_serde::from_str("teardown: must_succeed\ntasks: []\n").unwrap();
    let default: Config = yaml_serde::from_str("{}").unwrap();

    assert_eq!(
        teardown_policy(&default, &plain),
        TeardownPolicy::MustSucceed
    );
    assert_eq!(teardown_policy(&suite, &plain), TeardownPolicy::BestEffort);
    assert_eq!(
        teardown_policy(&suite, &strict),
        TeardownPolicy::MustSucceed
    );
}

#[test]
fn an_unknown_teardown_policy_names_the_allowed_ones() {
    let error = yaml_serde::from_str::<Config>("teardown: lenient\n")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("must_succeed") && error.contains("best_effort"),
        "{error}"
    );
}
