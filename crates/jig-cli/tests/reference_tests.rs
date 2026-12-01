//! Every user-visible name has to appear in `docs/reference.md` or `docs/operations.md`.
//!
//! The reference is only worth having if it stays true, and the way it stops being true is a
//! feature landing without its section. This catches that, at the cost of nothing: each list below
//! is read from the thing that defines it rather than restated here, so a new directive, fact, or
//! CLI flag joins the check automatically and fails until it is documented.
//!
//! What it cannot check is whether the prose is *correct* — writing the reference turned up four
//! behaviours the old docs described wrongly, and no test would have caught any of them. This
//! guards against omission only.

use std::{collections::HashMap, path::PathBuf, process::Command};

fn doc(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs")
        .join(name)
        .canonicalize()
        .expect("the page must exist under docs/");
    std::fs::read_to_string(path).expect("the page under docs/ must be readable")
}

/// Both pages, since a name counts as documented on either.
fn reference() -> String {
    doc("reference.md") + &doc("operations.md")
}

#[test]
fn every_directive_is_documented() {
    let reference = reference();
    for directive in jig_core::assertion::Directive::ALL.map(jig_core::assertion::Directive::key) {
        assert!(
            reference.contains(directive),
            "`{directive}` is not in docs/reference.md — add it under Matchers and directives"
        );
    }
}

#[test]
fn every_cluster_fact_is_documented() {
    let reference = reference();
    for fact in jig_core::facts::KNOWN_FACTS {
        assert!(
            reference.contains(&format!("`{fact}`")),
            "cluster fact `{fact}` is not in docs/reference.md — add a row to the fact table"
        );
    }
}

/// The Traces / OpenTelemetry section alone, so a name mentioned elsewhere, such as a span in an
/// unrelated table, does not count as documenting it.
fn traces_section() -> String {
    let reference = doc("operations.md");
    let start = reference
        .find("## Traces / OpenTelemetry")
        .expect("docs/operations.md must have a Traces / OpenTelemetry section");
    let rest = &reference[start..];
    let end = ["\n## ", "\n### "]
        .iter()
        .filter_map(|heading| rest[1..].find(heading).map(|i| i + 1))
        .min()
        .unwrap_or(rest.len());
    rest[..end].to_string()
}

/// `jig.dimension` is a prefix, documented as `jig.dimension.<name>`.
#[test]
fn every_telemetry_attribute_is_documented() {
    let section = traces_section();
    for name in jig_core::telemetry::ATTRIBUTES {
        assert!(
            section.contains(&format!("`{name}`")) || section.contains(&format!("`{name}.<")),
            "attribute `{name}` is not in the Traces / OpenTelemetry section of docs/operations.md — add \
             it to the attribute list"
        );
    }
}

#[test]
fn every_telemetry_span_is_documented() {
    let section = traces_section();
    for name in jig_core::telemetry::SPANS {
        assert!(
            section.contains(&format!("| `{name} ")) || section.contains(&format!("| `{name}`")),
            "span `{name}` is not in the Traces / OpenTelemetry section of docs/operations.md — add a \
             row to the span table"
        );
    }
}

#[test]
fn every_telemetry_span_event_is_documented() {
    let section = traces_section();
    for name in jig_core::telemetry::SPAN_EVENTS {
        assert!(
            section.contains(&format!("`{name}`")),
            "span event `{name}` is not in the Traces / OpenTelemetry section of docs/operations.md"
        );
    }
}

/// Read off a live renderer rather than listed here, so a variable added to the template context
/// without a table row fails this.
#[test]
fn every_template_variable_is_documented() {
    let reference = reference();
    let renderer = jig_core::template::TemplateRenderer::new(
        "ns",
        &HashMap::default(),
        &HashMap::default(),
        &jig_core::facts::ClusterFacts::detect(&[]),
        std::path::Path::new("."),
    )
    .with_vars(&HashMap::default())
    .with_operators("0.0.0-dev")
    .with_release(Some("26.11"));

    for name in renderer.variable_names() {
        assert!(
            reference.contains(&format!("{{{{ {name}")),
            "template variable `{{{{ {name} }}}}` is not in docs/reference.md — add a row to the \
             templating table"
        );
    }
}

