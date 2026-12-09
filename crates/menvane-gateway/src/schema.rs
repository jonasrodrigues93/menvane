//! Minimal JSON Schema validation for the llama.cpp grammar subset.
use serde_json::Value;

pub fn validate(schema: &Value, value: &Value) -> Result<(), String> {
    check(schema, value, "$")
}

fn type_matches(name: &str, value: &Value) -> bool {
    match name {
        "string" => value.is_string(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => false,
    }
}

fn check(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    let Some(schema) = schema.as_object() else {
        return Err(format!("{path}: schema não é objeto"));
    };
    if let Some(options) = schema.get("anyOf").and_then(Value::as_array) {
        if options.iter().any(|option| check(option, value, path).is_ok()) {
            return Ok(());
        }
        return Err(format!("{path}: nenhuma alternativa de anyOf aceita o valor"));
    }
    if let Some(kind) = schema.get("type") {
        let ok = match kind {
            Value::String(name) => type_matches(name, value),
            Value::Array(names) => names.iter().filter_map(Value::as_str).any(|name| type_matches(name, value)),
            _ => false,
        };
        if !ok {
            return Err(format!("{path}: tipo esperado {kind}"));
        }
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.contains(value)
    {
        return Err(format!("{path}: valor fora de enum"));
    }
    if let (Some(map), Some(properties)) = (value.as_object(), schema.get("properties").and_then(Value::as_object)) {
        for name in schema.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
            if !map.contains_key(name) {
                return Err(format!("{path}: campo obrigatório ausente: {name}"));
            }
        }
        for (name, sub) in map {
            match properties.get(name) {
                Some(property) => check(property, sub, &format!("{path}.{name}"))?,
                None if schema.get("additionalProperties") == Some(&Value::Bool(false)) => {
                    return Err(format!("{path}: campo não permitido: {name}"));
                }
                None => {}
            }
        }
    }
    if let (Some(items), Some(list)) = (value.as_array(), schema.get("items")) {
        if let Some(min) = schema.get("minItems").and_then(Value::as_u64)
            && (items.len() as u64) < min
        {
            return Err(format!("{path}: menos de {min} itens"));
        }
        if let Some(max) = schema.get("maxItems").and_then(Value::as_u64)
            && items.len() as u64 > max
        {
            return Err(format!("{path}: mais de {max} itens"));
        }
        for (index, item) in items.iter().enumerate() {
            check(list, item, &format!("{path}[{index}]"))?;
        }
    }
    Ok(())
}

/// Checks the Menvane schema form: every object declares `additionalProperties: false`
pub fn check_strict_form(schema: &Value) -> Result<(), String> {
    fn walk(schema: &Value, path: &str) -> Result<(), String> {
        let Some(map) = schema.as_object() else { return Ok(()) };
        for banned in ["$ref", "$defs", "definitions", "oneOf", "allOf", "not", "patternProperties"] {
            if map.contains_key(banned) {
                return Err(format!("{path}: {banned} não é suportado"));
            }
        }
        if let Some(properties) = map.get("properties").and_then(Value::as_object) {
            if map.get("additionalProperties") != Some(&Value::Bool(false)) {
                return Err(format!("{path}: additionalProperties deve ser false"));
            }
            let required: Vec<&str> =
                map.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
            for name in properties.keys() {
                if !required.contains(&name.as_str()) {
                    return Err(format!("{path}: {name} não está em required"));
                }
            }
            for (name, sub) in properties {
                walk(sub, &format!("{path}.{name}"))?;
            }
        }
        if let Some(items) = map.get("items") {
            walk(items, &format!("{path}[]"))?;
        }
        for option in map.get("anyOf").and_then(Value::as_array).into_iter().flatten() {
            walk(option, path)?;
        }
        Ok(())
    }
    walk(schema, "$")
}
