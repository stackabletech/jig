//! Which lists in a kind's OpenAPI schema are list-maps, and the fields that key them, read from
//! the document the API server publishes.
use crate::assertion::ListKeys;

/// Every keyed list under `kind`, as document paths with array indices removed.
///
/// Kubernetes wraps object properties as `{"description": ..., "allOf": [{"$ref": ...}]}` and not a
/// bare `$ref`, so a resolver following only `$ref` silently finds nothing.
///
/// Public so the walk can be tested against a real schema document.
pub fn keys_for_kind(document: &serde_json::Value, api_version: &str, kind: &str) -> ListKeys {
    let Some(schemas) = document.get("components").and_then(|c| c.get("schemas")) else {
        return ListKeys::new();
    };

    // Matched on the group-version-kind marker rather than by guessing at the schema's dotted name,
    // which differs between core, named groups and CRDs.
    let (group, version) = match api_version.split_once('/') {
        Some((group, version)) => (group, version),
        None => ("", api_version),
    };
    let Some(root) = schemas.as_object().and_then(|all| {
        all.values().find(|schema| {
            schema
                .get("x-kubernetes-group-version-kind")
                .and_then(|gvks| gvks.as_array())
                .is_some_and(|gvks| {
                    gvks.iter().any(|gvk| {
                        gvk.get("kind").and_then(|k| k.as_str()) == Some(kind)
                            && gvk.get("group").and_then(|g| g.as_str()) == Some(group)
                            && gvk.get("version").and_then(|v| v.as_str()) == Some(version)
                    })
                })
        })
    }) else {
        return ListKeys::new();
    };

    let mut keys = ListKeys::new();
    collect_keys(root, schemas, "", &mut keys, 0, &mut Vec::new());
    keys
}

/// Follow `$ref`, including the `allOf`-wrapped form Kubernetes emits.
fn resolve<'a>(
    node: &'a serde_json::Value,
    schemas: &'a serde_json::Value,
) -> (&'a serde_json::Value, Option<String>) {
    let reference = node
        .get("$ref")
        .or_else(|| {
            node.get("allOf")
                .and_then(|all| all.as_array())
                .filter(|all| all.len() == 1)
                .and_then(|all| all[0].get("$ref"))
        })
        .and_then(|r| r.as_str());

    match reference {
        Some(reference) => {
            let name = reference.rsplit('/').next().unwrap_or_default().to_string();
            match schemas.get(&name) {
                Some(target) => (target, Some(name)),
                None => (node, None),
            }
        }
        None => (node, None),
    }
}

/// Depth and a seen-set on the schema name, because `$ref` cycles exist — JSONSchemaProps refers to
/// itself — and would otherwise recurse forever.
fn collect_keys(
    node: &serde_json::Value,
    schemas: &serde_json::Value,
    path: &str,
    keys: &mut ListKeys,
    depth: usize,
    seen: &mut Vec<String>,
) {
    const MAX_DEPTH: usize = 12;
    if depth > MAX_DEPTH {
        return;
    }

    let (node, _) = resolve(node, schemas);
    let Some(properties) = node.get("properties").and_then(|p| p.as_object()) else {
        return;
    };

    for (name, property) in properties {
        let child_path = if path.is_empty() {
            name.clone()
        } else {
            format!("{path}.{name}")
        };
        // The resolved node has no `$ref` left, so this is the only chance to keep the name.
        let (property, property_ref) = resolve(property, schemas);

        let (next, reference) = if property.get("type").and_then(|t| t.as_str()) == Some("array") {
            if let Some(map_keys) = property
                .get("x-kubernetes-list-map-keys")
                .and_then(|k| k.as_array())
            {
                let fields: Vec<String> = map_keys
                    .iter()
                    .filter_map(|k| k.as_str().map(str::to_string))
                    .collect();
                if !fields.is_empty() {
                    keys.insert(child_path.clone(), fields);
                }
            }
            match property.get("items") {
                Some(items) => {
                    let (_, reference) = resolve(items, schemas);
                    (items, reference)
                }
                None => continue,
            }
        } else {
            (property, property_ref)
        };

        if let Some(reference) = &reference {
            if seen.contains(reference) {
                continue;
            }
            seen.push(reference.clone());
        }
        collect_keys(next, schemas, &child_path, keys, depth + 1, seen);
        if reference.is_some() {
            seen.pop();
        }
    }
}