/// Walks `--help` for the bare binary and every subcommand. Long flags only: the reference
/// documents those, and a short alias is not a separate feature.
///
/// The subcommands are *discovered* rather than listed. A hardcoded list meant `lint` and
/// `list dimensions` were both added without their flags being documented and the guard said nothing
/// — the same failure the rest of this file exists to prevent, in the file meant to prevent it.
#[test]
fn every_cli_flag_is_documented() {
    let reference = reference();
    let mut missing = Vec::new();

    for args in command_paths() {
        let help = help_for(&args);
        let command = format!("jig {}", args.join(" ")).trim_end().to_string();

        for flag in long_flags(&help) {
            // --help is clap's, not jig's, and documenting it would be noise.
            if flag == "--help" {
                continue;
            }
            if !reference.contains(&flag) {
                missing.push(format!("{command} {flag}"));
            }
        }
    }

    assert!(
        missing.is_empty(),
        "not in docs/reference.md, add them to the flag table: {missing:?}"
    );
}

fn help_for(args: &[String]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args(args)
        .arg("--help")
        .output()
        .expect("jig --help must run");
    String::from_utf8_lossy(&output.stdout).to_string()
}

/// The bare binary and every leaf subcommand, found by reading `--help` rather than by being told.
fn command_paths() -> Vec<Vec<String>> {
    // The empty path is the binary itself, whose flags belong to no subcommand.
    let mut leaves = vec![Vec::new()];
    for name in listed_commands(&help_for(&[])) {
        let path = vec![name];
        let children = listed_commands(&help_for(&path));
        if children.is_empty() {
            leaves.push(path);
        } else {
            for child in children {
                let mut nested = path.clone();
                nested.push(child);
                leaves.push(nested);
            }
        }
    }
    assert!(
        leaves.len() >= 6,
        "expected the binary and its subcommands, found {leaves:?}"
    );
    leaves
}

/// The names under clap's `Commands:` heading, up to the next blank line.
fn listed_commands(help: &str) -> Vec<String> {
    help.lines()
        .skip_while(|line| !line.starts_with("Commands:"))
        .skip(1)
        .take_while(|line| !line.trim().is_empty())
        .filter_map(|line| line.split_whitespace().next())
        .filter(|name| *name != "help")
        .map(str::to_string)
        .collect()
}

fn long_flags(help: &str) -> Vec<String> {
    help.split_whitespace()
        .filter(|word| word.starts_with("--"))
        .map(|word| {
            word.trim_end_matches(|c: char| !c.is_ascii_alphanumeric())
                .to_string()
        })
        .filter(|word| word.len() > 2)
        .collect()
}

/// The one list here that is written out rather than derived, because `Step` has a hand-written
/// `Deserialize` and Rust cannot enumerate a struct's fields. So this test does *not* catch a step
/// key added without documentation — it catches one being renamed or removed, and it is the reason
/// the checklist in AGENTS.md names the reference explicitly.
#[test]
fn every_step_key_is_documented() {
    let reference = reference();
    for key in [
        "manifests",
        "run",
        "check",
        "helm",
        "patch",
        "delete",
        "timeout",
        "remains",
        "subresource",
    ] {
        assert!(
            reference.contains(&format!("`{key}:`")),
            "step key `{key}:` is not in docs/reference.md — add it under Steps"
        );
    }
}

/// Guards the test above from passing vacuously: if `long_flags` stopped extracting anything,
/// `every_cli_flag_is_documented` would go green while checking nothing at all.
#[test]
fn the_flag_walker_actually_finds_flags() {
    let output = Command::new(env!("CARGO_BIN_EXE_jig"))
        .args(["run", "--help"])
        .output()
        .expect("jig run --help must run");
    let flags = long_flags(&String::from_utf8_lossy(&output.stdout));

    assert!(
        flags.len() > 15,
        "jig run has ~19 long flags, found {}: {flags:?}",
        flags.len()
    );
    for expected in ["--case", "--all", "--poll-interval", "--no-assertions"] {
        assert!(flags.contains(&expected.to_string()), "missing {expected}");
    }
}

