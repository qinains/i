//! Native dictionaries, with per-key fallback for local overrides.
use i_protocol::locale_codes;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

macro_rules! dictionaries {
    ($($code:literal),*) => {
        &[$(($code, include_str!(concat!("../../../locales/", $code, ".json")))),*]
    };
}

const BUILTIN: &[(&str, &str)] = dictionaries!(
    "en", "zh-CN", "zh-TW", "ja", "ko", "fr", "de", "es", "pt", "it", "ru", "ar", "nl", "pl", "tr",
    "vi", "th"
);

pub struct I18n {
    strings: HashMap<String, String>,
    lang: String,
}

impl I18n {
    pub fn load(lang: &str, locale_dir: &Path) -> Self {
        let mut strings = HashMap::new();
        let mut selected = String::from("en");
        for code in locale_codes(lang).into_iter().rev() {
            if let Some((_, data)) = BUILTIN.iter().find(|(key, _)| *key == code) {
                strings.extend(parse_translations(data).expect("bundled native dictionary"));
                selected.clone_from(&code);
            }
            let path = locale_dir.join(format!("{code}.json"));
            if let Ok(content) = std::fs::read_to_string(path)
                && let Ok(overrides) = parse_translations(&content)
                && !overrides.is_empty()
            {
                strings.extend(overrides);
                selected = code;
            }
        }
        Self {
            strings,
            lang: selected,
        }
    }

    pub fn t(&self, key: &str) -> String {
        self.strings
            .get(key)
            .cloned()
            .unwrap_or_else(|| key.to_string())
    }

    pub fn tf(&self, key: &str, args: &[&str]) -> String {
        // Parse the template once: a path or model name can itself contain braces.
        let mut next = args.iter().copied();
        let mut result = String::new();
        for part in self.t(key).split_inclusive('}') {
            if let Some((prefix, slot)) = part.strip_suffix('}').and_then(|s| s.rsplit_once('{'))
                && let Some(arg) = if slot.is_empty() {
                    next.next()
                } else {
                    slot.parse::<usize>()
                        .ok()
                        .and_then(|i| args.get(i).copied())
                }
            {
                result.push_str(prefix);
                result.push_str(arg);
            } else {
                result.push_str(part);
            }
        }
        result
    }

    pub fn lang(&self) -> &str {
        &self.lang
    }

    pub fn has(&self, key: &str) -> bool {
        self.strings.contains_key(key)
    }
}

pub fn detect_system_language() -> String {
    let lang = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .find(|value| !value.trim().is_empty())
        .unwrap_or_default();
    locale_codes(&lang).remove(0)
}

fn parse_translations(content: &str) -> Result<HashMap<String, String>, serde_json::Error> {
    let entries: HashMap<String, Value> = serde_json::from_str(content)?;
    Ok(entries
        .into_iter()
        .filter_map(|(key, value)| match value {
            Value::String(s) if !s.trim().is_empty() => Some((key, s)),
            _ => None,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_packaged_language_preserves_english_slots() {
        let languages: Vec<Value> =
            serde_json::from_str(include_str!("../../../locales/languages.json")).unwrap();
        assert_eq!(BUILTIN.len(), languages.len());
        let en = parse_translations(BUILTIN[0].1).unwrap();
        let slots = |s: &str| s.matches('{').count();
        for row in languages {
            let code = row["code"].as_str().unwrap();
            let data = BUILTIN.iter().find(|(key, _)| *key == code).unwrap().1;
            let locale = parse_translations(data).unwrap();
            assert_eq!(locale.len(), en.len(), "{code}");
            for (key, value) in &en {
                assert_eq!(slots(&locale[key]), slots(value), "{code}: {key}");
            }
        }
    }

    #[test]
    fn test_i18n_load() {
        let i18n = I18n::load("en", Path::new("locales"));
        assert_eq!(i18n.lang(), "en");
        assert!(i18n.has("welcome"));
        assert_eq!(i18n.t("welcome"), "Welcome to i!");
    }

    #[test]
    fn test_i18n_format() {
        let i18n = I18n::load("en", Path::new("locales"));
        let result = i18n.tf("install.prompt", &["/usr/local/bin"]);
        assert_eq!(result, "Install i to /usr/local/bin?");
    }

    #[test]
    fn regional_language_works_outside_the_source_checkout() {
        let dir = tempfile::tempdir().unwrap();
        for (tag, code) in [
            ("ja_JP.UTF-8", "ja"),
            ("fr-CA", "fr"),
            ("zh-Hant-HK", "zh-TW"),
            ("zh_SG", "zh-CN"),
            ("C.UTF-8", "en"),
        ] {
            let locale = I18n::load(tag, dir.path());
            assert_eq!(locale.lang(), code, "{tag}");
            let strings = std::fs::read_to_string(format!("locales/{code}.json")).unwrap();
            assert_eq!(
                locale.t("welcome"),
                parse_translations(&strings).unwrap()["welcome"]
            );
        }
    }

    #[test]
    fn incomplete_locale_overrides_fall_back_per_key() {
        let dir = tempfile::tempdir().unwrap();
        let write =
            |file: &str, content: &str| std::fs::write(dir.path().join(file), content).unwrap();
        write("fr.json", r#"{"welcome":"base","custom":"fallback"}"#);
        write("fr-ca.json", r#"{"welcome":"regional","custom":false}"#);
        let locale = I18n::load("fr_CA", dir.path());
        assert_eq!(locale.lang(), "fr-ca");
        assert_eq!(locale.t("welcome"), "regional");
        assert_eq!(locale.t("custom"), "fallback");
        assert_eq!(
            locale.t("error.task_empty"),
            I18n::load("fr", dir.path()).t("error.task_empty")
        );
        assert!(locale.has("error.task_empty"));
        assert_eq!(locale.t("no.such.key"), "no.such.key");
        for corrupt in ["[]", "{", r#"{"welcome":"  "}"#] {
            write("fr-ca.json", corrupt);
            assert_eq!(I18n::load("fr-CA", dir.path()).t("welcome"), "base");
        }
    }

    #[test]
    fn inserted_values_are_not_reinterpreted_as_template_tokens() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("en.json"),
            r#"{"pair":"{} + {}","named":"{1} {0} {1} {other} {9} {}"}"#,
        )
        .unwrap();
        let locale = I18n::load("en", dir.path());
        assert_eq!(locale.tf("pair", &["repo/{}", "model"]), "repo/{} + model");
        assert_eq!(
            locale.tf("named", &["{1}", "ok"]),
            "ok {1} ok {other} {9} {1}"
        );
    }
}
