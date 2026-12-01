//! `bind:`: a `run:` or `check:` step's stdout, read as `{{ vars.<name> }}` by the later steps of its
//! task and by every task that needs it, and a secret kept out of everything jig prints or keeps.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use jig_core::{
    config::{Config, RunConfig, Scenario},
    events::Event,
    executor::{CleanupMode, RunOptions, Runner},
    reactor::MockReactor,
    report::{RunReport, RunSummary},
};
use rstest::rstest;
use tokio::sync::mpsc;

fn opts() -> RunOptions {
    RunOptions {
        pause_on_failure: None,
        run_id: "testrun".to_string(),
        assertions_enabled: true,
        cleanup: CleanupMode::Always,
        fail_fast: false,
        timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(20),
        max_timeout: None,
        cleanup_timeout: Duration::from_mins(1),
        dump: None,
    }
}

/// A new, empty directory of its own for each call, since tests run concurrently.
fn scratch_dir() -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("jig-bind-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a temporary directory must be creatable");
    dir
}

/// Parsed through `Scenario::from_file`, which is where the case-wide rules are checked.
fn parse(yaml: &str) -> anyhow::Result<Scenario> {
    let path = scratch_dir().join("case.yaml");
    std::fs::write(&path, yaml)?;
    Scenario::from_file(&path)
}

async fn run_with(reactor: Arc<MockReactor>, yaml: &str, opts: &RunOptions) -> (bool, Vec<Event>) {
    run_in(reactor, yaml, opts, Path::new(".")).await
}

async fn run_in(
    reactor: Arc<MockReactor>,
    yaml: &str,
    opts: &RunOptions,
    case_dir: &Path,
) -> (bool, Vec<Event>) {
    let scenario = parse(yaml).expect("the scenario must parse");
    let config: Config = yaml_serde::from_str("{}").expect("an empty config must parse");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = Runner::new(reactor)
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(config),
            case_dir,
            opts,
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("the scenario must run");
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    (result.passed, events)
}

async fn run(reactor: Arc<MockReactor>, yaml: &str) -> (bool, Vec<Event>) {
    run_with(reactor, yaml, &opts()).await
}

fn task_error(events: &[Event]) -> String {
    events
        .iter()
        .find_map(|event| match event {
            Event::TaskFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .expect("a task must have failed")
}

fn bound(events: &[Event]) -> Vec<(String, String, Option<String>)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::ValueBound {
                task_id,
                name,
                value,
            } => Some((task_id.clone(), name.clone(), value.clone())),
            _ => None,
        })
        .collect()
}

fn carried(events: &[Event]) -> Vec<(String, String, Option<String>, String)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::ValueCarried {
                task_id,
                name,
                value,
                from_task,
            } => Some((
                task_id.clone(),
                name.clone(),
                value.clone(),
                from_task.clone(),
            )),
            _ => None,
        })
        .collect()
}

#[rstest]
#[case::run("run")]
#[case::check("check")]
#[tokio::test]
async fn a_later_step_of_the_task_reads_the_value(#[case] kind: &str) {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("./count.sh", 0, "1342\n", "");
    reactor.set_command_result("./compare.sh 1342", 0, "", "");
    let yaml = format!(
        "tasks:\n  - id: count\n    steps:\n      - {kind}: ./count.sh\n        bind:\n          \
         queued: stdout\n      - run: ./compare.sh {{{{ vars.queued }}}}\n"
    );

    let (passed, events) = run(reactor.clone(), &yaml).await;

    assert!(passed, "{events:#?}");
    assert!(
        reactor
            .commands()
            .contains(&"./compare.sh 1342".to_string()),
        "{:?}",
        reactor.commands()
    );
    assert_eq!(
        bound(&events),
        [(
            "count".to_string(),
            "queued".to_string(),
            Some("1342".to_string())
        )]
    );
}

