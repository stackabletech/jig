use serde_yaml::Value;

const ASSERTION_LABEL_KEY: &str = "bbq.stackable.tech/assertion";

/// `$bbq/exact: true` inside a mapping makes that mapping an exact match: keys the live object
/// carries but the assertion does not declare become mismatches.
///
/// It lives in the document rather than in a label because it is a per-subtree matching rule, not
/// a fact about the document. Writing it inside the mapping it governs also means there is no path
/// syntax to invent, and no separator to pack several paths into.
///
/// Scoped to the mapping it appears in and deliberately not inherited: `metadata` carries a uid and
/// a resourceVersion nobody wants to declare, so an exactness that spread downwards would be
/// unusable on any real resource.
pub const EXACT_KEY: &str = "$bbq/exact";

#[derive(Debug, Clone)]
pub struct FieldDiff {
    pub mismatches: Vec<Mismatch>,
}

#[derive(Debug, Clone)]
pub struct Mismatch {
    /// Path segments, not a joined string: Kubernetes keys contain dots (`zoo.cfg`,
    /// `logback.xml`), so a joined path cannot be split back apart.
    pub segments: Vec<String>,
    pub expected: String,
    pub actual: String,
}

impl Mismatch {
    /// The path as one string, quoting any segment containing a dot so `data."zoo.cfg"` cannot be
    /// misread as two levels.
    pub fn path(&self) -> String {
        self.segments
            .iter()
            .map(|s| quote_segment(s))
            .collect::<Vec<_>>()
            .join(".")
    }
}

fn quote_segment(segment: &str) -> String {
    if segment.contains('.') {
        format!("\"{segment}\"")
    } else {
        segment.to_string()
    }
}

impl std::fmt::Display for FieldDiff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for m in &self.mismatches {
            writeln!(f, "  {}:", m.path())?;
            writeln!(f, "-   {}", m.actual)?;
            writeln!(f, "+   {}", m.expected)?;
        }
        Ok(())
    }
}

/// Compare expected fields against actual. Extra fields in actual are ignored.
/// Returns Ok(()) if all expected fields match, or Err(FieldDiff) with mismatches.
pub fn match_fields(expected: &Value, actual: &Value) -> Result<(), FieldDiff> {
    let cleaned = strip_assertion_labels(expected);
    let mut mismatches = Vec::new();
    compare_values(&cleaned, actual, &mut Vec::new(), &mut mismatches);
    if mismatches.is_empty() {
        Ok(())
    } else {
        Err(FieldDiff { mismatches })
    }
}

/// Remove the bbq assertion label from metadata.labels, and remove
/// the labels key entirely if it becomes empty.
fn strip_assertion_labels(value: &Value) -> Value {
    let mut value = value.clone();
    if let Some(metadata) = value.get_mut("metadata") {
        let emptied = match metadata.get_mut("labels") {
            Some(Value::Mapping(map)) => {
                map.remove(ASSERTION_LABEL_KEY);
                map.is_empty()
            }
            _ => false,
        };
        // An assertion whose only label was ours would otherwise be left matching on an empty
        // labels map, which no real resource has.
        if let (true, Value::Mapping(meta_map)) = (emptied, metadata) {
            meta_map.remove("labels");
        }
    }
    value
}

/// How many differing lines to show per side before eliding, when a value is a whole file.
const MAX_DIFF_LINES: usize = 20;

