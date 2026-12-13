//! One conservative UTF-8 estimator for the browser wire format and native journal.
use serde_json::Value;

#[derive(Clone, Copy)]
pub enum Source {
    Journal,
    Wire,
}

#[derive(Default, Debug, PartialEq, Eq, Clone, Copy)]
pub struct Weight {
    pub tokens: u64,
    pub images: u64,
}

pub fn is_image(value: &Value) -> bool {
    matches!(
        value["type"].as_str(),
        Some("image" | "image_url" | "input_image")
    )
}

impl Source {
    pub fn measure(
        self,
        value: &Value,
        image_cost: &impl Fn(&Value) -> Option<u64>,
    ) -> Option<Weight> {
        let mut result = Weight::default();
        let mut add = |item: &Value, key_bytes: u64| {
            let child = self.measure(item, image_cost)?;
            result.tokens = result
                .tokens
                .checked_add(child.tokens)?
                .checked_add(key_bytes)?
                .checked_add(4)?;
            result.images += child.images;
            Some(())
        };
        match value {
            Value::String(s) => result.tokens = s.len() as u64,
            Value::Array(values) => {
                for item in values {
                    add(item, 0)?;
                }
            }
            Value::Object(_) if is_image(value) => {
                result.tokens = image_cost(value)?;
                result.images = 1;
            }
            Value::Object(map) => {
                for (key, item) in map {
                    if matches!(self, Self::Journal) && key.starts_with('_') {
                        continue;
                    }
                    add(item, key.len() as u64)?;
                }
            }
            _ => result.tokens = value.to_string().len() as u64,
        }
        Some(result)
    }
}

#[test]
fn journal_and_wire_agree_after_projection() {
    use serde_json::json;
    let mut row =
        json!({"role":"user","content":["中文",{"type":"input_image","image_url":"data:..."}]});
    let wire = Source::Wire.measure(&row, &|_| Some(512)).unwrap();
    assert_eq!(
        wire,
        Weight {
            tokens: 549,
            images: 1
        }
    );
    row["_debug"] = json!({"type":"image"});
    assert_eq!(Some(wire), Source::Journal.measure(&row, &|_| Some(512)));
    assert!(Source::Wire.measure(&row, &|_| None).is_none());
    assert!(Source::Wire.measure(&row, &|_| Some(u64::MAX)).is_none());
}