/// Only one trailing newline goes: the value is what the command printed, not a trimmed copy.
#[tokio::test]
async fn only_one_trailing_newline_is_removed() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("./list.sh", 0, " a\nb\n\n", "");
    let yaml = "tasks:\n  - id: list\n    steps:\n      - run: ./list.sh\n        bind:\n          \
                items: stdout\n";

    let (passed, events) = run(reactor, yaml).await;

    assert!(passed, "{events:#?}");
    assert_eq!(bound(&events)[0].2.as_deref(), Some(" a\nb\n"));
}

const CHAIN: &str = r"
tasks:
  - id: queue
    steps:
      - run: ./count.sh
        bind:
          queued: stdout
  - id: upgrade
    needs: [queue]
    steps:
      - run: ./upgrade.sh
  - id: verify
    needs: [upgrade]
    steps:
      - check: ./compare.sh {{ vars.queued }}
";

/// `verify` needs `queue` only through `upgrade`, and `upgrade` does not read the value, so only
/// `verify` says where it came from.
#[tokio::test]
async fn a_task_needing_the_binding_task_through_another_reads_it() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("./count.sh", 0, "1342\n", "");
    reactor.set_command_result("./upgrade.sh", 0, "", "");
    reactor.set_command_result("./compare.sh 1342", 0, "", "");

    let (passed, events) = run(reactor.clone(), CHAIN).await;

    assert!(passed, "{events:#?}");
    assert!(
        reactor
            .commands()
            .contains(&"./compare.sh 1342".to_string())
    );
    assert_eq!(
        carried(&events),
        [(
            "verify".to_string(),
            "queued".to_string(),
            Some("1342".to_string()),
            "queue".to_string()
        )]
    );
}

#[tokio::test]
async fn a_check_binds_the_attempt_that_passed() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("./uid.sh", 0, "uid-after\n", "");
    reactor.fail_command_times("./uid.sh", 2);
    let yaml = "tasks:\n  - id: read\n    steps:\n      - check: ./uid.sh\n        bind:\n          \
                uid: stdout\n";

    let (passed, events) = run(reactor.clone(), yaml).await;

    assert!(passed, "{events:#?}");
    assert_eq!(reactor.command_attempts("./uid.sh"), 3);
    assert_eq!(bound(&events)[0].2.as_deref(), Some("uid-after"));
}

#[rstest]
#[case::nothing("")]
#[case::only_the_newline("\n")]
#[tokio::test]
async fn an_empty_value_fails_the_step(#[case] stdout: &str) {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("./count.sh", 0, stdout, "");
    let yaml = "tasks:\n  - id: count\n    steps:\n      - run: ./count.sh\n        bind:\n          \
                queued: stdout\n      - run: ./never.sh\n";

    let (passed, events) = run(reactor.clone(), yaml).await;

    assert!(!passed);
    let error = task_error(&events);
    assert!(
        error.contains(
            "command './count.sh' exited 0 and printed nothing on stdout, so 'queued' has no \
             value to bind"
        ),
        "{error}"
    );
    assert!(!reactor.commands().contains(&"./never.sh".to_string()));
}

/// A name nothing binds is the renderer's error, as an undeclared `vars:` name always was.
#[tokio::test]
async fn an_unknown_name_fails_at_render() {
    let reactor = Arc::new(MockReactor::new());
    let yaml = "tasks:\n  - id: read\n    steps:\n      - run: ./compare.sh {{ vars.nosuch }}\n";

    let (passed, events) = run(reactor, yaml).await;

    assert!(!passed);
    let error = task_error(&events);
    assert!(error.contains("nosuch"), "{error}");
}

#[tokio::test]
async fn a_task_reading_a_value_its_skipped_binder_never_bound_fails_naming_it() {
    let reactor = Arc::new(MockReactor::new());
    let yaml = r"
tasks:
  - id: queue
    if: 'false'
    steps:
      - run: ./count.sh
        bind:
          queued: stdout
  - id: verify
    needs: [queue]
    steps:
      - run: ./compare.sh {{ vars.queued }}
";

    let (passed, events) = run(reactor, yaml).await;

    assert!(!passed);
    assert_eq!(
        task_error(&events),
        "task 'verify' reads 'queued', which task 'queue' binds, and 'queue' bound nothing \
         because it was skipped"
    );
}

