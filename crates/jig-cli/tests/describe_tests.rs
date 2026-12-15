//! `jig describe`: the document a tool builds `jig run` command lines from, and the contract that
//! it only parses, so it can be run on a repository nobody has reviewed.

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{Duration, Instant},
};

use serde_json::Value;

const FIXTURE: &str = "tests/fixtures/describe";

fn describe_output(test_directory: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_jig"))
        .args(["describe", "--test-directory"])
        .arg(test_directory)
        .env("JIG_DESCRIBE_SECRET", "secret-from-the-environment")
        .output()
        .expect("jig must be runnable")
}

fn describe(test_directory: &Path) -> Value {
    let output = describe_output(test_directory);
    assert!(
        output.status.success(),
        "exit {:?}: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("describe prints one JSON document")
}

fn case<'a>(description: &'a Value, name: &str) -> &'a Value {
    description["cases"]
        .as_array()
        .expect("cases is a list")
        .iter()
        .find(|case| case["name"] == name)
        .expect("every case the test names is in the fixture")
}

fn keys(value: &Value) -> Vec<&str> {
    let mut keys: Vec<&str> = value
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys
}

/// A scratch test directory, removed first so a failed earlier run leaves nothing behind.
fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("jig-describe-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("suite/case")).expect("scratch directory");
    std::fs::write(
        root.join("suite/case/case.yaml"),
        "tasks:\n  - id: noop\n    steps:\n      - run: \"true\"\n",
    )
    .expect("scenario file");
    std::fs::write(root.join("suite/jig.yaml"), "{}\n").expect("jig.yaml");
    root
}

