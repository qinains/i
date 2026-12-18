use super::{Arc, Result, Running, Ui, Value, Write, question_response};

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
        let choice = response["choice"].as_u64().map(|n| {
            format!(
                "{}. {}",
                (b'A' + n as u8) as char,
                spec["options"][n as usize].as_str().unwrap_or_default()
            )
        });
        let answer = [choice.as_deref(), response["text"].as_str()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        ui.choice_note(&format!(
            "↪ Re: {}\n  {answer}",
            spec["question"].as_str().unwrap_or_default()
        ))?;
    } else {
        ui.note("[question closed; answer not sent]")?;
    }
    ui.dismiss_question()?;
    Ok(())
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