pub fn render_diff(kind: &str, name: &str, diff: &FieldDiff) -> String {
    let mut output = format!("Assertion failed: {kind}/{name}\n\n");
    let mut previous: &[String] = &[];

    for m in &diff.mismatches {
        let last = m.segments.len().saturating_sub(1);
        // Parents already on screen from the previous mismatch are not repeated. Counted as a
        // common prefix rather than compared per level: once the paths diverge, every deeper level
        // has to be printed even if a name happens to coincide.
        let shared = m
            .segments
            .iter()
            .zip(previous)
            .take_while(|(a, b)| a == b)
            .count();

        for (i, segment) in m.segments.iter().enumerate() {
            let indent = "  ".repeat(i + 1);
            let segment = quote_segment(segment);

            if i < last {
                if i >= shared {
                    output.push_str(&format!("{indent}{segment}:\n"));
                }
            } else if m.actual.contains('\n') || m.expected.contains('\n') {
                // Whole-file values. Printing both in full buries the one changed line, which is
                // exactly what exact matching exists to catch, so show only what differs.
                output.push_str(&format!("{indent}{segment}:\n"));
                let inner = "  ".repeat(i + 2);
                write_lines(&mut output, &inner, '-', &lines_only_in(&m.actual, &m.expected));
                write_lines(&mut output, &inner, '+', &lines_only_in(&m.expected, &m.actual));
            } else {
                output.push_str(&format!("{indent}-   {segment}: {}\n", m.actual));
                output.push_str(&format!("{indent}+   {segment}: {}\n", m.expected));
            }
        }

        previous = &m.segments;
    }
    output
}

fn write_lines(output: &mut String, indent: &str, marker: char, lines: &[&str]) {
    for line in lines.iter().take(MAX_DIFF_LINES) {
        output.push_str(&format!("{indent}{marker}   {line}\n"));
    }
    if let Some(elided) = lines.len().checked_sub(MAX_DIFF_LINES).filter(|n| *n > 0) {
        output.push_str(&format!("{indent}{marker}   ... {elided} more line(s)\n"));
    }
}

/// Lines occurring in `a` more often than in `b`, in their original order.
///
/// A multiset difference rather than a positional one. These values are generated config files
/// with stable ordering, where the realistic change is a line added, removed or edited — and a
/// positional comparison would report every line after an insertion as changed. The TLS
/// combinations of `zoo.cfg` insert lines exactly like that.
fn lines_only_in<'a>(a: &'a str, b: &str) -> Vec<&'a str> {
    let mut available: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for line in b.lines() {
        *available.entry(line).or_default() += 1;
    }

    a.lines()
        .filter(|line| match available.get_mut(line) {
            Some(count) if *count > 0 => {
                *count -= 1;
                false
            }
            _ => true,
        })
        .collect()
}

fn compare_values(
    expected: &Value,
    actual: &Value,
    path: &mut Vec<String>,
    mismatches: &mut Vec<Mismatch>,
) {
    match (expected, actual) {
        (Value::Mapping(exp_map), Value::Mapping(act_map)) => {
            let exact = exp_map
                .get(EXACT_KEY)
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            for (key, exp_val) in exp_map {
                if key.as_str() == Some(EXACT_KEY) {
                    continue;
                }

                path.push(key_name(key));

                match act_map.get(key) {
                    Some(act_val) => compare_values(exp_val, act_val, path, mismatches),
                    None => mismatches.push(Mismatch {
                        segments: path.clone(),
                        expected: format_value(exp_val),
                        actual: "<missing>".to_string(),
                    }),
                }

                path.pop();
            }

            if exact {
                for (key, act_val) in act_map {
                    if exp_map.contains_key(key) {
                        continue;
                    }

                    path.push(key_name(key));
                    mismatches.push(Mismatch {
                        segments: path.clone(),
                        expected: "<absent>".to_string(),
                        actual: format_value(act_val),
                    });
                    path.pop();
                }
            }
        }
        (Value::Sequence(exp_seq), Value::Sequence(act_seq)) => {
            for (i, exp_item) in exp_seq.iter().enumerate() {
                path.push(format!("[{i}]"));

                match act_seq.get(i) {
                    Some(act_item) => compare_values(exp_item, act_item, path, mismatches),
                    None => mismatches.push(Mismatch {
                        segments: path.clone(),
                        expected: format_value(exp_item),
                        actual: "<missing>".to_string(),
                    }),
                }

                path.pop();
            }
        }
        _ => {
            if expected != actual {
                mismatches.push(Mismatch {
                    segments: path.clone(),
                    expected: format_value(expected),
                    actual: format_value(actual),
                });
            }
        }
    }
}

fn key_name(key: &Value) -> String {
    key.as_str()
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("{key:?}"))
}

fn format_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "<null>".to_string(),
        other => format!("{other:?}"),
    }
}