#[test]
fn the_suite_is_described_with_counts_and_default_combinations() {
    let description = describe(Path::new(FIXTURE));

    assert_eq!(description["schema"], 1);
    assert_eq!(description["jig_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        description["operators"],
        serde_json::json!([
            {"name": "commons", "version": "0.0.0-dev"},
            {"name": "product", "version": "0.0.0-dev"},
        ])
    );
    let product = &description["dimensions"][1];
    assert_eq!(product["name"], "product_version");
    assert_eq!(product["type"], "image");
    assert_eq!(product["values"], serde_json::json!(["1.0.0", "2.0.0"]));
    assert_eq!(
        product["custom_images"],
        serde_json::json!({"2.0.0": "oci.example.test/product:2.0.0-dev"})
    );
    assert_eq!(description["dimensions"][2]["type"], "bool");

    let wide = case(&description, "wide");
    assert_eq!(
        wide["combinations"],
        serde_json::json!({"plain": 1, "all": 12, "presets": {"nightly": 3, "only_narrow": 0}})
    );
    assert_eq!(
        wide["default_combination"],
        "flavour=plain,product_version=1.0.0,use_tls=false"
    );
    assert_eq!(wide["all_combinations"].as_array().map(Vec::len), Some(12));

    // `last` in the case narrows its default as well as its matrix.
    let narrow = case(&description, "narrow");
    assert_eq!(
        narrow["dimensions"][0],
        serde_json::json!({"name": "product_version", "selector": "last"})
    );
    assert_eq!(
        narrow["default_combination"],
        "flavour=plain,product_version=2.0.0"
    );
    assert_eq!(narrow["combinations"]["presets"]["only_narrow"], 1);

    let solo = case(&description, "solo");
    assert_eq!(solo["exclusive"], true);
    assert_eq!(solo["default_combination"], "");
    assert_eq!(solo["known_defect"], serde_json::Value::Null);

    // As written: evaluating the condition would render a template.
    assert_eq!(
        wide["known_defect"],
        serde_json::json!({
            "ref": "https://github.com/stackabletech/example/issues/1",
            "reason": "TLS is configured and not enforced",
            "if": "dimensions.use_tls",
        })
    );
}

/// The contract a caller builds on: removing or renaming a field has to raise `schema`, and this
/// test is where that is noticed.
#[test]
fn the_documents_fields_are_the_schema_1_set() {
    let description = describe(Path::new(FIXTURE));

    assert_eq!(
        keys(&description),
        [
            "cases",
            "consts",
            "default_preset",
            "dimensions",
            "jig_version",
            "operators",
            "presets",
            "run_flags",
            "schema",
            "test_directory"
        ]
    );
    assert_eq!(
        keys(case(&description, "wide")),
        [
            "all_combinations",
            "combinations",
            "consts",
            "default_combination",
            "dimensions",
            "exclusive",
            "known_defect",
            "name"
        ]
    );
    assert_eq!(
        keys(&case(&description, "wide")["known_defect"]),
        ["if", "reason", "ref"]
    );
    assert_eq!(
        keys(&description["dimensions"][0]),
        [
            "custom_images",
            "default",
            "name",
            "type",
            "used_by",
            "values"
        ]
    );
    assert_eq!(keys(&description["operators"][0]), ["name", "version"]);
    assert_eq!(
        keys(&case(&description, "wide")["combinations"]),
        ["all", "plain", "presets"]
    );
    assert_eq!(
        keys(&case(&description, "wide")["dimensions"][0]),
        ["name", "selector"]
    );
    assert_eq!(
        keys(&description["presets"][0]),
        ["cases", "name", "others", "set"]
    );
    assert_eq!(
        keys(&description["run_flags"][0]),
        [
            "default",
            "heading",
            "help",
            "long",
            "possible_values",
            "repeatable",
            "value_name"
        ]
    );
}

/// `jig list cases --expanded` lists the same combinations, and marks the same default. A case
/// without dimensions is `""` here and `(no dimensions)` there.
#[test]
fn the_combinations_are_the_ones_jig_list_cases_lists() {
    let description = describe(Path::new(FIXTURE));
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args(["list", "cases", "--expanded", "--test-directory", FIXTURE])
        .output()
        .expect("jig must be runnable");
    let listing = String::from_utf8_lossy(&output.stdout);

    let mut listed: Vec<(String, Vec<String>, Option<String>)> = Vec::new();
    for line in listing.lines() {
        if let Some(combination) = line.strip_prefix("  ") {
            if combination.starts_with("jig run") {
                continue;
            }
            let (combination, default) = match combination.strip_suffix("  (default)") {
                Some(combination) => (combination, true),
                None => (combination, false),
            };
            let combination = if combination == "(no dimensions)" {
                String::new()
            } else {
                combination.to_string()
            };
            let (_, combinations, marked) = listed.last_mut().expect("a case header comes first");
            if default {
                *marked = Some(combination.clone());
            }
            combinations.push(combination);
        } else if let Some((name, _)) = line.split_once(" (") {
            listed.push((name.to_string(), Vec::new(), None));
        }
    }

    let described: Vec<(String, Vec<String>, Option<String>)> = description["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .map(|case| {
            (
                case["name"].as_str().expect("name").to_string(),
                case["all_combinations"]
                    .as_array()
                    .expect("combinations")
                    .iter()
                    .map(|c| c.as_str().expect("a string").to_string())
                    .collect(),
                case["default_combination"]
                    .as_str()
                    .map(ToString::to_string),
            )
        })
        .collect();
    assert_eq!(described, listed, "{listing}");
}

/// The point of the combination strings: `--set <string>` selects exactly that combination. The
/// fixture's cases echo their dimensions, so the rendered command shows which one was selected.
#[test]
fn set_with_a_listed_combination_selects_that_combination() {
    let description = describe(Path::new(FIXTURE));

    for case in description["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        for combination in case["all_combinations"].as_array().expect("combinations") {
            let combination = combination.as_str().expect("a string");
            let mut command = Command::new(env!("CARGO_BIN_EXE_jig"));
            command.args(["render", "--test-directory", FIXTURE, "--case", name]);
            if !combination.is_empty() {
                command.args(["--set", combination]);
            }
            let output = command.output().expect("jig must be runnable");
            let rendered = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success(),
                "{name} --set {combination}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            if !combination.is_empty() {
                assert!(
                    rendered
                        .lines()
                        .any(|line| line == format!("echo {combination}")),
                    "{name} --set {combination} rendered:\n{rendered}"
                );
            }
        }
    }
}

#[test]
fn consts_are_named_without_their_values() {
    let output = describe_output(Path::new(FIXTURE));
    let stdout = String::from_utf8_lossy(&output.stdout);

    let description: Value = serde_json::from_str(&stdout).expect("JSON");
    assert_eq!(description["consts"], serde_json::json!(["admin_password"]));
    assert_eq!(
        case(&description, "wide")["consts"],
        serde_json::json!(["case_secret"])
    );
    assert!(!stdout.contains("fixture-const-value"), "{stdout}");
    assert!(!stdout.contains("fixture-case-const-value"), "{stdout}");
}

