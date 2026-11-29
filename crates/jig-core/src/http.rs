//! The `http:` form of `run:` and `check:`: one request, sent from inside a pod, and what came back.
//!
//! The step's syntax and jig's names for a request that got no answer ([`Transport`]) are jig's own.
//! How the request is sent is not: today it is `curl` in the pod through `kubectl exec`, and every
//! line that knows that is under [`curl`], so another client changes this file and no test.
use std::{collections::BTreeMap, fmt::Write as _};

use yaml_serde::Value;

use crate::{config::Refusal, reactor::shell_quote};

/// How long a request has to get its answer, connecting included.
pub const REQUEST_TIMEOUT_SECS: u64 = 10;

/// How much of a body an event carries. A Prometheus page is thousands of lines.
pub const BODY_PREVIEW_CHARS: usize = 300;

const REQUEST_KEYS: &[&str] = &[
    "http",
    "pod",
    "container",
    "method",
    "headers",
    "json",
    "form",
    "body",
    "basic",
    "bearer",
    "ca",
    "cert",
    "key",
    "insecure",
    "response",
];

/// What a `control:` may change. Not the URL or the pod, so the control reaches the same server as
/// the request by construction.
const CONTROL_KEYS: &[&str] = &[
    "method", "headers", "json", "form", "body", "basic", "bearer", "ca", "cert", "key",
    "insecure", "response",
];

/// Keys a `control:` replaces together: one of them in the control drops the request's others, so
/// a control sending `basic:` to a request with `bearer:` does not end up with both.
const CONTROL_GROUPS: &[&[&str]] = &[
    &["json", "form", "body"],
    &["basic", "bearer"],
    &["ca", "insecure"],
    &["cert", "key"],
];

/// The alerts of RFC 8446 and RFC 5246, by the names the RFCs give them.
pub const TLS_ALERTS: &[&str] = &[
    "close_notify",
    "unexpected_message",
    "bad_record_mac",
    "decryption_failed",
    "record_overflow",
    "decompression_failure",
    "handshake_failure",
    "no_certificate",
    "bad_certificate",
    "unsupported_certificate",
    "certificate_revoked",
    "certificate_expired",
    "certificate_unknown",
    "illegal_parameter",
    "unknown_ca",
    "access_denied",
    "decode_error",
    "decrypt_error",
    "export_restriction",
    "protocol_version",
    "insufficient_security",
    "internal_error",
    "inappropriate_fallback",
    "user_canceled",
    "no_renegotiation",
    "missing_extension",
    "unsupported_extension",
    "certificate_unobtainable",
    "unrecognized_name",
    "bad_certificate_status_response",
    "bad_certificate_hash_value",
    "unknown_psk_identity",
    "certificate_required",
    "no_application_protocol",
];

/// How a request got no answer, by jig's names for it, which are what `rejected:` takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transport {
    ConnectionRefused,
    HostNotFound,
    TimedOut,
    CertificateNotTrusted,
    CertificateNameMismatch,
    /// The server ended the handshake with this alert, by its RFC name.
    TlsAlert(String),
    /// An `https` request to a port that speaks plain HTTP.
    NotTls,
    /// An `http` request to a port that speaks TLS.
    TlsOnly,
}

impl Transport {
    pub fn name(&self) -> String {
        match self {
            Self::ConnectionRefused => "connection refused".to_string(),
            Self::HostNotFound => "host not found".to_string(),
            Self::TimedOut => "timed out".to_string(),
            Self::CertificateNotTrusted => "certificate not trusted".to_string(),
            Self::CertificateNameMismatch => "certificate name mismatch".to_string(),
            Self::TlsAlert(alert) => format!("TLS alert {alert}"),
            Self::NotTls => "not TLS".to_string(),
            Self::TlsOnly => "TLS only".to_string(),
        }
    }

    /// The failure `name` names, for a name exactly as [`Self::name`] gives it.
    pub fn parse(name: &str) -> Option<Self> {
        let fixed = [
            Self::ConnectionRefused,
            Self::HostNotFound,
            Self::TimedOut,
            Self::CertificateNotTrusted,
            Self::CertificateNameMismatch,
            Self::NotTls,
            Self::TlsOnly,
        ];
        if let Some(found) = fixed.into_iter().find(|failure| failure.name() == name) {
            return Some(found);
        }
        let alert = name.strip_prefix("TLS alert ")?;
        TLS_ALERTS
            .contains(&alert)
            .then(|| Self::TlsAlert(alert.to_string()))
    }
}

/// The names `rejected:` takes on an `http:` request, for messages.
pub const TRANSPORT_NAMES: &str = "connection refused, host not found, timed out, certificate not \
                                   trusted, certificate name mismatch, TLS alert <name>, not TLS \
                                   and TLS only";

/// Whether a refusal declared on an `http:` request names `failure`. A string has to be the name
/// whole, since a part of one, such as `TLS alert`, would pass every alert.
pub fn refusal_names(refusal: &Refusal, failure: &Transport) -> bool {
    let name = failure.name();
    match refusal {
        Refusal::Text(text) => text.trim() == name,
        Refusal::Line { compiled, .. } => compiled.is_match(&name),
    }
}