#[rstest]
#[case::bound_twice(
    "tasks:\n  - id: a\n    steps:\n      - run: x\n        bind: {n: stdout}\n  - id: b\n    \
     steps:\n      - run: y\n        bind: {n: stdout}\n",
    "'n' is bound twice, in task 'a' and in task 'b'"
)]
#[case::also_a_var(
    "tasks:\n  - id: a\n    steps:\n      - run: x\n        bind: {n: stdout}\n  - id: b\n    \
     vars:\n      n: {apiVersion: v1, kind: ConfigMap, name: c, field: data.n}\n    steps:\n      \
     - run: y\n",
    "task 'b' reads 'n' in 'vars:', and task 'a' binds it with 'bind:'"
)]
#[case::not_needed(
    "tasks:\n  - id: a\n    steps:\n      - run: x\n        bind: {n: stdout}\n  - id: b\n    \
     steps:\n      - run: echo {{ vars.n }}\n",
    "task 'b', run echo {{ vars.n }}: 'n' is bound by task 'a', which this task does not need"
)]
#[case::read_before_bound(
    "tasks:\n  - id: a\n    steps:\n      - run: echo {{ vars.n }}\n      - run: x\n        \
     bind: {n: stdout}\n",
    "'n' is read before step 2 of this task binds it"
)]
#[case::read_by_the_binding_step(
    "tasks:\n  - id: a\n    steps:\n      - run: echo {{ vars.n }}\n        bind: {n: stdout}\n",
    "'n' is read before step 1 of this task binds it"
)]
#[case::read_by_if_of_the_binding_task(
    "tasks:\n  - id: a\n    if: vars.n == '1'\n    steps:\n      - run: x\n        bind: {n: \
     stdout}\n",
    "task 'a': 'n' is read before step 1 of this task binds it"
)]
#[case::hyphenated(
    "tasks:\n  - id: a\n    steps:\n      - run: x\n        bind: {queued-before: stdout}\n",
    "var 'queued-before' cannot be read by a template"
)]
#[case::manifests(
    "tasks:\n  - id: a\n    steps:\n      - manifests: x.yaml\n        bind: {n: stdout}\n",
    "'bind' goes on a 'run' or 'check' step"
)]
#[case::with_remains(
    "tasks:\n  - id: a\n    steps:\n      - check: x\n        remains: 5s\n        bind: {n: \
     stdout}\n",
    "'bind' and 'remains' do not go together"
)]
#[case::with_rejected(
    "tasks:\n  - id: a\n    steps:\n      - run: x\n        rejected: denied\n        bind: {n: \
     stdout}\n",
    "'bind' and 'rejected' do not go together"
)]
#[case::unknown_source(
    "tasks:\n  - id: a\n    steps:\n      - run: x\n        bind: {n: stderr}\n",
    "'bind' entry 'n' takes 'stdout' or {from: stdout, secret: true}"
)]
#[case::secret_beside_a_plain_name(
    "tasks:\n  - id: a\n    steps:\n      - run: x\n        bind: {t: {from: stdout, secret: \
     true}, n: stdout}\n",
    "a secret cannot be bound beside a name that is not"
)]
#[case::secret_read_inline(
    "tasks:\n  - id: a\n    steps:\n      - run: x\n        bind: {t: {from: stdout, secret: \
     true}}\n      - run: \"curl -H 'Authorization: Bearer {{ vars.t }}' http://x\"\n",
    "'t' is a secret binding, and no template renders a secret"
)]
#[case::secret_read_in_a_patch(
    "tasks:\n  - id: a\n    steps:\n      - run: x\n        bind: {t: {from: stdout, secret: \
     true}}\n  - id: b\n    needs: [a]\n    steps:\n      - patch: {apiVersion: v1, kind: \
     Secret, metadata: {name: s}, stringData: {token: '{{ vars.t }}'}}\n",
    "'t' is a secret binding"
)]
fn a_binding_the_case_cannot_honour_is_a_parse_error(#[case] yaml: &str, #[case] expected: &str) {
    let error = format!(
        "{:#}",
        parse(yaml).expect_err("the scenario must not parse")
    );
    assert!(
        error.contains(expected),
        "expected {expected:?} in: {error}"
    );
}

