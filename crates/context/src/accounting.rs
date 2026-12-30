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
        // Some chat gateways (including Kimi) use top-level cached_tokens.
        // Aliases describe the same reads; contradictory reports are unknown.
        let mut counters = [
            value.get("prompt_cache_hit_tokens"),
            value["prompt_tokens_details"].get("cached_tokens"),
            value.get("cached_tokens"),
        ]
        .into_iter()
        .flatten();
        let read = counters.next()?.as_u64()?;
        if counters.any(|n| n.as_u64() != Some(read)) {
            return None;
        }
        if let Some(miss) = value.get("prompt_cache_miss_tokens")
            && read.checked_add(miss.as_u64()?)? != input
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

#[test]
fn top_level_cache_is_an_alias_not_an_extra_charge() {
    let mut usage = json!({"prompt_tokens":12,"cached_tokens":7});
    assert_eq!(cache_usage(&usage).unwrap().read, 7);
    usage["prompt_tokens_details"] = json!({"cached_tokens":7});
    assert_eq!(cache_usage(&usage).unwrap().read, 7);
    usage["cached_tokens"] = json!(8);
    assert!(cache_usage(&usage).is_none());
}

#[test]
fn cache_counters_normalize_input_without_double_counting_writes() {
    let expected = CacheUsage {
        input: 12,
        read: 7,
        write: 2,
    };
    for report in [
        json!({"prompt_tokens":12,"prompt_cache_hit_tokens":7,"prompt_cache_miss_tokens":5,
            "prompt_tokens_details":{"cached_tokens":7,"cache_write_tokens":2}}),
        json!({"input_tokens":3,"cache_read_input_tokens":7,"cache_creation_input_tokens":2}),
        json!({"input_tokens":12,"input_tokens_details":{"cached_tokens":7,"cache_write_tokens":2}}),
    ] {
        assert_eq!(cache_usage(&report), Some(expected));
    }
    for report in [
        json!({"prompt_tokens":12,"cached_tokens":7,"prompt_cache_miss_tokens":6}),
        json!({"prompt_tokens":12,"cached_tokens":7,"prompt_cache_miss_tokens":u64::MAX}),
        json!({"input_tokens":12}),
        json!({"input_tokens":u64::MAX,"cache_read_input_tokens":1}),
        json!({"input_tokens":11,"input_tokens_details":{"cached_tokens":10,"cache_write_tokens":2}}),
    ] {
        assert_eq!(cache_usage(&report), None);
    }
}
