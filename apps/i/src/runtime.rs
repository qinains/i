use super::*;

pub(super) struct Workspace {
    pub(super) io_limit: usize,
    pub(super) root: PathBuf,
    pub(super) yes: bool,
    pub(super) recovering_effects: bool,
    pub(super) interrupted: execution::InterruptedEffects,
    pub(super) timeout: Option<Duration>,
    pub(super) meter: task_meter::Meter,
    pub(super) read_versions: i::workspace::ReadVersions,
}

pub(super) struct Api {
    pub(super) model_facts: Value,
    pub(super) catalog_scope: Option<String>,
    pub(super) client: reqwest::Client,
    pub(super) url: String,
    pub(super) key: String,
    pub(super) protocol: String,
    pub(super) model: String,
    pub(super) budget_connection: String,
    pub(super) max_tokens: usize,
    pub(super) managed_budget_epoch: Option<String>,
    pub(super) config: ApiConfig,
    pub(super) plugins: Plugins,
    pub(super) session_writer: Mutex<Option<i_session::session_log::Writer>>,
    pub(super) connection_worker: Arc<worker::ConnectionWorker>,
    pub(super) turn: TurnState,
}