/// An `http:` step as written, held unrendered: each string is rendered when the step runs.
#[derive(Debug, Clone)]
pub struct HttpStep {
    pub request: Value,
    /// The request `control:` sends: `request` with the control's keys in its place.
    pub control: Option<Value>,
}

impl HttpStep {
    /// Checks everything a template cannot change, so a mistake fails before the run starts.
    pub fn parse(
        request: Value,
        control: Option<Value>,
        rejected: Option<&Refusal>,
    ) -> Result<Self, String> {
        let parsed = Request::parse(&request, Stage::Written)?;
        match (rejected, &parsed.response) {
            (None, None) => {
                return Err(
                    "an 'http' request needs 'response:', what the answer has to be, or \
                     'rejected:' beside it, naming how it gets no answer"
                        .to_string(),
                );
            }
            (Some(_), Some(_)) => {
                return Err(
                    "'rejected' says the request gets no answer, so it takes no \
                     'response:'. A refusal the server answers, such as a 401, is a 'response:'"
                        .to_string(),
                );
            }
            _ => {}
        }
        if let Some(Refusal::Text(text)) = rejected
            && Transport::parse(text.trim()).is_none()
        {
            return Err(format!(
                "'rejected' on an 'http' request takes how it got no answer, one of \
                 {TRANSPORT_NAMES}, not {text:?}. An answer, such as a 401, is a 'response:'"
            ));
        }
        let control = control
            .map(|control| merge_control(&request, &control))
            .transpose()?;
        if let Some(control) = &control {
            let parsed =
                Request::parse(control, Stage::Written).map_err(|e| format!("'control': {e}"))?;
            if parsed.response.is_none() {
                return Err(
                    "'control' needs a 'response:', the answer the control has to get".to_string(),
                );
            }
        }
        Ok(Self { request, control })
    }

    /// `GET <url>`, unrendered.
    pub fn describe(&self) -> String {
        format!(
            "{} {}",
            method_of(&self.request),
            text_of(&self.request, "http")
        )
    }

    /// The method and the URL's path, for a step's row: the host is usually a template.
    pub fn label(&self) -> String {
        format!(
            "{} {}",
            method_of(&self.request),
            url_tail(&text_of(&self.request, "http"))
        )
    }

    /// Every string the step renders, as written.
    pub fn templates(&self) -> Vec<String> {
        let mut texts = Vec::new();
        for value in std::iter::once(&self.request).chain(&self.control) {
            collect_strings(value, &mut texts);
        }
        texts
    }

    /// The names of the `bind:` values its credentials read, as `{var: <name>}`.
    pub fn bound_reads(&self) -> Vec<String> {
        let mut names = Vec::new();
        for value in std::iter::once(&self.request).chain(&self.control) {
            let password = value.get("basic").and_then(|basic| basic.get("password"));
            for credential in [password, value.get("bearer")].into_iter().flatten() {
                if let Some(name) = credential.get("var").and_then(Value::as_str) {
                    names.push(name.to_string());
                }
            }
        }
        names.sort();
        names.dedup();
        names
    }
}

fn method_of(request: &Value) -> String {
    request
        .get("method")
        .and_then(Value::as_str)
        .map_or_else(|| "GET".to_string(), str::to_ascii_uppercase)
}

fn text_of(request: &Value, key: &str) -> String {
    request
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("?")
        .to_string()
}

/// The URL without its scheme, or from its path on when that is too long or the host is a template,
/// or what follows a template the URL starts with, such as `{{ vars.url }}/x`. Cut to its last 40
/// characters.
fn url_tail(url: &str) -> String {
    const MAX: usize = 40;
    let tail = match url.find("://") {
        Some(at) => {
            let rest = &url[at + 3..];
            let host = rest.split('/').next().unwrap_or_default();
            match rest.find('/') {
                Some(at) if rest.chars().count() > MAX || is_template(host) => &rest[at..],
                _ => rest,
            }
        }
        None => url.rfind("}}").map_or(url, |at| &url[at + 2..]),
    };
    let count = tail.chars().count();
    if count <= MAX {
        return tail.to_string();
    }
    let kept: String = tail.chars().skip(count - MAX).collect();
    format!("…{kept}")
}

/// A key for a message: `'name'`, or as YAML has it when it is not a string.
fn quoted(key: &Value) -> String {
    key.as_str()
        .map_or_else(|| format!("{key:?}"), |key| format!("'{key}'"))
}

fn collect_strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Sequence(items) => items.iter().for_each(|item| collect_strings(item, out)),
        Value::Mapping(map) => {
            for (key, value) in map {
                if let Some(key) = key.as_str() {
                    out.push(key.to_string());
                }
                collect_strings(value, out);
            }
        }
        Value::Tagged(tagged) => collect_strings(&tagged.value, out),
        _ => {}
    }
}

