//! Negotiated local console approvals. Legacy and Share workers still use y/n.
use serde::{Deserialize, Serialize};

pub const CHANNEL: &str = "I_CONSOLE_SCOPED_APPROVAL";
pub const FRAME: &str = ":tool-approval:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Allow,
    Deny,
    Superseded,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub id: u64,
    pub decision: Decision,
}

#[test]
fn scoped_replies_preserve_the_request_and_decision() {
    for (decision, wire) in [
        (Decision::Allow, "allow"),
        (Decision::Deny, "deny"),
        (Decision::Superseded, "superseded"),
    ] {
        let reply = Reply { id: 42, decision };
        let encoded = serde_json::to_value(&reply).unwrap();
        assert_eq!(encoded, serde_json::json!({"id":42,"decision":wire}));
        assert_eq!(serde_json::from_value::<Reply>(encoded).unwrap(), reply);
    }
}

#[test]
fn malformed_or_ambiguous_replies_are_not_approvals() {
    for input in [
        r#"{"decision":"allow"}"#,
        r#"{"id":42}"#,
        r#"{"id":-1,"decision":"allow"}"#,
        r#"{"id":42,"decision":"yes"}"#,
        r#"{"id":42,"decision":"allow","scope":"all"}"#,
        r#"{"id":42,"decision":"deny","decision":"allow"}"#,
    ] {
        assert!(serde_json::from_str::<Reply>(input).is_err(), "{input}");
    }
}