const SECRET: &str = "s3cr3t-token";

const SECRET_SCENARIO: &str = r"
tasks:
  - id: login
    steps:
      - run: ./login.sh
        bind:
          token: {from: stdout, secret: true}
  - id: call
    needs: [login]
    steps:
      - run: ./call.sh
";

/// The value is in the binding command's output, in a later command's stdout, stderr and error,
/// and in what the dump reports, and none of it may reach anything that prints or keeps.
#[tokio::test]
async fn a_secret_is_redacted_from_everything_kept() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("./login.sh", 0, &format!("{SECRET}\n"), "");
    reactor.set_command_result(
        "./call.sh",
        1,
        &format!("sending {SECRET}\n"),
        &format!("error: token {SECRET} expired\n"),
    );
    let problem = format!("could not read Secret holding {SECRET}");
    reactor.set_dump(Duration::ZERO, &[&problem]);
    let dump_dir = scratch_dir();
    let opts = RunOptions {
        pause_on_failure: None,
        dump: Some(jig_core::dump::StateDump::new(dump_dir.clone())),
        ..opts()
    };

    let (passed, events) = run_with(reactor, SECRET_SCENARIO, &opts).await;

    assert!(!passed);
    let everything = format!("{events:?}");
    assert!(!everything.contains(SECRET), "{events:#?}");
    assert!(everything.contains("<secret token>"), "{events:#?}");
    assert_eq!(
        bound(&events),
        [("login".to_string(), "token".to_string(), None)]
    );

    let formatter = jig_core::output::EventFormatter::with_style(jig_core::style::Style::plain());
    let plain: String = events.iter().map(|event| formatter.format(event)).collect();
    assert!(plain.contains("bound  token (secret)"), "{plain}");

    let mut report = RunReport::new("test", Path::new("tests"), true);
    for event in &events {
        report.observe(0, event);
    }
    report.finish(0, false, Duration::from_secs(1));
    let rendered = report.render(&jig_core::style::Style::plain(), false, true);
    assert!(rendered.contains("<secret token>"), "{rendered}");
    let summary =
        RunSummary::from_reports("testrun", std::slice::from_ref(&report), false, None, None);
    let json = serde_json::to_string(&summary).expect("the summary must serialise");
    let junit = jig_core::junit::render(
        "testrun",
        std::slice::from_ref(&report),
        false,
        None,
        None,
        None,
    );
    for kept in [&plain, &rendered, &json, &junit] {
        assert!(!kept.contains(SECRET), "{kept}");
    }

    let mut dumped = String::new();
    for entry in walk(&dump_dir) {
        dumped.push_str(&std::fs::read_to_string(entry).unwrap_or_default());
    }
    assert!(dumped.contains("<secret token>"), "{dumped}");
    assert!(!dumped.contains(SECRET), "{dumped}");
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

