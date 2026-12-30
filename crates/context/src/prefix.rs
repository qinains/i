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

#[test]
fn cache_identity_preserves_nested_order_and_number_representation() {
    use serde_json::json;
    let saved = json!({"values":["界",-0.0]});
    let roundtrip = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
    assert!(same_json(&saved, &roundtrip));
    assert!(!same_json(&saved, &json!({"values":["界",0.0]})));
    assert!(!same_json(&saved, &json!({"values":[-0.0,"界"]})));
    assert!(!same_json(&saved, &json!({"values":["界"]})));
    assert_eq!(cache_weight(&saved), 4 * 128 + "values".len() + "界".len());
}