/// `request` with `control`'s keys in place. A `null` removes a key.
fn merge_control(request: &Value, control: &Value) -> Result<Value, String> {
    let Some(control) = control.as_mapping() else {
        return Err(
            "'control' takes a mapping: the keys of the request it changes, and the \
             'response:' the changed request has to get"
                .to_string(),
        );
    };
    let mut merged = request.as_mapping().cloned().unwrap_or_default();
    // Every replaced key goes before any is put in, so a control's `cert:` and `key:` both stay.
    for key in control.keys() {
        let Some(name) = key.as_str().filter(|name| CONTROL_KEYS.contains(name)) else {
            return Err(format!(
                "'control' changes {}, not {}: the URL and the pod stay the request's, so the \
                 control reaches the same server",
                CONTROL_KEYS.join(", "),
                quoted(key)
            ));
        };
        let group = CONTROL_GROUPS
            .iter()
            .find(|group| group.contains(&name))
            .copied()
            .unwrap_or(&[]);
        for other in group {
            merged.remove(*other);
        }
        merged.remove(name);
    }
    for (key, value) in control {
        if !value.is_null() {
            merged.insert(key.clone(), value.clone());
        }
    }
    Ok(Value::Mapping(merged))
}

/// Each string of `value` rendered on its own, so a rendered value never becomes YAML syntax.
pub fn render(
    value: &Value,
    renderer: &crate::template::TemplateRenderer,
) -> anyhow::Result<Value> {
    Ok(match value {
        Value::String(text) => Value::String(renderer.render_string(text)?),
        Value::Sequence(items) => Value::Sequence(
            items
                .iter()
                .map(|item| render(item, renderer))
                .collect::<anyhow::Result<_>>()?,
        ),
        Value::Mapping(map) => {
            let mut out = yaml_serde::Mapping::new();
            for (key, value) in map {
                let key = match key {
                    Value::String(text) => Value::String(renderer.render_string(text)?),
                    other => other.clone(),
                };
                out.insert(key, render(value, renderer)?);
            }
            Value::Mapping(out)
        }
        other => other.clone(),
    })
}

