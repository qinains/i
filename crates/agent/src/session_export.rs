use serde_json::Value;

// The export is an allowlist; never serialize transcript objects verbatim.
pub fn render(history: &[Value], private_context: bool, evidence: &[(String, String)]) -> String {
    fn literal(out: &mut String, text: &str) {
        for line in text.lines() {
            out.push_str("    ");
            out.extend(line.chars().filter(|c| !c.is_control() || *c == '\t'));
            out.push('\n');
        }
        out.push('\n');
    }
    let mut out = String::from("# Session export\n\n");
    if private_context || history.iter().any(|m| m["_i_private_context_used"] == true) {
        out.push_str("Dialogue and evidence withheld: this session used private context.\n");
        return out;
    }
    for message in history {
        if message["_i_tool_images"] == true {
            continue;
        }
        let heading = match message["role"].as_str() {
            Some("user") => "User",
            Some("assistant") => "Assistant",
            _ => continue,
        };
        let content = &message["content"];
        if content.is_null() {
            continue;
        }
        out.push_str(&format!("## {heading}\n\n"));
        if let Some(text) = content.as_str() {
            literal(&mut out, text);
        } else if let Some(parts) = content.as_array() {
            for part in parts {
                if matches!(
                    part["type"].as_str(),
                    Some("text" | "input_text" | "output_text")
                ) {
                    if let Some(text) = part["text"].as_str() {
                        literal(&mut out, text);
                    }
                } else if matches!(part["type"].as_str(), Some("image_url" | "input_image")) {
                    out.push_str("    [image omitted]\n\n");
                }
            }
        }
    }
    for (id, text) in evidence {
        out.push_str("## Selected evidence\n\n");
        literal(&mut out, id);
        literal(&mut out, text);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn export_omits_non_dialogue_fields_and_private_derivatives() {
        let history = [
            json!({"role":"user","content":[{"type":"text","text":"hello"},{"type":"image_url","image_url":"SECRET_IMAGE"}]}),
            json!({"role":"assistant","content":"response","reasoning":"SECRET_THOUGHT"}),
            json!({"role":"tool","content":"SECRET_TOOL"}),
        ];
        let out = render(&history, false, &[]);
        assert!(
            out.contains("hello") && out.contains("response") && out.contains("[image omitted]")
        );
        assert!(!out.contains("SECRET"));
        assert!(!render(&history, true, &[("id".into(), "evidence".into())]).contains("response"));
    }
}
