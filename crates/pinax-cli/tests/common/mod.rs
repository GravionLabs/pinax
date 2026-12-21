//! A check of JSON against the schemas of `schema/`.

use serde_json::Value;

/// The keywords of JSON Schema the schemas use; any other one fails, so that no
/// part of a schema goes unchecked.
pub fn validate(value: &Value, schema: &Value, root: &Value, at: &str) -> Result<(), String> {
    let keywords = schema
        .as_object()
        .ok_or_else(|| format!("{at}: no schema"))?;
    for (keyword, rule) in keywords {
        let holds = match keyword.as_str() {
            "$schema" | "$id" | "$defs" | "title" | "description" => true,
            "$ref" => {
                let pointer = rule.as_str().and_then(|name| name.strip_prefix('#'));
                let target = pointer
                    .and_then(|pointer| root.pointer(pointer))
                    .ok_or_else(|| format!("{at}: unknown reference {rule}"))?;
                validate(value, target, root, at)?;
                true
            }
            "anyOf" => rule
                .as_array()
                .is_some_and(|all| all.iter().any(|one| validate(value, one, root, at).is_ok())),
            "type" => {
                let mut any = false;
                for name in rule
                    .as_array()
                    .map_or(std::slice::from_ref(rule), Vec::as_slice)
                {
                    any |= match name.as_str() {
                        Some("object") => value.is_object(),
                        Some("array") => value.is_array(),
                        Some("string") => value.is_string(),
                        Some("integer") => value.is_u64() || value.is_i64(),
                        Some("boolean") => value.is_boolean(),
                        Some("null") => value.is_null(),
                        _ => return Err(format!("{at}: unknown type {name}")),
                    };
                }
                any
            }
            // The keywords below say nothing about a value of another type.
            "minimum" => value
                .as_i64()
                .is_none_or(|number| Some(number) >= rule.as_i64()),
            "enum" => rule.as_array().is_some_and(|all| all.contains(value)),
            "required" => rule.as_array().is_some_and(|names| {
                !value.is_object()
                    || names
                        .iter()
                        .all(|name| name.as_str().is_some_and(|name| value.get(name).is_some()))
            }),
            "additionalProperties" => {
                rule == &Value::Bool(false)
                    && value.as_object().is_none_or(|object| {
                        object
                            .keys()
                            .all(|name| schema["properties"].get(name).is_some())
                    })
            }
            "properties" => {
                for (name, property) in rule.as_object().into_iter().flatten() {
                    if let Some(value) = value.get(name) {
                        validate(value, property, root, &format!("{at}.{name}"))?;
                    }
                }
                true
            }
            "items" => {
                for (index, item) in value.as_array().into_iter().flatten().enumerate() {
                    validate(item, rule, root, &format!("{at}[{index}]"))?;
                }
                true
            }
            _ => return Err(format!("{at}: unknown keyword {keyword}")),
        };
        if !holds {
            return Err(format!("{at}: {value} breaks {keyword} {rule}"));
        }
    }
    Ok(())
}
