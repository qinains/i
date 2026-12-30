use super::{Arc, Result, Running, Ui, Value, Write, json, question_response};

#[derive(Default)]
pub(super) struct Pending {
    spec: Option<Arc<Value>>,
    announced: bool,
}
impl Pending {
    pub fn publish(&mut self, spec: Value) {
        self.spec = Some(Arc::new(spec));
        self.announced = false;
    }
    pub fn snapshot(&mut self) -> Option<(Arc<Value>, bool)> {
        let spec = self.spec.clone()?;
        Some((spec, !std::mem::replace(&mut self.announced, true)))
    }
    pub fn waiting(&self) -> bool {
        self.spec.is_some()
    }
    fn claim(&mut self, shown: &Arc<Value>) -> bool {
        self.spec
            .take_if(|current| Arc::ptr_eq(current, shown))
            .is_some()
    }
}

pub(super) enum Reply<'a> {
    Local(&'a str),
    #[cfg(unix)]
    Shared(Value),
}

fn reply_label(spec: &Value, response: &Value) -> Option<String> {
    let event = if let Some(index) = response["choice"].as_u64() {
        let answer = spec["options"]
            .get(usize::try_from(index).ok()?)?
            .as_str()?;
        let mut event = json!({"answer":answer,"choice":index+1});
        if let Some(text) = response["text"].as_str() {
            event["supplement"] = json!(text);
        }
        event
    } else {
        json!({"answer":response["text"].as_str()?})
    };
    i_session::dialogue::question_reply(spec, &event)
}

pub(super) fn submit(
    task: &mut Running,
    ui: &mut Ui,
    spec: &Arc<Value>,
    reply: Reply<'_>,
    resolve: impl FnOnce(Value) -> Result<Value>,
) -> Result<()> {
    let candidate = match reply {
        #[cfg(unix)]
        Reply::Shared(value) => value,
        Reply::Local(line) => {
            let Some(response) = question_response(spec, line.trim()) else {
                ui.note("[choose an option or enter a reply up to 2048 bytes; /answer TEXT for literal text]")?;
                return Ok(());
            };
            response
        }
    };
    // Never hold the worker mutex during Share arbitration, pipe writes or redraw.
    if !task.signals.question.lock().unwrap().claim(spec) {
        ui.note("[question has changed; answer not sent]")?;
        return Ok(());
    }
    let response = resolve(candidate)?;
    if let Some(stdin) = task.child.inner().stdin.as_mut() {
        writeln!(stdin, "{response}")?;
        stdin.flush()?;
        if let Some(label) = reply_label(spec, &response) {
            ui.choice_note(&label)?;
        }
    } else {
        ui.note("[question closed; answer not sent]")?;
    }
    ui.dismiss_question()?;
    Ok(())
}

#[test]
fn question_label_uses_the_confirmed_option_or_literal_answer() {
    let spec = json!({"question":"Database?", "options":["SQLite", "PostgreSQL"]});
    for (input, expected) in [
        ("1", "SQLite"),
        ("B: local", "PostgreSQL · local"),
        ("/answer 2", "2"),
        ("other", "other"),
    ] {
        let response = question_response(&spec, input).unwrap();
        assert_eq!(
            reply_label(&spec, &response).unwrap(),
            format!("↪ Re: Database?\n  {expected}")
        );
    }
    for invalid in [json!({"choice":2}), json!({}), json!({"text":"bad\x1b[0m"})] {
        assert_eq!(reply_label(&spec, &invalid), None);
    }
}

#[test]
fn same_text_is_not_the_same_question() {
    let mut pending = Pending::default();
    let spec = serde_json::json!({"question":"again?"});
    pending.publish(spec.clone());
    let (first, new) = pending.snapshot().unwrap();
    assert!(new);
    assert!(!pending.snapshot().unwrap().1);
    pending.publish(spec);
    let (second, new) = pending.snapshot().unwrap();
    assert!(new);
    assert!(!pending.claim(&first));
    assert!(pending.claim(&second));
    assert!(!pending.claim(&second));
}