/// The flags come from `jig run`'s own definition, with the syntax a form needs.
#[test]
fn run_flags_carry_their_syntax() {
    let description = describe(Path::new(FIXTURE));
    let flag = |long: &str| {
        description["run_flags"]
            .as_array()
            .expect("run_flags")
            .iter()
            .find(|flag| flag["long"] == long)
            .unwrap_or_else(|| panic!("no --{long}"))
            .clone()
    };

    assert_eq!(flag("operator")["value_name"], "NAME=VERSION");
    assert_eq!(flag("operator")["repeatable"], true);
    assert_eq!(flag("set")["value_name"], "DIMENSION=VALUE");
    assert_eq!(flag("set")["repeatable"], true);
    assert_eq!(flag("all")["value_name"], Value::Null);
    assert_eq!(flag("all")["possible_values"], serde_json::json!([]));
    assert_eq!(
        flag("cleanup")["possible_values"],
        serde_json::json!(["always", "on-success", "never"])
    );
    assert_eq!(flag("cleanup")["default"], "on-success");
    for long in [
        "case",
        "preset",
        "release",
        "skip-operator",
        "skip-release",
        "shard",
        "parallel",
        "repeat",
        "fail-fast",
        "timeout",
        "context",
    ] {
        flag(long);
    }
}

#[test]
fn the_case_flag_of_jig_run_is_repeatable() {
    let description = describe(Path::new(FIXTURE));
    let case = description["run_flags"]
        .as_array()
        .expect("run_flags")
        .iter()
        .find(|flag| flag["long"] == "case")
        .expect("no --case")
        .clone();

    assert_eq!(case["repeatable"], true);
}

/// A template is never rendered, so `get_env` in a case or `jig.yaml` reaches nothing.
#[test]
fn a_template_reading_the_environment_is_not_rendered() {
    let root = scratch("get-env");
    std::fs::write(
        root.join("suite/jig.yaml"),
        "consts:\n  leak: \"{{ get_env(name='JIG_DESCRIBE_SECRET') }}\"\n\
         presets:\n  p:\n    set: {}\n",
    )
    .expect("jig.yaml");
    std::fs::write(
        root.join("suite/case/manifest.yaml"),
        "data:\n  x: \"{{ get_env(name='JIG_DESCRIBE_SECRET') }}\"\n",
    )
    .expect("manifest");

    let output = describe_output(&root.join("suite"));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(output.status.success(), "{stderr}");
    assert!(!stdout.contains("secret-from-the-environment"), "{stdout}");
    assert!(!stderr.contains("secret-from-the-environment"), "{stderr}");
    let _ = std::fs::remove_dir_all(root);
}