/// A credential: written in the scenario, read from a Secret, or bound by `bind:`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Credential {
    Text(String),
    /// A key of a Secret in the run's namespace.
    Secret {
        name: String,
        key: String,
    },
    /// A value a `bind:` bound, by its name.
    Bound(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Auth {
    Basic { user: String, password: Credential },
    Bearer(Credential),
}

/// A credential's value, read for one request.
#[derive(Debug, Clone)]
pub enum ResolvedAuth {
    Basic { user: String, password: String },
    Bearer(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    Json(String),
    Form(String),
    Text(String),
}

/// One request, parsed.
#[derive(Debug, Clone)]
pub struct Request {
    pub url: String,
    pub pod: String,
    pub container: Option<String>,
    /// Upper case.
    pub method: String,
    /// Names lower case, in the order written.
    pub headers: Vec<(String, String)>,
    pub body: Option<Body>,
    pub auth: Option<Auth>,
    /// `None` for an `http` URL, which sends no certificate and verifies none.
    pub ca: Option<String>,
    pub cert: Option<(String, String)>,
    pub insecure: bool,
    /// `status` an integer where it was written as one or as its digits, header names lower case.
    pub response: Option<Value>,
}

fn is_template(text: &str) -> bool {
    text.contains("{{") || text.contains("{%")
}

fn has_template(value: &Value) -> bool {
    let mut texts = Vec::new();
    collect_strings(value, &mut texts);
    texts.iter().any(|text| is_template(text))
}

/// How far a request has come, which decides what of it can be checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// As written: a string holding a template is checked no further than its type.
    Written,
    /// Rendered by `jig lint`, without a cluster: a URL built from a `vars:` or `bind:` placeholder
    /// is not checked.
    Linted,
    /// Rendered for the request jig sends.
    Sent,
}

impl Request {
    pub fn parse(value: &Value, stage: Stage) -> Result<Self, String> {
        let rendered = stage != Stage::Written;
        let Some(map) = value.as_mapping() else {
            return Err("'http' takes the URL beside the request's other keys".to_string());
        };
        for key in map.keys() {
            if !key.as_str().is_some_and(|key| REQUEST_KEYS.contains(&key)) {
                return Err(format!(
                    "an 'http' request takes {}, not {}",
                    REQUEST_KEYS.join(", "),
                    quoted(key)
                ));
            }
        }
        let text = |key: &str| -> Result<Option<String>, String> {
            match map.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(text)) => Ok(Some(text.clone())),
                Some(other) => Err(format!("'{key}' takes a string, got {other:?}")),
            }
        };

        let url = text("http")?.ok_or("'http' takes the URL to send the request to")?;
        let pod = text("pod")?.ok_or(
            "an 'http' request needs 'pod:', the pod it is sent from, or a workload such as \
             'daemonset/<name>'",
        )?;
        let container = text("container")?;
        let method = match text("method")? {
            Some(method)
                if !method.is_empty() && method.chars().all(|c| c.is_ascii_alphabetic()) =>
            {
                method.to_ascii_uppercase()
            }
            Some(method) if is_template(&method) && !rendered => method,
            Some(method) => {
                return Err(format!(
                    "'method' takes a method such as POST, not {method:?}"
                ));
            }
            None => "GET".to_string(),
        };

        let checked_url = match stage {
            Stage::Written => !is_template(&url),
            Stage::Linted => !url.contains('<'),
            Stage::Sent => true,
        };
        let https = if checked_url {
            Some(check_url(&url)?)
        } else {
            None
        };

        let headers = match map.get("headers") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Mapping(headers)) => {
                let mut parsed = Vec::new();
                for (name, value) in headers {
                    let Some(name) = name.as_str() else {
                        return Err(format!("'headers' takes names as strings, not {name:?}"));
                    };
                    let value = match value {
                        Value::String(text) => text.clone(),
                        Value::Number(number) => number.to_string(),
                        Value::Bool(flag) => flag.to_string(),
                        other => {
                            return Err(format!("header '{name}' takes a string, got {other:?}"));
                        }
                    };
                    if !is_template(name)
                        && (name.is_empty()
                            || !name.chars().all(|c| {
                                c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c)
                            }))
                    {
                        return Err(format!("{name:?} is not a header name"));
                    }
                    if value.contains(['\n', '\r']) {
                        return Err(format!("header '{name}' takes one line"));
                    }
                    parsed.push((name.to_ascii_lowercase(), value));
                }
                parsed
            }
            Some(other) => return Err(format!("'headers' takes a mapping, got {other:?}")),
        };

        let bodies: Vec<&str> = ["json", "form", "body"]
            .into_iter()
            .filter(|key| map.get(*key).is_some_and(|value| !value.is_null()))
            .collect();
        if bodies.len() > 1 {
            return Err(format!(
                "an 'http' request sends one body, so it takes one of 'json', 'form' and 'body', \
                 not {}",
                bodies.join(" and ")
            ));
        }
        let body = match bodies.first().copied() {
            Some("json") => {
                let json = serde_json::to_string(&map["json"])
                    .map_err(|e| format!("'json' cannot be written as JSON: {e}"))?;
                Some(Body::Json(json))
            }
            Some("form") => Some(Body::Form(form_body(&map["form"])?)),
            Some(_) => Some(Body::Text(
                text("body")?.ok_or("'body' takes the body as a string")?,
            )),
            None => None,
        };

        let auth = match (map.get("basic"), map.get("bearer")) {
            (Some(basic), Some(bearer)) if !basic.is_null() && !bearer.is_null() => {
                return Err("an 'http' request takes 'basic' or 'bearer', not both".to_string());
            }
            (Some(basic), _) if !basic.is_null() => {
                let Some(basic) = basic.as_mapping() else {
                    return Err("'basic' takes {user, password}".to_string());
                };
                for key in basic.keys() {
                    if !matches!(key.as_str(), Some("user" | "password")) {
                        return Err(format!("'basic' takes 'user' and 'password', not {key:?}"));
                    }
                }
                let user = match basic.get("user") {
                    Some(Value::String(user)) => user.clone(),
                    _ => return Err("'basic' needs 'user' as a string".to_string()),
                };
                if user.contains(':') {
                    return Err(
                        "'basic' takes a 'user' without ':', which separates it from the password"
                            .to_string(),
                    );
                }
                let password = basic.get("password").ok_or("'basic' needs a 'password'")?;
                Some(Auth::Basic {
                    user,
                    password: parse_credential("password", password)?,
                })
            }
            (_, Some(bearer)) if !bearer.is_null() => {
                Some(Auth::Bearer(parse_credential("bearer", bearer)?))
            }
            _ => None,
        };

        let ca = text("ca")?;
        let cert = text("cert")?;
        let key = text("key")?;
        let insecure = match map.get("insecure") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(insecure)) => *insecure,
            Some(other) => return Err(format!("'insecure' takes true or false, got {other:?}")),
        };
        if ca.is_some() && insecure {
            return Err(
                "'ca' verifies the server and 'insecure: true' does not, so a request takes one"
                    .to_string(),
            );
        }
        let cert = match (cert, key) {
            (Some(cert), Some(key)) => Some((cert, key)),
            (None, None) => None,
            (Some(_), None) => return Err("'cert' needs 'key', the certificate's key".to_string()),
            (None, Some(_)) => {
                return Err("'key' needs 'cert', the certificate it is the key of".to_string());
            }
        };
        if https == Some(true) && ca.is_none() && !insecure {
            return Err(
                "an 'https' request needs 'ca:', a CA file in the pod to verify the server \
                 against, or 'insecure: true'"
                    .to_string(),
            );
        }

        let response = match map.get("response") {
            None | Some(Value::Null) => None,
            Some(response) => Some(parse_response(response, rendered)?),
        };

        // An `http` URL sends no certificate and verifies none, so one step serves a TLS dimension.
        let plain = https == Some(false);
        Ok(Self {
            url,
            pod,
            container,
            method,
            headers,
            body,
            auth,
            ca: if plain { None } else { ca },
            cert: if plain { None } else { cert },
            insecure: insecure && !plain,
            response,
        })
    }

    /// `GET <url> (in <pod>)`.
    pub fn describe(&self) -> String {
        format!("{} {} (in {})", self.method, self.url, self.pod)
    }

    pub fn is_https(&self) -> bool {
        self.url.starts_with("https://")
    }
}