/// A dropped `\` continuation leaves a run of spaces inside a string literal, and the message ships
/// with a gap in the middle of a sentence.
///
/// Two user-facing `bail!` messages shipped that way. Neither was caught, because the test covering
/// them asserted a substring ending exactly where the gap began. Matched as word, gap, word, so the
/// aligned columns in the startup block and the indentation inside a format string do not count.
#[test]
fn no_string_literal_has_a_dropped_line_continuation() {
    /// A run of six or more spaces between two words, which no aligned column produces.
    fn has_gap(line: &str) -> bool {
        let bytes: Vec<char> = line.chars().collect();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == ' ' {
                let start = i;
                while i < bytes.len() && bytes[i] == ' ' {
                    i += 1;
                }
                let long_enough = i - start >= 6;
                let after_word = start > 0
                    && (bytes[start - 1].is_alphanumeric()
                        || matches!(bytes[start - 1], ',' | '.'));
                let before_word = i < bytes.len() && bytes[i].is_alphabetic();
                if long_enough && after_word && before_word {
                    return true;
                }
            } else {
                i += 1;
            }
        }
        false
    }

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found = Vec::new();

    for crate_dir in ["crates/jig-core/src", "crates/jig-cli/src"] {
        let dir = root.join(crate_dir).canonicalize().expect("src must exist");
        for entry in std::fs::read_dir(&dir).expect("src must be readable") {
            let path = entry.expect("a readable entry").path();
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("a readable source file");
            for (number, line) in source.lines().enumerate() {
                let Some(open) = line.find('"') else { continue };
                if has_gap(&line[open..]) {
                    found.push(format!(
                        "{}:{}",
                        path.file_name().unwrap_or_default().to_string_lossy(),
                        number + 1
                    ));
                }
            }
        }
    }

    assert!(
        found.is_empty(),
        "string literals with a word-gap-word run, which is a dropped continuation: {found:?}"
    );
}

/// A `\n` typed as an actual line break leaves the literal spanning two source lines.
///
/// It compiles, and it prints the same bytes, so nothing complains — but the newline is invisible
/// at the point it happens, and every whitespace-trimming hook in the repo is one edit away from
/// eating it. Quote counting carries across lines, because a trailing `\` continuation is the one
/// legitimate way a literal spans a line break here.
#[test]
fn no_string_literal_runs_past_the_end_of_its_line() {
    /// Where the scan is at the end of a line: inside a literal, or not.
    fn scan_line(line: &str, mut in_string: bool) -> bool {
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            match chars[i] {
                // A comment ends the line, but only outside a literal.
                '/' if !in_string && chars.get(i + 1) == Some(&'/') => return false,
                '\\' if in_string => i += 1,
                // `'"'` is a char literal, not an opening quote.
                '\'' if !in_string
                    && chars.get(i + 1) == Some(&'"')
                    && chars.get(i + 2) == Some(&'\'') =>
                {
                    i += 2;
                }
                '"' => in_string = !in_string,
                _ => {}
            }
            i += 1;
        }
        in_string
    }

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found = Vec::new();

    for crate_dir in ["crates/jig-core/src", "crates/jig-cli/src"] {
        let dir = root.join(crate_dir).canonicalize().expect("src must exist");
        for entry in std::fs::read_dir(&dir).expect("src must be readable") {
            let path = entry.expect("a readable entry").path();
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("a readable source file");
            let mut in_string = false;
            for (number, line) in source.lines().enumerate() {
                let open_at_end = scan_line(line, in_string);
                if open_at_end && line.trim_end().ends_with('\\') {
                    in_string = true;
                    continue;
                }
                if open_at_end {
                    found.push(format!(
                        "{}:{}",
                        path.file_name().unwrap_or_default().to_string_lossy(),
                        number + 1
                    ));
                }
                // Reset either way, so one finding does not cascade down the rest of the file.
                in_string = false;
            }
        }
    }

    assert!(
        found.is_empty(),
        "a string literal runs past the end of its line, so a newline was typed where `\\n` was \
         meant: {found:?}"
    );
}