/// A manifest's `$jig/fromFile` is never followed: describe reads no manifest.
#[test]
fn a_from_file_outside_the_suite_is_not_read() {
    let root = scratch("from-file");
    std::fs::write(root.join("outside.txt"), "content-outside-the-suite").expect("outside");
    std::fs::write(
        root.join("suite/case/manifest.yaml"),
        "data:\n  x:\n    $jig/fromFile: ../../outside.txt\n",
    )
    .expect("manifest");

    let output = describe_output(&root.join("suite"));

    assert!(output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("content-outside-the-suite"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_scenario_file_linked_outside_the_suite_is_refused() {
    let root = scratch("link-scenario");
    std::fs::write(
        root.join("outside.yaml"),
        "dimensions: [content-outside-the-suite]\n",
    )
    .expect("outside");
    std::fs::remove_file(root.join("suite/case/case.yaml")).expect("remove");
    std::os::unix::fs::symlink(root.join("outside.yaml"), root.join("suite/case/case.yaml"))
        .expect("symlink");

    let output = describe_output(&root.join("suite"));
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("resolves outside the test directory"),
        "{stderr}"
    );
    assert!(!stderr.contains("content-outside-the-suite"), "{stderr}");
    assert!(output.stdout.is_empty());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_jig_yaml_linked_outside_the_suite_is_refused() {
    let root = scratch("link-config");
    std::fs::write(root.join("outside.yaml"), "{}\n").expect("outside");
    std::fs::remove_file(root.join("suite/jig.yaml")).expect("remove");
    std::os::unix::fs::symlink(root.join("outside.yaml"), root.join("suite/jig.yaml"))
        .expect("symlink");

    let output = describe_output(&root.join("suite"));
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("resolves outside the test directory"),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// Twenty dimensions of two values each are about a million combinations. The bound refuses them
/// before any is built.
#[test]
fn a_huge_matrix_is_refused_without_being_expanded() {
    let root = scratch("huge-matrix");
    let mut dimensions = String::new();
    let mut used = String::new();
    for i in 0..20 {
        write!(
            dimensions,
            "  d{i}:\n    values: [\"a\", \"b\"]\n    default: \"a\"\n"
        )
        .expect("writing to a String cannot fail");
        writeln!(used, "  - d{i}").expect("writing to a String cannot fail");
    }
    std::fs::write(
        root.join("suite/jig.yaml"),
        format!("dimensions:\n{dimensions}"),
    )
    .expect("jig.yaml");
    std::fs::write(
        root.join("suite/case/case.yaml"),
        format!("dimensions:\n{used}tasks:\n  - id: noop\n    steps:\n      - run: \"true\"\n"),
    )
    .expect("scenario");

    let started = Instant::now();
    let output = describe_output(&root.join("suite"));
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("more than 10000 combinations"), "{stderr}");
    assert!(started.elapsed() < Duration::from_secs(10));
    let _ = std::fs::remove_dir_all(root);
}

/// Each case stays under the per-case bound, and together they exceed the suite's.
#[test]
fn many_cases_just_under_the_bound_are_refused_together() {
    let root = scratch("many-cases");
    let mut dimensions = String::new();
    let mut used = String::new();
    for i in 0..13 {
        write!(
            dimensions,
            "  d{i}:\n    values: [\"a\", \"b\"]\n    default: \"a\"\n"
        )
        .expect("writing to a String cannot fail");
        writeln!(used, "  - d{i}").expect("writing to a String cannot fail");
    }
    std::fs::write(
        root.join("suite/jig.yaml"),
        format!("dimensions:\n{dimensions}"),
    )
    .expect("jig.yaml");
    for case in ["one", "two", "three"] {
        std::fs::create_dir_all(root.join("suite").join(case)).expect("case directory");
        std::fs::write(
            root.join("suite").join(case).join(format!("{case}.yaml")),
            format!("dimensions:\n{used}tasks:\n  - id: noop\n    steps:\n      - run: \"true\"\n"),
        )
        .expect("scenario");
    }

    let started = Instant::now();
    let output = describe_output(&root.join("suite"));
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("the suite has more than 20000 combinations"),
        "{stderr}"
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn an_oversized_file_is_refused() {
    let root = scratch("oversized");
    let padding = "# padding\n".repeat(120_000);
    std::fs::write(root.join("suite/jig.yaml"), format!("{padding}{{}}\n")).expect("jig.yaml");

    let output = describe_output(&root.join("suite"));
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("more than the 1048576 describe reads"),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// Aliases that expand to billions of nodes are refused by the YAML parser itself.
#[test]
fn a_yaml_alias_bomb_is_refused() {
    let root = scratch("alias-bomb");
    let mut levels = vec![r#"a: &a ["x","x","x","x","x","x","x","x","x","x"]"#.to_string()];
    let mut previous = 'a';
    for name in "bcdefghi".chars() {
        let refs = vec![format!("*{previous}"); 10].join(",");
        levels.push(format!("{name}: &{name} [{refs}]"));
        previous = name;
    }
    let mut body = String::new();
    for level in &levels {
        writeln!(body, "    {level}").expect("writing to a String cannot fail");
    }
    std::fs::write(
        root.join("suite/jig.yaml"),
        format!("consts:\n  bomb:\n{body}"),
    )
    .expect("jig.yaml");

    let started = Instant::now();
    let output = describe_output(&root.join("suite"));

    assert_eq!(output.status.code(), Some(2));
    assert!(started.elapsed() < Duration::from_secs(10));
    let _ = std::fs::remove_dir_all(root);
}
