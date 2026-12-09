//! Strict JSON schema for chain decisions.
use serde_json::{Value, json};

pub const CHAIN: &str = "chain_decision";

pub fn chain() -> Value {
    json!({"type":"object","additionalProperties":false,
        "required":["continuation","reason"],
        "properties":{"continuation":{"type":"boolean"},"reason":{"type":"string"}}})
}
