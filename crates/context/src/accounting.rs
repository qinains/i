//! One validated token basis for the CLI, browser and cache observer.
//! Missing or contradictory counters must not be billed as cache misses.
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CacheUsage {
    pub input: u64,
    pub read: u64,
    pub write: u64,
}
pub fn cache_usage(value: &Value) -> Option<CacheUsage> {
    let zero = json!(0);
    let result = if value.get("prompt_tokens").is_some() {
        let input = value["prompt_tokens"].as_u64()?;
        let read = value
            .get("prompt_cache_hit_tokens")
            .unwrap_or(&value["prompt_tokens_details"]["cached_tokens"])
            .as_u64()?;
        if let Some(miss) = value.get("prompt_cache_miss_tokens")
            && read.checked_add(miss.as_u64()?)? != input
        {
            return None;
        }
        if value.get("prompt_cache_hit_tokens").is_some()
            && let Some(cached) = value["prompt_tokens_details"].get("cached_tokens")
            && cached.as_u64()? != read
        {
            return None;
        }
        CacheUsage {
            input,
            read,
            write: value["prompt_tokens_details"]
                .get("cache_write_tokens")
                .unwrap_or(&zero)
                .as_u64()?,
        }
    } else if value.get("cache_read_input_tokens").is_some() {
        let read = value["cache_read_input_tokens"].as_u64()?;
        let write = value
            .get("cache_creation_input_tokens")
            .unwrap_or(&zero)
            .as_u64()?;
        CacheUsage {
            input: value["input_tokens"]
                .as_u64()?
                .checked_add(read)?
                .checked_add(write)?,
            read,
            write,
        }
    } else {
        CacheUsage {
            input: value["input_tokens"].as_u64()?,
            read: value["input_tokens_details"]["cached_tokens"].as_u64()?,
            write: value["input_tokens_details"]
                .get("cache_write_tokens")
                .unwrap_or(&zero)
                .as_u64()?,
        }
    };
    (result.read.checked_add(result.write)? <= result.input).then_some(result)
}