/// A task that needs the binding task says it read the secret, without its value.
#[tokio::test]
async fn a_secret_is_carried_without_its_value() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("./login.sh", 0, &format!("{SECRET}\n"), "");
    let yaml = format!("{SECRET_SCENARIO}      - manifests: reads-token.yaml\n");
    let dir = scratch_dir();
    std::fs::write(
        dir.join("reads-token.yaml"),
        "# vars.token goes nowhere here\n",
    )
    .expect("the manifest must be writable");
    let scenario = parse(&yaml).expect("the scenario must parse");
    let config: Config = yaml_serde::from_str("{}").expect("an empty config must parse");
    let (tx, mut rx) = mpsc::unbounded_channel();
    Runner::new(reactor)
        .run_scenario(
            "test",
            &scenario,
            &RunConfig::from(config),
            &dir,
            &opts(),
            &HashMap::new(),
            &jig_core::facts::ClusterFacts::detect(&[]),
            tx,
        )
        .await
        .expect("the scenario must run");
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }

    assert_eq!(
        carried(&events),
        [(
            "call".to_string(),
            "token".to_string(),
            None,
            "login".to_string()
        )]
    );
}

/// A failed step binds nothing, so the sink knows no secret to replace, and what the step printed
/// is the secret all the same.
#[rstest]
#[case::run_exits_non_zero("run", |reactor: &MockReactor| {
    reactor.set_command_result("./login.sh", 1, &format!("{SECRET}\n"), "jq: error");
})]
#[case::run_cut_off("run", |reactor: &MockReactor| {
    reactor.hang_command_printing("./login.sh", &format!("{SECRET}\n"), "");
})]
#[case::check_never_passes("check", |reactor: &MockReactor| {
    reactor.set_command_result("./login.sh", 1, &format!("{SECRET}\n"), "not yet");
})]
#[case::secret_is_several_lines("run", |reactor: &MockReactor| {
    reactor.set_command_result("./login.sh", 0, &format!("{{\n  \"token\": \"{SECRET}\"\n}}\n"), "");
})]
#[tokio::test]
async fn a_failed_binding_step_withholds_its_stdout(
    #[case] kind: &str,
    #[case] setup: fn(&MockReactor),
) {
    let reactor = Arc::new(MockReactor::new());
    setup(&reactor);
    let yaml = SECRET_SCENARIO.replace("- run: ./login.sh", &format!("- {kind}: ./login.sh"));
    let opts = RunOptions {
        pause_on_failure: None,
        timeout: Duration::from_millis(300),
        ..opts()
    };

    let (passed, events) = run_with(reactor, &yaml, &opts).await;

    assert!(!passed);
    let everything = format!("{events:?}");
    assert!(!everything.contains(SECRET), "{events:#?}");
    assert!(
        everything.contains("<withheld: secret token>"),
        "{events:#?}"
    );
}

/// A later command prints the token without the spaces the binding command put around it.
#[tokio::test]
async fn a_secret_is_redacted_without_its_padding() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("./login.sh", 0, &format!("  {SECRET}\t\n"), "");
    reactor.set_command_result("./call.sh", 1, &format!("token={SECRET};\n"), "");

    let (passed, events) = run(reactor, SECRET_SCENARIO).await;

    assert!(!passed);
    let everything = format!("{events:?}");
    assert!(!everything.contains(SECRET), "{events:#?}");
    assert!(everything.contains("token=<secret token>;"), "{events:#?}");
}

/// A failed step bound nothing, but what it printed on stdout is the secret all the same, and a
/// script traced with `set -x` repeats it on stderr, whose last line is also the step's error.
#[rstest]
#[case::run("run")]
#[case::check("check")]
#[tokio::test]
async fn a_failed_binding_step_redacts_its_stdout_from_its_stderr(#[case] kind: &str) {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result(
        "./login.sh",
        1,
        &format!("{SECRET}\n"),
        &format!("+ curl -s https://idp/token\n+ echo {SECRET}\n"),
    );
    let yaml = SECRET_SCENARIO.replace("- run: ./login.sh", &format!("- {kind}: ./login.sh"));
    let opts = RunOptions {
        pause_on_failure: None,
        timeout: Duration::from_millis(300),
        ..opts()
    };

    let (passed, events) = run_with(reactor, &yaml, &opts).await;

    assert!(!passed);
    let everything = format!("{events:?}");
    assert!(!everything.contains(SECRET), "{events:#?}");
    assert!(everything.contains("+ echo <secret token>"), "{events:#?}");
}