/// The host and port `url` names, the port defaulted by its scheme. Empty and 80 for a URL that
/// does not parse.
pub fn server(url: &str) -> (String, u16) {
    let uri: Option<http::Uri> = url.parse().ok();
    let host = uri
        .as_ref()
        .and_then(http::Uri::host)
        .unwrap_or_default()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let default = if url.starts_with("https://") { 443 } else { 80 };
    let port = uri
        .as_ref()
        .and_then(http::Uri::port_u16)
        .unwrap_or(default);
    (host, port)
}

/// Whether the URL is `https`. Fails on any other scheme, and on credentials in it.
fn check_url(url: &str) -> Result<bool, String> {
    let uri: http::Uri = url
        .parse()
        .map_err(|e| format!("'http' takes a URL, and {url:?} is not one: {e}"))?;
    let https = match uri.scheme_str() {
        Some("https") => true,
        Some("http") => false,
        _ => {
            return Err(format!(
                "'http' takes an http:// or https:// URL, not {url:?}"
            ));
        }
    };
    let Some(authority) = uri.authority() else {
        return Err(format!("{url:?} names no host"));
    };
    if authority.as_str().contains('@') {
        return Err(format!(
            "{url:?} carries credentials, which would be printed with it. Use 'basic:' instead"
        ));
    }
    Ok(https)
}

fn parse_credential(what: &str, value: &Value) -> Result<Credential, String> {
    let shape = || {
        format!(
            "'{what}' takes a string, {{secret: <name>, key: <key>}} for a key of a Secret in the \
             run's namespace, or {{var: <name>}} for a value 'bind:' bound"
        )
    };
    match value {
        Value::String(text) => Ok(Credential::Text(text.clone())),
        Value::Mapping(map) => {
            let field = |key: &str| map.get(key).and_then(Value::as_str).map(str::to_string);
            let keys: Vec<&str> = map.keys().filter_map(Value::as_str).collect();
            match keys.as_slice() {
                ["var"] => Ok(Credential::Bound(field("var").ok_or_else(shape)?)),
                ["secret", "key"] | ["key", "secret"] => Ok(Credential::Secret {
                    name: field("secret").ok_or_else(shape)?,
                    key: field("key").ok_or_else(shape)?,
                }),
                ["secret"] => Err(format!(
                    "'{what}' names a Secret, and needs 'key:' too, the key of it to read"
                )),
                ["key"] => Err(format!(
                    "'{what}' names a key, and needs 'secret:' too, the Secret to read it from"
                )),
                _ => Err(shape()),
            }
        }
        _ => Err(shape()),
    }
}

/// The form body, `name=value&...`, in the order written.
fn form_body(value: &Value) -> Result<String, String> {
    let Some(map) = value.as_mapping() else {
        return Err("'form' takes a mapping of field names to values".to_string());
    };
    let mut fields = Vec::new();
    for (name, value) in map {
        let scalar = |value: &Value| match value {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            Value::Bool(flag) => Some(flag.to_string()),
            _ => None,
        };
        let (Some(name), Some(value)) = (scalar(name), scalar(value)) else {
            return Err(format!(
                "'form' takes fields as name: value, each a string, got {name:?}: {value:?}"
            ));
        };
        fields.push(format!("{}={}", form_encode(&name), form_encode(&value)));
    }
    Ok(fields.join("&"))
}

/// `application/x-www-form-urlencoded`, as the WHATWG URL standard encodes it.
fn form_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(char::from(byte));
            }
            b' ' => out.push('+'),
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

fn parse_response(value: &Value, rendered: bool) -> Result<Value, String> {
    let Some(map) = value.as_mapping() else {
        return Err(
            "'response' takes a mapping of 'status', 'headers' and 'body', each matched as an \
             assertion matches"
                .to_string(),
        );
    };
    let mut parsed = yaml_serde::Mapping::new();
    for (key, value) in map {
        match key.as_str() {
            Some("status") => {
                let status = match value {
                    Value::String(text) if text.parse::<u16>().is_ok() => {
                        Value::Number(text.parse::<u16>().unwrap_or_default().into())
                    }
                    Value::String(text) if is_template(text) && !rendered => value.clone(),
                    Value::Number(number)
                        if number
                            .as_u64()
                            .is_some_and(|code| (100..600).contains(&code)) =>
                    {
                        value.clone()
                    }
                    Value::Mapping(_) if crate::assertion::is_matcher(value) => value.clone(),
                    other => {
                        return Err(format!(
                            "'response.status' takes a status code such as 200, or a matcher, \
                             got {other:?}"
                        ));
                    }
                };
                parsed.insert(key.clone(), status);
            }
            Some("headers") => {
                let Some(headers) = value.as_mapping() else {
                    return Err("'response.headers' takes a mapping of names to values".to_string());
                };
                let mut lower = yaml_serde::Mapping::new();
                for (name, value) in headers {
                    let Some(name) = name.as_str() else {
                        return Err(format!(
                            "'response.headers' takes names as strings, not {name:?}"
                        ));
                    };
                    lower.insert(Value::String(name.to_ascii_lowercase()), value.clone());
                }
                parsed.insert(key.clone(), Value::Mapping(lower));
            }
            Some("body") => {
                parsed.insert(key.clone(), value.clone());
            }
            _ => {
                return Err(format!(
                    "'response' takes 'status', 'headers' and 'body', not {key:?}"
                ));
            }
        }
    }
    if !parsed.contains_key("status") {
        return Err("'response' needs 'status', which every answer has".to_string());
    }
    let parsed = Value::Mapping(parsed);
    if rendered || !has_template(&parsed) {
        crate::manifest::validate_matchers(&parsed).map_err(|e| format!("'response': {e:#}"))?;
    }
    Ok(parsed)
}

