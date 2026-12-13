use crate::{agent::CompletionCheck, platform::FileSystem};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Verification {
    checks: Vec<Check>,
    #[serde(default)]
    repair_attempts: u8,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Check {
    FileExists { path: String },
    JsonSchema { path: String, schema: Schema },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Schema {
    #[serde(rename = "type")]
    kind: ObjectType,
    #[serde(default)]
    properties: BTreeMap<String, Property>,
    #[serde(default)]
    required: Vec<String>,
    #[serde(default = "allow_extras", rename = "additionalProperties")]
    additional_properties: bool,
}

fn allow_extras() -> bool {
    true
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum ObjectType {
    Object,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Property {
    #[serde(rename = "type")]
    kind: ValueType,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum ValueType {
    String,
    Number,
    Integer,
    Boolean,
    Array,
    Object,
    Null,
}

impl ValueType {
    fn matches(&self, value: &Value) -> bool {
        match self {
            Self::String => value.is_string(),
            Self::Number => value.is_number(),
            Self::Integer => value
                .as_number()
                .is_some_and(|n| n.as_f64().is_some_and(|v| v.fract() == 0.0)),
            Self::Boolean => value.is_boolean(),
            Self::Array => value.is_array(),
            Self::Object => value.is_object(),
            Self::Null => value.is_null(),
        }
    }
}

impl Check {
    fn path(&self) -> &str {
        match self {
            Self::FileExists { path } | Self::JsonSchema { path, .. } => path,
        }
    }
}

impl Verification {
    pub(super) fn parse(text: &str, fs: &impl FileSystem) -> Result<Option<Self>> {
        ensure!(text.len() <= 16_384, "completion plan exceeds 16 KiB");
        let Some(plan) = serde_json::from_str::<Option<Self>>(text)
            .context("invalid browser completion plan")?
        else {
            return Ok(None);
        };
        ensure!(
            (1..=8).contains(&plan.checks.len()) && plan.repair_attempts <= 2,
            "completion plan requires 1..8 checks and at most 2 repairs"
        );
        for check in &plan.checks {
            let path = check.path();
            let resolved = fs.resolve_path(path, false)?;
            ensure!(
                path != "/tmp"
                    && !path.starts_with("/tmp/")
                    && !resolved.is_absolute()
                    && !path.chars().any(char::is_control)
                    && path.len() <= 1024,
                "completion check must target a file in the browser workspace (not /tmp)"
            );
            if let Check::JsonSchema { schema, .. } = check {
                let required: BTreeSet<_> = schema.required.iter().collect();
                ensure!(
                    schema.properties.len() <= 64
                        && required.len() == schema.required.len()
                        && required
                            .iter()
                            .all(|key| schema.properties.contains_key(*key)),
                    "invalid completion schema: required keys must be distinct declared properties"
                );
            }
        }
        Ok(Some(plan))
    }

    pub(super) fn criteria(&self) -> Value {
        json!(self.checks)
    }

    pub(super) async fn check(&mut self, fs: &impl FileSystem) -> Result<CompletionCheck> {
        let mut errors = Vec::new();
        for check in &self.checks {
            let name = check.path();
            let path = fs.resolve_path(name, false)?;
            let Some(metadata) = fs.metadata(&path).await?.filter(|meta| meta.is_file) else {
                errors.push(format!("{}: expected a regular file", json!(name)));
                continue;
            };
            if let Check::JsonSchema { schema, .. } = check {
                let result = async {
                    const LIMIT: usize = 128 * 1024;
                    ensure!(
                        metadata.len <= LIMIT as u64,
                        "JSON file exceeds the 128 KiB verification limit"
                    );
                    let bytes = fs
                        .read_file_limited(&path, LIMIT)
                        .await
                        .map_err(|_| anyhow::anyhow!("could not read JSON file"))?;
                    schema.check_json(&bytes)
                }
                .await;
                if let Err(message) = result {
                    errors.push(format!("{}: {message}", json!(name)));
                }
            }
        }
        if errors.is_empty() {
            return Ok(CompletionCheck::Pass);
        }
        let retry = self.repair_attempts > 0;
        self.repair_attempts = self.repair_attempts.saturating_sub(1);
        Ok(CompletionCheck::Failed {
            feedback: errors.join("\n"),
            retry,
        })
    }
}

impl Schema {
    fn check_json(&self, bytes: &[u8]) -> Result<()> {
        let value: Value = serde_json::from_slice(bytes).map_err(|error| {
            anyhow::anyhow!(
                "invalid JSON at line {}, column {}",
                error.line(),
                error.column()
            )
        })?;
        let object = value.as_object().context("expected a JSON object")?;
        let mut differences = Vec::new();
        for key in &self.required {
            if !object.contains_key(key) {
                differences.push(format!("missing required property {}", json!(key)));
            }
        }
        for (key, property) in &self.properties {
            if object
                .get(key)
                .is_some_and(|value| !property.kind.matches(value))
            {
                differences.push(format!(
                    "property {} must have type {}",
                    json!(key),
                    json!(property.kind)
                ));
            }
        }
        if !self.additional_properties
            && object.keys().any(|key| !self.properties.contains_key(key))
        {
            differences.push("remove properties not declared in the schema".into());
        }
        ensure!(differences.is_empty(), "{}", differences.join("; "));
        Ok(())
    }
}
