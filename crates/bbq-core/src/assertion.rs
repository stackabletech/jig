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
    pub path: String,
    pub expected: String,
    pub actual: String,
}

impl std::fmt::Display for FieldDiff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for m in &self.mismatches {
            writeln!(f, "  {}:", m.path)?;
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
    compare_values(&cleaned, actual, &mut String::new(), &mut mismatches);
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

pub fn render_diff(kind: &str, name: &str, diff: &FieldDiff) -> String {
    let mut output = format!("Assertion failed: {kind}/{name}\n\n");
    for m in &diff.mismatches {
        let parts: Vec<&str> = m.path.split('.').collect();
        for (i, part) in parts.iter().enumerate() {
            if i < parts.len() - 1 {
                output.push_str(&format!("{}{}:\n", "  ".repeat(i + 1), part));
            } else {
                output.push_str(&format!("{}-   {}: {}\n", "  ".repeat(i + 1), part, m.actual));
                output.push_str(&format!("{}+   {}: {}\n", "  ".repeat(i + 1), part, m.expected));
            }
        }
    }
    output
}

fn compare_values(
    expected: &Value,
    actual: &Value,
    path: &mut String,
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

                let fallback = format!("{key:?}");
                let key_str = key.as_str().unwrap_or(&fallback);

                let prev_len = path.len();
                if !path.is_empty() {
                    path.push('.');
                }
                path.push_str(key_str);

                match act_map.get(key) {
                    Some(act_val) => compare_values(exp_val, act_val, path, mismatches),
                    None => mismatches.push(Mismatch {
                        path: path.clone(),
                        expected: format_value(exp_val),
                        actual: "<missing>".to_string(),
                    }),
                }

                path.truncate(prev_len);
            }

            if exact {
                for (key, act_val) in act_map {
                    if exp_map.contains_key(key) {
                        continue;
                    }

                    let fallback = format!("{key:?}");
                    let key_str = key.as_str().unwrap_or(&fallback);

                    let prev_len = path.len();
                    if !path.is_empty() {
                        path.push('.');
                    }
                    path.push_str(key_str);

                    mismatches.push(Mismatch {
                        path: path.clone(),
                        expected: "<absent>".to_string(),
                        actual: format_value(act_val),
                    });

                    path.truncate(prev_len);
                }
            }
        }
        (Value::Sequence(exp_seq), Value::Sequence(act_seq)) => {
            for (i, exp_item) in exp_seq.iter().enumerate() {
                let prev_len = path.len();
                path.push_str(&format!("[{i}]"));

                match act_seq.get(i) {
                    Some(act_item) => compare_values(exp_item, act_item, path, mismatches),
                    None => mismatches.push(Mismatch {
                        path: path.clone(),
                        expected: format_value(exp_item),
                        actual: "<missing>".to_string(),
                    }),
                }

                path.truncate(prev_len);
            }
        }
        _ => {
            if expected != actual {
                mismatches.push(Mismatch {
                    path: path.clone(),
                    expected: format_value(expected),
                    actual: format_value(actual),
                });
            }
        }
    }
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