/// What came back from a request.
#[derive(Debug, Clone)]
pub enum Exchange {
    Answered(Answer),
    /// No HTTP answer. `failure` is `None` for a failure jig has no name for, which `raw` says.
    NoAnswer {
        failure: Option<Transport>,
        raw: String,
    },
}

#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    /// Names lower case. A header sent more than once is its values joined by `, `.
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

impl Answer {
    /// `{status, headers, body}`, what `response:` is matched against.
    pub fn as_value(&self) -> Value {
        let mut headers = yaml_serde::Mapping::new();
        for (name, value) in &self.headers {
            headers.insert(Value::String(name.clone()), Value::String(value.clone()));
        }
        let mut map = yaml_serde::Mapping::new();
        map.insert("status".into(), Value::Number(self.status.into()));
        map.insert("headers".into(), Value::Mapping(headers));
        map.insert("body".into(), Value::String(self.body.clone()));
        Value::Mapping(map)
    }
}

/// The first [`BODY_PREVIEW_CHARS`] characters of a body, and `…` when there was more.
pub fn body_preview(body: &str) -> String {
    let mut preview: String = body.chars().take(BODY_PREVIEW_CHARS).collect();
    if body.chars().count() > BODY_PREVIEW_CHARS {
        preview.push('…');
    }
    preview
}

/// Sending a request with `curl` in the pod, and reading what it wrote.
///
/// Every curl-specific line is here. The mapping from curl's exit codes and messages to
/// [`Transport`] is pinned by tests against what curl 8.12.1 with OpenSSL 3.5 printed in
/// `oci.stackable.tech/sdp/testing-tools`, which is the client jig was built against.
pub mod curl {
    use super::{
        Answer, Body, Exchange, REQUEST_TIMEOUT_SECS, Request, ResolvedAuth, Transport, shell_quote,
    };
    use crate::reactor::CommandOutput;

    /// Ends the body on stdout, followed by the status and the byte length of the headers curl
    /// dumped ahead of the body.
    ///
    /// The headers come from `--dump-header -`, not `%{header_json}`: that variable is 7.83 and
    /// newer, and an older curl leaves it empty with a warning and exit code 0, which read as an
    /// answer without headers. Product images carry older ones, such as 7.76 in HBase's.
    const MARKER: &str = "\n--jig-http-answer--\n";

    /// The line jig runs, and the config curl reads from its stdin. Everything that can hold a
    /// credential, and the body, goes into the config, so neither the pod's process list nor jig's
    /// output shows it.
    #[derive(Debug, Clone)]
    pub struct Call {
        pub line: String,
        pub config: String,
    }

    fn exec(request: &Request, namespace: &str) -> String {
        let container = match &request.container {
            Some(container) => format!(" --container={}", shell_quote(container)),
            None => String::new(),
        };
        format!(
            "kubectl exec -i -n {} {}{container} --",
            shell_quote(namespace),
            shell_quote(&request.pod)
        )
    }

    pub fn call(request: &Request, auth: Option<&ResolvedAuth>, namespace: &str) -> Call {
        // `-q` has to come first, and keeps the image's `.curlrc` out.
        let mut line = vec![exec(request, namespace), "curl -q --config -".to_string()];
        if request.method == "HEAD" {
            line.push("--head".to_string());
        } else {
            line.push(format!("--request {}", shell_quote(&request.method)));
        }
        if let Some(ca) = &request.ca {
            line.push(format!("--cacert {}", shell_quote(ca)));
        }
        if let Some((cert, key)) = &request.cert {
            line.push(format!(
                "--cert {} --key {}",
                shell_quote(cert),
                shell_quote(key)
            ));
        }
        if request.insecure {
            line.push("--insecure".to_string());
        }
        line.push(shell_quote(&request.url));
        let line = line.join(" ");

        let mut config = vec![
            "silent".to_string(),
            "show-error".to_string(),
            "globoff".to_string(),
            format!("max-time = {REQUEST_TIMEOUT_SECS}"),
            "dump-header = \"-\"".to_string(),
            format!(
                "write-out = {}",
                quote(&format!("{MARKER}%{{http_code}}\n%{{size_header}}"))
            ),
        ];
        if request.method == "HEAD" {
            config.push("output = \"/dev/null\"".to_string());
        }
        for (name, value) in &request.headers {
            // `name:` with nothing after it removes the header, and `name;` sends it empty.
            let header = if value.is_empty() {
                format!("{name};")
            } else {
                format!("{name}: {value}")
            };
            config.push(format!("header = {}", quote(&header)));
        }
        let has_content_type = request
            .headers
            .iter()
            .any(|(name, _)| name == "content-type");
        match &request.body {
            Some(Body::Json(json)) => {
                if !has_content_type {
                    config.push(format!(
                        "header = {}",
                        quote("content-type: application/json")
                    ));
                }
                config.push(format!("data-raw = {}", quote(json)));
            }
            // curl sends `application/x-www-form-urlencoded` for data on its own.
            Some(Body::Form(form)) => config.push(format!("data-raw = {}", quote(form))),
            Some(Body::Text(text)) => config.push(format!("data-raw = {}", quote(text))),
            None => {}
        }
        match auth {
            Some(ResolvedAuth::Basic { user, password }) => {
                config.push("basic".to_string());
                config.push(format!("user = {}", quote(&format!("{user}:{password}"))));
            }
            Some(ResolvedAuth::Bearer(token)) => {
                config.push(format!(
                    "header = {}",
                    quote(&format!("authorization: Bearer {token}"))
                ));
            }
            None => {}
        }
        let mut config = config.join("\n");
        config.push('\n');
        Call { line, config }
    }

