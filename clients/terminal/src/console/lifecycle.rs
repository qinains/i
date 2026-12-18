use super::{Result, Running, ensure};

/// A worker is either owned here or has already been retired. EOF drains queued
/// input, whereas /exit discards it and waits only for the current worker.
#[derive(Default)]
pub(super) struct Lifecycle<T = Running> {
    worker: Option<T>,
    pub eof: bool,
    pub exiting: bool,
    pub status: i32,
}

impl<T> Lifecycle<T> {
    pub fn new() -> Self {
        Self {
            worker: None,
            eof: false,
            exiting: false,
            status: 0,
        }
    }
    pub fn active(&self) -> bool {
        self.worker.is_some()
    }
    pub fn current(&self) -> Option<&T> {
        self.worker.as_ref()
    }
    pub fn current_mut(&mut self) -> Option<&mut T> {
        self.worker.as_mut()
    }
    pub fn launch(&mut self, start: impl FnOnce() -> Result<T>) -> Result<()> {
        ensure!(
            !self.active() && !self.exiting,
            "console cannot start another worker"
        );
        self.worker = Some(start()?);
        Ok(())
    }
    pub fn drained(&self, queued: bool) -> bool {
        !self.active() && (self.exiting || (self.eof && !queued))
    }
    pub fn retire(&mut self, status: i32) -> Option<T> {
        let worker = self.worker.take()?;
        self.status = status;
        Some(worker)
    }
}
impl Lifecycle<Running> {
    pub fn poll(&mut self) -> Result<Option<Running>> {
        let Some(task) = self.current_mut() else {
            return Ok(None);
        };
        let Some(code) = task.poll()? else {
            return Ok(None);
        };
        Ok(self.retire(code))
    }
}
#[test]
fn exit_and_eof_have_distinct_drain_rules() {
    let mut lifecycle = Lifecycle::new();
    lifecycle.launch(|| Ok(1)).unwrap();
    assert!(lifecycle.launch(|| panic!("double launch")).is_err());
    lifecycle.eof = true;
    assert!(!lifecycle.drained(false));
    assert_eq!(lifecycle.retire(130), Some(1));
    assert_eq!(lifecycle.retire(0), None);
    assert_eq!(lifecycle.status, 130);
    assert!(!lifecycle.drained(true));
    assert!(lifecycle.drained(false));
    lifecycle.exiting = true;
    assert!(lifecycle.drained(true));
    assert!(lifecycle.launch(|| panic!("launch after exit")).is_err());
}
