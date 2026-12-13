use super::*;

pub(super) fn ensure_history(text: &str) -> Result<Vec<Value>> {
    ensure!(text.len() <= 48 * 1024 * 1024, "history exceeds 48 MiB");
    agent::history::checked_history(serde_json::from_str(text)?)
}
pub(super) fn ensure_fold_size(text: &str) -> Result<()> {
    ensure!(text.len() <= 512 * 1024, "fold metadata exceeds 512 KiB");
    Ok(())
}
pub(super) fn request_weight(value: &Value, image_tokens: Option<u64>) -> Result<u64> {
    i_context_budget::weight::Source::Wire.measure(value,&|_| image_tokens)
        .map(|w| w.tokens)
        .context("image_tokens is required for images with a configured browser context budget or estimate overflowed")
}
pub(super) fn wire_images(value: &Value) -> impl Iterator<Item = &Value> {
    fn walk<'a>(value: &'a Value, images: &mut Vec<&'a Value>) {
        if i_context_budget::weight::is_image(value) {
            images.push(value);
        } else if let Some(items) = value.as_array() {
            for item in items {
                walk(item, images);
            }
        } else if let Some(map) = value.as_object() {
            for item in map.values() {
                walk(item, images);
            }
        }
    }
    let mut images = Vec::new();
    walk(value, &mut images);
    images.into_iter()
}
pub(super) fn image_key(value: &Value) -> String {
    use sha2::{Digest, Sha256};
    struct Writer(Sha256);
    impl std::io::Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = Writer(Sha256::new());
    serde_json::to_writer(&mut writer, value).expect("JSON value serializes");
    format!("{:x}", writer.0.finalize())
}
pub(super) fn ensure_prompt(text: &str) -> Result<()> {
    ensure!(
        text.is_empty() || (!text.trim().is_empty() && text.len() <= 131_072),
        "invalid workspace system prompt"
    );
    Ok(())
}
