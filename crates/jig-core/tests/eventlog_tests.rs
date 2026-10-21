use std::time::Duration;

use jig_core::{eventlog::EventLog, events::Event};

fn logged(events: &[Event]) -> Vec<serde_json::Value> {
    let path = std::env::temp_dir().join(format!("jig-eventlog-{}.ndjson", std::process::id()));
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