/// A pod log in the dump quotes what the failed binding step printed, and one that is not UTF-8
/// quotes a bound secret all the same.
#[rstest]
#[case::producer_failed(1, b"token issued: s3cr3t-token\n".to_vec())]
#[case::log_not_utf8(0, [b"\xff\xfe token s3cr3t-token\n".as_slice()].concat())]
#[tokio::test]
async fn the_dump_is_redacted(#[case] login_exit: i32, #[case] log: Vec<u8>) {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("./login.sh", login_exit, &format!("{SECRET}\n"), "");
    reactor.set_command_result("./call.sh", 1, "", "");
    reactor.set_dump_file("login.log", &log);
    let dump_dir = scratch_dir();
    let opts = RunOptions {
        pause_on_failure: None,
        dump: Some(jig_core::dump::StateDump::new(dump_dir.clone())),
        ..opts()
    };

    let (passed, _) = run_with(reactor, SECRET_SCENARIO, &opts).await;

    assert!(!passed);
    let logs: Vec<Vec<u8>> = walk(&dump_dir)
        .into_iter()
        .filter(|path| path.ends_with("login.log"))
        .map(|path| std::fs::read(path).expect("the dumped log must be readable"))
        .collect();
    assert_eq!(logs.len(), 1);
    let log = String::from_utf8_lossy(&logs[0]);
    assert!(!log.contains(SECRET), "{log}");
    assert!(log.contains("<secret token>"), "{log}");
}

/// A failed assertion's summary clips a long value to its first 40 characters, which is a prefix
/// of the secret rather than the secret, so the sink alone would not recognise it.
#[tokio::test]
async fn a_failed_assertion_does_not_show_part_of_a_secret() {
    const LONG: &str = "eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJqaWcifQ.c2lnbmF0dXJlLWJ5dGVz";
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("./login.sh", 0, &format!("{LONG}\n"), "");
    reactor.set_command_result("./call.sh", 0, "", "");
    reactor.set_resource(
        "v1",
        "ConfigMap",
        "client",
        yaml_serde::from_str(&format!(
            "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: client\ndata:\n  auth: \
             {LONG}\n  header: 'Authorization: Bearer {LONG}'\n"
        ))
        .expect("the ConfigMap must parse"),
    );
    let dir = scratch_dir();
    std::fs::write(
        dir.join("client.yaml"),
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: client\n  labels:\n    \
         jig.stackable.tech/assertion: match\ndata:\n  auth: something-else\n  header: \
         \"Authorization: Bearer placeholder\"\n",
    )
    .expect("the assertion must be writable");
    let yaml = format!("{SECRET_SCENARIO}      - manifests: client.yaml\n");
    let opts = RunOptions {
        pause_on_failure: None,
        timeout: Duration::from_millis(300),
        ..opts()
    };

    let (passed, events) = run_in(reactor, &yaml, &opts, &dir).await;

    assert!(!passed);
    let everything = format!("{events:?}");
    let chars: Vec<char> = LONG.chars().collect();
    for part in chars.windows(12) {
        let part: String = part.iter().collect();
        assert!(!everything.contains(&part), "{part} in {events:#?}");
    }
}

/// A value this short occurs in ordinary output, where replacing it garbles the output and
/// `<secret token>` standing where `true` belongs gives the value away.
#[tokio::test]
async fn a_secret_shorter_than_eight_characters_fails_its_step() {
    let reactor = Arc::new(MockReactor::new());
    reactor.set_command_result("./login.sh", 0, "true\n", "");

    let (passed, events) = run(reactor, SECRET_SCENARIO).await;

    assert!(!passed);
    let error = task_error(&events);
    assert!(error.contains("shorter than 8 characters"), "{error}");
    assert!(
        !format!("{events:?}").contains("<secret token>"),
        "{events:#?}"
    );
}
