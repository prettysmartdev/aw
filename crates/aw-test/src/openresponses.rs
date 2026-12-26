//! The Open Responses schema (`fixtures/openresponses/openapi.json`), to
//! check the lines `aw-openresponses` writes.
//!
//! A line is checked against the schema whose `type` is the line's: the
//! streaming events and, for `error`, the WebSocket transport's envelope.
//! aw's extensions, `aw:` events and items, are not in the schema: events
//! are skipped and items are taken out of `output` before checking.

// Test support: a schema that cannot be read is a broken checkout.
#![allow(clippy::panic)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use jsonschema::Validator;
use serde_json::{Value, json};

/// The schema of each event type.
struct Schemas(BTreeMap<String, Validator>);

fn schemas() -> &'static Schemas {
    static SCHEMAS: OnceLock<Schemas> = OnceLock::new();
    SCHEMAS.get_or_init(|| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/openresponses/openapi.json");
        let text = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let spec: Value = serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let components = spec["components"]["schemas"].clone();
        let mut validators = BTreeMap::new();
        let Value::Object(all) = &components else {
            panic!("{}: no components.schemas", path.display());
        };
        for (name, schema) in all {
            let Some(kind) = schema["properties"]["type"]["enum"][0].as_str() else {
                continue;
            };
            let streaming = name.ends_with("StreamingEvent") && name != "ErrorStreamingEvent";
            if !(streaming || name == "WebSocketErrorEvent") {
                continue;
            }
            let root = json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "components": {"schemas": components},
                "$ref": format!("#/components/schemas/{name}"),
            });
            let validator =
                jsonschema::validator_for(&root).unwrap_or_else(|error| panic!("the schema of {name}: {error}"));
            validators.insert(kind.to_string(), validator);
        }
        Schemas(validators)
    })
}

/// Checks one line aw wrote: JSON, with a `type` the schema has, valid
/// against it. `aw:` events pass unchecked.
pub fn check_line(line: &str) -> Result<Value, String> {
    let value: Value = serde_json::from_str(line).map_err(|error| format!("not JSON ({error}): {line}"))?;
    let kind = value["type"]
        .as_str()
        .ok_or_else(|| format!("no type: {line}"))?
        .to_string();
    if kind.starts_with("aw:") {
        return Ok(value);
    }
    let validator = schemas()
        .0
        .get(&kind)
        .ok_or_else(|| format!("no event type `{kind}` in the schema: {line}"))?;
    let checked = without_extensions(value.clone());
    if checked["item"]["type"]
        .as_str()
        .is_some_and(|item| item.starts_with("aw:"))
    {
        return Ok(value);
    }
    let errors: Vec<String> = validator
        .iter_errors(&checked)
        .map(|error| format!("{} at {}", error, error.instance_path()))
        .collect();
    if errors.is_empty() {
        Ok(value)
    } else {
        Err(format!(
            "`{kind}` does not match the schema:\n  {}\n{line}",
            errors.join("\n  ")
        ))
    }
}

/// `value` with `aw:` items taken out of its response's `output`.
fn without_extensions(mut value: Value) -> Value {
    if let Some(Value::Array(output)) = value
        .get_mut("response")
        .and_then(|response| response.get_mut("output"))
    {
        output.retain(|item| !item["type"].as_str().is_some_and(|kind| kind.starts_with("aw:")));
    }
    value
}

/// Checks every line of `stdout`, and returns them parsed.
pub fn check_lines(stdout: &str) -> Result<Vec<Value>, String> {
    stdout.lines().map(check_line).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_that_breaks_the_schema_is_refused() {
        let delta = json!({
            "type": "response.output_text.delta",
            "sequence_number": 1,
            "item_id": "msg_1",
            "output_index": 0,
            "content_index": 0,
            "delta": "hi",
        });
        assert_eq!(check_line(&delta.to_string()), Ok(delta.clone()));

        let mut missing = delta.clone();
        missing.as_object_mut().map(|fields| fields.remove("delta"));
        let error = check_line(&missing.to_string()).unwrap_err();
        assert!(error.contains("\"delta\" is a required property"), "{error}");

        // Behind a `$ref`, and named by its place in the line.
        let mut nested = delta;
        nested["logprobs"] = json!(["not an object"]);
        let error = check_line(&nested.to_string()).unwrap_err();
        assert!(error.contains(" at /logprobs/0"), "{error}");
    }
}
