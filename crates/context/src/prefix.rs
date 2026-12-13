use serde_json::Value;
pub fn same_json(a: &Value, b: &Value) -> bool {
    // Object equality can ignore key order; floats can distinguish -0 in JSON.
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|((k, v), (key, value))| k == key && same_json(v, value))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_json(x, y))
        }
        (Value::Number(a), Value::Number(b)) if a.is_f64() || b.is_f64() => {
            a.to_string() == b.to_string()
        }
        _ => a == b,
    }
}

pub fn cache_weight(value: &Value) -> usize {
    128 + match value {
        Value::String(s) => s.len(),
        Value::Object(map) => map.iter().map(|(key, v)| key.len() + cache_weight(v)).sum(),
        Value::Array(rows) => rows.iter().map(cache_weight).sum(),
        _ => 0,
    }
}