    /// A value in curl's config syntax: in double quotes, with `\\`, `\"` and the control
    /// characters it knows escaped.
    fn quote(text: &str) -> String {
        let mut out = String::from("\"");
        for c in text.chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\u{b}' => out.push_str("\\v"),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }

    /// What curl's run says came back. `Err` when curl did not run, such as for a pod that does
    /// not exist or an image without curl, with what `kubectl exec` said.
    pub fn read(output: &CommandOutput, https: bool) -> Result<Exchange, String> {
        if output.exit_code == 0 {
            return answer(&output.stdout).map(Exchange::Answered);
        }
        let Some(raw) = output
            .stderr
            .lines()
            .map(str::trim)
            .find(|line| line.starts_with("curl: ("))
        else {
            let said = crate::output::sanitize(output.stderr.trim());
            return Err(if said.is_empty() {
                format!("curl did not run: exited with code {}", output.exit_code)
            } else {
                format!("curl did not run: {said}")
            });
        };
        // curl writes the status it read before it failed, so a server that answered and then
        // stalled or broke off is told from one that never answered.
        if let Some(status) = started_answer(&output.stdout) {
            return Ok(Exchange::NoAnswer {
                failure: None,
                raw: format!(
                    "{}, after the server had started answering with HTTP {status}",
                    crate::output::sanitize(raw)
                ),
            });
        }
        Ok(Exchange::NoAnswer {
            failure: failure(https, output.exit_code, raw),
            raw: crate::output::sanitize(raw),
        })
    }

    /// The status of an answer curl read part of, from what it wrote after [`MARKER`].
    fn started_answer(stdout: &str) -> Option<u16> {
        let at = stdout.rfind(MARKER)?;
        let rest = &stdout[at + MARKER.len()..];
        let status: u16 = rest.lines().next()?.trim().parse().ok()?;
        (status != 0).then_some(status)
    }

    fn answer(stdout: &str) -> Result<Answer, String> {
        let Some(at) = stdout.rfind(MARKER) else {
            return Err("curl exited 0 without saying what came back".to_string());
        };
        let rest = &stdout[at + MARKER.len()..];
        let (status, size) = rest.split_once('\n').unwrap_or((rest, ""));
        let status: u16 = status
            .trim()
            .parse()
            .map_err(|_| format!("curl gave no status code, but {status:?}"))?;
        if status == 0 {
            return Err("curl exited 0 and got no answer".to_string());
        }
        let size: usize = size
            .trim()
            .parse()
            .map_err(|_| format!("curl gave no header size, but {size:?}"))?;
        let Some(dumped) = stdout[..at].get(..size) else {
            return Err(format!(
                "curl said its headers were {size} bytes, which does not split what it printed"
            ));
        };
        Ok(Answer {
            status,
            headers: headers(dumped),
            body: stdout[size..at].to_string(),
        })
    }

    /// The final response's headers from what `--dump-header` wrote, with the names in lower case
    /// and a repeated header's values joined with `, `. The dump holds one block per response, so
    /// a `100 Continue` comes ahead of the final one.
    fn headers(dumped: &str) -> std::collections::BTreeMap<String, String> {
        let last = dumped
            .split("\r\n\r\n")
            .filter(|block| !block.trim().is_empty())
            .last()
            .unwrap_or_default();
        let mut headers = std::collections::BTreeMap::<String, String>::new();
        // The first line is the status line.
        for line in last.lines().skip(1) {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim();
            headers
                .entry(name.trim().to_ascii_lowercase())
                .and_modify(|joined| {
                    joined.push_str(", ");
                    joined.push_str(value);
                })
                .or_insert_with(|| value.to_string());
        }
        headers
    }

    /// jig's name for curl's error, from its exit code and its `curl: (N) ...` line.
    pub fn failure(https: bool, exit_code: i32, raw: &str) -> Option<Transport> {
        match exit_code {
            6 => Some(Transport::HostNotFound),
            // curl 7 says why it could not connect, and curl 8 only with `--verbose`, which
            // [`connect_probe`] asks for.
            7 if raw.contains("Connection refused") => Some(Transport::ConnectionRefused),
            28 => Some(Transport::TimedOut),
            60 if raw.contains("subject name") => Some(Transport::CertificateNameMismatch),
            60 => Some(Transport::CertificateNotTrusted),
            35 | 56 if alert(raw).is_some() => alert(raw).map(Transport::TlsAlert),
            35 if https
                && (raw.contains("wrong version number")
                    || raw.contains("packet length too long")) =>
            {
                Some(Transport::NotTls)
            }
            _ => None,
        }
    }

    /// The RFC name of the alert in an OpenSSL error, such as `certificate_required` for
    /// `tlsv13 alert certificate required`.
    fn alert(raw: &str) -> Option<String> {
        let (_, after) = raw.split_once(" alert ")?;
        let words: Vec<&str> = after
            .split(|c: char| !c.is_ascii_lowercase() && c != ' ')
            .next()?
            .split_whitespace()
            .collect();
        let name = words.join("_").replace("user_cancelled", "user_canceled");
        super::TLS_ALERTS.contains(&name.as_str()).then_some(name)
    }

    /// For an `http` request that got something other than HTTP back, the line that offers the
    /// same port TLS: a TLS-only port closes on plain HTTP or answers it with a TLS record.
    pub fn tls_probe(request: &Request, exchange: &Exchange, namespace: &str) -> Option<String> {
        let Exchange::NoAnswer { failure: None, raw } = exchange else {
            return None;
        };
        let suspicious = ["(52)", "(56)", "(1)", "(8)"]
            .iter()
            .any(|code| raw.starts_with(&format!("curl: {code}")));
        if request.is_https() || !suspicious {
            return None;
        }
        let uri: http::Uri = request.url.parse().ok()?;
        let authority = uri.authority()?;
        Some(format!(
            "{} curl -q --silent --show-error --insecure --max-time {REQUEST_TIMEOUT_SECS} \
             --output /dev/null {}",
            exec(request, namespace),
            shell_quote(&format!("https://{authority}/"))
        ))
    }

    /// For a request curl could not connect for without saying why, as curl 8 does not without
    /// `--verbose`: the line that connects again with it, sending no credentials and no body.
    pub fn connect_probe(
        request: &Request,
        exchange: &Exchange,
        namespace: &str,
    ) -> Option<String> {
        let Exchange::NoAnswer { failure: None, raw } = exchange else {
            return None;
        };
        if !raw.starts_with("curl: (7)") {
            return None;
        }
        Some(format!(
            "{} curl -q --silent --globoff --verbose --max-time {REQUEST_TIMEOUT_SECS} --output /dev/null {}",
            exec(request, namespace),
            shell_quote(&request.url)
        ))
    }

    /// Why each connection a [`connect_probe`] tried failed, from curl's verbose
    /// `* connect to 10.42.0.250 port 80 from 10.42.0.9 port 41234 failed: No route to host`.
    /// Empty when it connected after all.
    pub fn connect_errors(output: &CommandOutput) -> Vec<String> {
        output
            .stderr
            .lines()
            .filter_map(|line| {
                let (attempt, why) = line.split_once(" failed: ")?;
                attempt
                    .contains("connect to ")
                    .then(|| why.trim().to_string())
            })
            .collect()
    }

    /// The failure a request curl could not connect for gets from its [`connect_probe`]: connection
    /// refused when an address refused and no other was reached, and no name otherwise, with the
    /// reasons added to curl's line.
    pub fn after_connect_probe(raw: String, probed: &CommandOutput) -> Exchange {
        const REFUSED: &str = "Connection refused";
        // An address of a family the pod has no route for, such as `::1` for `localhost` without
        // IPv6, was never tried.
        const NOT_TRIED: [&str; 2] = [
            "Cannot assign requested address",
            "Address family not supported by protocol",
        ];
        let errors = connect_errors(probed);
        let refused = errors.iter().any(|error| error == REFUSED)
            && errors
                .iter()
                .all(|error| error == REFUSED || NOT_TRIED.contains(&error.as_str()));
        let raw = if errors.is_empty() {
            raw
        } else {
            format!("{raw} ({})", crate::output::sanitize(&errors.join(", ")))
        };
        Exchange::NoAnswer {
            failure: refused.then_some(Transport::ConnectionRefused),
            raw,
        }
    }

    /// Whether the port a [`tls_probe`] was sent to completed a TLS handshake, or got far enough
    /// into one for the server to send an alert.
    pub fn speaks_tls(output: &CommandOutput) -> bool {
        output.exit_code == 0
            || (matches!(output.exit_code, 35 | 56) && alert(&output.stderr).is_some())
    }
}

/// The step's answer as a one-line verdict for `not yet:` and the live view.
pub fn summary(exchange: &Exchange) -> String {
    match exchange {
        Exchange::Answered(answer) => format!("HTTP {}", answer.status),
        Exchange::NoAnswer {
            failure: Some(failure),
            ..
        } => failure.name(),
        Exchange::NoAnswer { failure: None, raw } => format!("no answer: {raw}"),
    }
}

/// `connection refused (curl: (7) ...)`, for a failure message.
pub fn no_answer(failure: Option<&Transport>, raw: &str) -> String {
    match failure {
        Some(failure) => format!("{} ({raw})", failure.name()),
        None => format!("a failure jig has no name for ({raw})"),
    }
}
