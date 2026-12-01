//! The Prometheus text exposition format, read far enough for `$jig/metric` to make claims about
//! samples: a name, labels and a value per line, comments and the type metadata skipped.
//!
//! OpenMetrics text reads the same way for what this keeps: `# EOF` is a comment, and an exemplar
//! or a timestamp after the value is ignored. A metric name in quotes inside the braces, which
//! Prometheus 3 allows for names outside the classic character set, is not supported and is a
//! parse error naming the line.
use anyhow::{Result, bail};

/// One sample line.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub name: String,
    /// In the order the line has them. A label written twice is kept twice; the exposition format
    /// forbids it and nothing here relies on it not happening.
    pub labels: Vec<(String, String)>,
    pub value: f64,
    /// The value as the line spells it, so a failure shows `1.0E9` rather than `1000000000`.
    pub value_text: String,
}

impl Sample {
    /// The sample as the exposition format writes it, label values escaped.
    pub fn display(&self) -> String {
        if self.labels.is_empty() {
            format!("{} {}", self.name, self.value_text)
        } else {
            format!("{}{}", self.name, self.labels_and_value())
        }
    }

    /// The sample without its name: `{request="Metadata"} 17.0`, or `17.0` with no labels.
    pub fn labels_and_value(&self) -> String {
        if self.labels.is_empty() {
            return self.value_text.clone();
        }
        let labels: Vec<String> = self
            .labels
            .iter()
            .map(|(name, value)| format!("{name}=\"{}\"", escape(value)))
            .collect();
        format!("{{{}}} {}", labels.join(","), self.value_text)
    }
}

fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// Every sample in `text`, in order.
///
/// A line that is neither blank, a comment nor a sample is an error naming it: a body that is an
/// HTML error page or a JSON document is a finding about the endpoint, not a metric that is missing.
pub fn parse(text: &str) -> Result<Vec<Sample>> {
    let mut samples = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match parse_line(line) {
            Ok(sample) => samples.push(sample),
            Err(error) => bail!(
                "line {} is not a Prometheus sample ({error}): {}",
                index + 1,
                clip(line)
            ),
        }
    }
    Ok(samples)
}

fn clip(line: &str) -> String {
    const MAX: usize = 100;
    if line.chars().count() <= MAX {
        return line.to_string();
    }
    let mut out: String = line.chars().take(MAX).collect();
    out.push('…');
    out
}

/// Whether `name` is a metric name in the classic character set, `[a-zA-Z_:][a-zA-Z0-9_:]*`.
pub fn is_metric_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == ':')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
}

fn parse_line(line: &str) -> Result<Sample> {
    let name_end = line
        .find(|c: char| c == '{' || c.is_whitespace())
        .unwrap_or(line.len());
    let name = &line[..name_end];
    if !is_metric_name(name) {
        bail!("no metric name at its start");
    }
    let mut rest = &line[name_end..];

    let mut labels = Vec::new();
    if let Some(inside) = rest.strip_prefix('{') {
        let (parsed, after) = parse_labels(inside)?;
        labels = parsed;
        rest = after;
    }

    let value_text = rest
        .split_whitespace()
        .next()
        .ok_or_else(|| anyhow::anyhow!("no value"))?;
    let value = value_text
        .parse::<f64>()
        .map_err(|_| anyhow::anyhow!("the value {value_text:?} is not a number"))?;

    Ok(Sample {
        name: name.to_string(),
        labels,
        value,
        value_text: value_text.to_string(),
    })
}

/// The labels after a `{`, and what follows the closing `}`.
fn parse_labels(mut rest: &str) -> Result<(Vec<(String, String)>, &str)> {
    let mut labels = Vec::new();
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix('}') {
            return Ok((labels, after));
        }
        let name_end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        let name = &rest[..name_end];
        if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
            bail!("a label without a name");
        }
        rest = rest[name_end..].trim_start();
        rest = rest
            .strip_prefix('=')
            .ok_or_else(|| anyhow::anyhow!("label {name} has no '='"))?
            .trim_start();
        rest = rest
            .strip_prefix('"')
            .ok_or_else(|| anyhow::anyhow!("label {name}'s value is not quoted"))?;

        let mut value = String::new();
        let mut chars = rest.char_indices();
        let end = loop {
            match chars.next() {
                Some((at, '"')) => break at,
                Some((_, '\\')) => match chars.next() {
                    Some((_, 'n')) => value.push('\n'),
                    Some((_, c)) => value.push(c),
                    None => bail!("label {name}'s value is never closed"),
                },
                Some((_, c)) => value.push(c),
                None => bail!("label {name}'s value is never closed"),
            }
        };
        labels.push((name.to_string(), value));
        rest = rest[end + 1..].trim_start();
        if let Some(after) = rest.strip_prefix(',') {
            rest = after;
        } else if !rest.starts_with('}') {
            bail!("no ',' or '}}' after label {name}");
        }
    }
}
