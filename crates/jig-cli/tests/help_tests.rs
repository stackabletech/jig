//! What `--help` says, because it is the first thing someone new to jig reads.

use std::process::Command;

fn help(args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args(args)
        .arg("--help")
        .output()
        .expect("jig must be runnable");
    assert!(output.status.success());
    String::from_utf8_lossy(&output.stdout).to_string()
}

/// Twenty-six flags in one list hide `--all` and `--set` among the report flags.
#[test]
fn run_groups_its_flags_by_what_they_decide() {
    let help = help(&["run"]);
    let position = |text: &str| {
        help.find(text)
            .unwrap_or_else(|| panic!("{text} is missing from:\n{help}"))
    };
    let what = position("What runs:");
    let how = position("How it runs:");
    let cleanup = position("Cleanup:");
    let output = position("Output and reports:");
    assert!(what < how && how < cleanup && cleanup < output, "{help}");
    for flag in ["--case", "--all", "--preset", "--set "] {
        assert!((what..how).contains(&position(flag)), "{flag}: {help}");
    }
    for flag in ["--report-json", "--dump-dir", "--progress"] {
        assert!(position(flag) > output, "{flag}: {help}");
    }
    assert!(!help.contains("(default: 1)"), "{help}");
}

#[test]
fn every_test_directory_flag_says_what_it_is() {
    for args in [
        &["run"][..],
        &["lint"],
        &["render"],
        &["list", "cases"],
        &["list", "dimensions"],
    ] {
        let help = help(args);
        assert!(
            help.contains("Directory holding jig.yaml and one directory per case"),
            "{args:?}: {help}"
        );
    }
}

#[test]
fn help_points_at_the_docs_built_into_the_binary() {
    for args in [&[][..], &["run"][..], &["lint"][..], &["render"][..]] {
        let help = help(args);
        assert!(help.contains("`jig docs <words>`"), "{args:?}: {help}");
        assert!(!help.contains("github.com"), "{args:?}: {help}");
    }
}
