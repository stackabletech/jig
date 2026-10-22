use std::time::Duration;

use jig_core::{eventlog::EventLog, events::Event};

fn logged(events: &[Event]) -> Vec<serde_json::Value> {
    // One file per call, since the tests in this file run in parallel.
    static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path =
        std::env::temp_dir().join(format!("jig-eventlog-{}-{call}.ndjson", std::process::id()));
    let log = EventLog::create(&path, "smoke").expect("the log is created");
    for event in events {
        log.write(None, event).expect("the event is written");
    }
    log.flush();
    let written = std::fs::read_to_string(&path).expect("the log is readable");
    let _ = std::fs::remove_file(&path);
    written
        .lines()
        .map(|line| serde_json::from_str(line).expect("each line is JSON"))
        .collect()
}

#[test]
fn a_wait_for_a_kind_is_logged_with_the_kind_and_its_bound() {
    let records = logged(&[
        Event::KindWaiting {
            task_id: "install".to_string(),
            api_version: "example.com/v1alpha1".to_string(),
            kind: "Widget".to_string(),
            limit: Duration::from_secs(30),
        },
        Event::KindServed {
            task_id: "install".to_string(),
            api_version: "example.com/v1alpha1".to_string(),
            kind: "Widget".to_string(),
            elapsed: Duration::from_millis(4200),
        },
    ]);

    assert_eq!(records[0]["kind"], "kind_waiting");
    assert_eq!(records[0]["task"], "install");
    assert_eq!(
        records[0]["message"],
        "Widget (example.com/v1alpha1), for at most 30s"
    );
    assert_eq!(records[1]["kind"], "kind_served");
    assert_eq!(records[1]["message"], "Widget (example.com/v1alpha1)");
    assert_eq!(records[1]["elapsed_ms"], 4200);
}

#[test]
fn a_delete_is_logged_with_every_object_and_each_recreation() {
    let records = logged(&[
        Event::Deleted {
            task_id: "sweep".to_string(),
            kind: "ConfigMap".to_string(),
            names: vec!["a".to_string(), "b".to_string()],
            window: Some(Duration::from_secs(30)),
        },
        Event::Recreated {
            task_id: "sweep".to_string(),
            kind: "ConfigMap".to_string(),
            name: "a".to_string(),
            elapsed: Duration::from_millis(900),
        },
    ]);

    assert_eq!(records[0]["kind"], "deleted");
    assert_eq!(records[0]["resource"], "ConfigMap/a, ConfigMap/b");
    assert_eq!(records[0]["message"], "recreated within 30s");
    assert_eq!(records[1]["kind"], "recreated");
    assert_eq!(records[1]["resource"], "ConfigMap/a");
    assert_eq!(records[1]["elapsed_ms"], 900);
}
