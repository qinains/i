use super::*;

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct ShareLimits {
    pub(super) max_requests: u64,
    pub(super) max_estimated_usd: Option<f64>,
    pub(super) session_max_requests: Option<u64>,
    pub(super) session_max_estimated_usd: Option<f64>,
}

impl Default for ShareLimits {
    fn default() -> Self {
        Self {
            max_requests: 48,
            max_estimated_usd: None,
            session_max_requests: None,
            session_max_estimated_usd: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum UncertainRetryMode {
    Unlimited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub(super) enum UncertainRetries {
    Count(u8),
    Mode(UncertainRetryMode),
}

impl Default for UncertainRetries {
    fn default() -> Self {
        Self::Count(0)
    }
}

impl UncertainRetries {
    pub(super) fn allows(self, retries: u64) -> bool {
        match self {
            Self::Count(max) => retries < u64::from(max),
            Self::Mode(UncertainRetryMode::Unlimited) => true,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ApiConfig {
    #[serde(default)]
    pub(super) anthropic_cache_refresh: bool,
    pub(super) anthropic_cache_ttl: Option<String>,
    #[serde(default)]
    pub(super) resources: task_usage::ResourcePolicy,
    #[serde(default)]
    pub(super) share_limits: ShareLimits,
    #[serde(default)]
    pub(super) tool_policy: i::agent::policy::ToolPolicy,
    pub(super) protocol: Option<String>,
    pub(super) provider: Option<Value>,
    #[serde(default)]
    pub(super) provider_operations: bool,
    #[serde(default)]
    pub(super) provider_cleanup: bool,
    pub(super) base_url: Option<String>,
    pub(super) model: Option<String>,
    pub(super) api_key: Option<String>,
    pub(super) api_key_env: Option<String>,
    pub(super) max_tokens: Option<usize>,
    pub(super) plugins: Option<PathBuf>,
    #[serde(default)]
    pub(super) budget: Value,
    pub(super) io_limit_bytes: Option<usize>,
    pub(super) network_retries: Option<u8>,
    #[serde(default)]
    pub(super) uncertain_retries: UncertainRetries,
    #[serde(default)]
    pub(super) retry_interrupted_tools: bool,
    pub(super) managed_attempt_limit: Option<u8>,
    pub(super) proxy: Option<String>,
    #[serde(default)]
    pub(super) use_max_tokens: bool,
    #[serde(default)]
    pub(super) chat_stream: bool,
    #[serde(default)]
    pub(super) extra_body: serde_json::Map<String, Value>,
}

#[derive(Parser)]
#[command(
    name = "i",
    version,
    about = "i (lninl) — plugin-first agent (bundled: install/setup/start)"
)]
pub(super) struct Args {
    #[arg(long, hide = true, value_parser = ["improve", "polish", "structure"], conflicts_with_all = ["session","session_name","images","task","provider_action","analyze"])]
    pub(super) improve_draft: Option<String>,
    #[arg(long, hide = true)]
    pub(super) completion_key: Option<String>,
    #[arg(
        long,
        exclusive = true,
        help = "Print the version and installed binary build fingerprint"
    )]
    pub(super) build_version: bool,
    #[arg(long, exclusive=true, num_args=2..=5, value_names=["ACTION","NAME"], help="Durable workspace threads: init NAME PLAN | run/status/cancel NAME | start/stop/resume/takeover NAME (detached static count/sum) | reconcile NAME [apply|receipts] (read-only by default) | results NAME [AFTER] | history NAME ID [AFTER] | pull/stream NAME WORKER | pool WORKER (stdin JSONL) | heartbeat/submit/expand NAME (stdin JSON) | control NAME ID EPOCH pause/resume/cancel/steer (steer: stdin JSON) | review NAME ID EPOCH accept/retry | fork NAME ID EPOCH | patch NAME stage/check/brief/approve/clean ID EPOCH")]
    pub(super) fleet: Vec<String>,
    #[arg(
        long,
        exclusive = true,
        value_name = "AGENTS",
        help = "Run an offline synthetic fleet with 1..1000000 logical agents (no model requests)"
    )]
    pub(super) fleet_simulate: Option<i64>,
    #[arg(long, exclusive=true, num_args=3, value_names=["AGENTS","EXAM_REQUESTS","PATTERN"], help="Route offline synthetic workers by verified panel results (60+ mock requests, pattern 0 or 1; no network)")]
    pub(super) fleet_simulate_evaluated: Vec<i64>,
    #[arg(long, exclusive=true, num_args=4, value_names=["AGENTS","BUDGET","LEAF_UNITS","PARENT_UNITS"], help="Offline synthetic fleet with a shared fixed-unit budget (no model requests)")]
    pub(super) fleet_simulate_priced: Vec<i64>,
    #[arg(long, exclusive=true, num_args=6, value_names=["AGENTS","BUDGET","LEAF_UNITS","PARENT_UNITS","WORKERS","LEASES"], help="Offline synthetic fleet with worker (1..4) and lease (1..128) ceilings; no model requests")]
    pub(super) fleet_simulate_limited: Vec<i64>,
    #[arg(long,exclusive=true,num_args=4,value_names=["GOAL_JSON","GOAL_SHA256","DOCUMENT","DOCUMENT_SHA256"],help="Queue a local goal amendment with exact checkpoint and document digests; no model requests")]
    pub(super) goal_append_document: Vec<String>,
    #[arg(long, exclusive = true, hide = true)]
    pub(super) check_plugins: Option<PathBuf>,
    #[arg(long, exclusive = true, hide = true)]
    pub(super) check_plugin_schema: Option<PathBuf>,
    // Keep a positional marker so every existing clap task conflict applies.
    #[arg(long, hide = true, requires = "task")]
    pub(super) console_input_bytes: Option<usize>,
    #[arg(trailing_var_arg = true, help = "Task (reads stdin if omitted)")]
    pub(super) task: Vec<String>,
    #[arg(short = 'C', long, default_value = ".", help = "Workspace directory")]
    pub(super) dir: PathBuf,
    #[arg(long, help = "API config JSON, relative to launch directory")]
    pub(super) config: Option<PathBuf>,
    #[arg(long, conflicts_with_all = ["task", "images", "session", "session_name", "sessions"], help = "Provider management JSON; no model generation; DELETE always asks")]
    pub(super) provider_action: Option<String>,
    #[arg(long, conflicts_with_all = ["task", "images", "provider_action", "sessions"], help = "Run a named analysis plugin without changing the saved session")]
    pub(super) analyze: Option<String>,
    #[arg(long, requires = "analyze", value_parser = ["user", "assistant", "tool"], help = "Restrict analysis to selected roles (repeatable)")]
    pub(super) analysis_role: Vec<String>,
    #[arg(long, help = "API key directly (prefer over env var)")]
    pub(super) api_key: Option<String>,
    #[arg(long, help = "Credential environment variable name (default: API_KEY)")]
    pub(super) api_key_env: Option<String>,
    #[arg(
        long,
        help = "Provider adapter selector (default: openai; interpreted by provider worker)"
    )]
    pub(super) protocol: Option<String>,
    #[arg(long, help = "Trusted plugin manifest, relative to launch directory")]
    pub(super) plugins: Option<PathBuf>,
    #[arg(long = "image", help = "Workspace-relative image (repeatable, max 8)")]
    pub(super) images: Vec<String>,
    #[arg(long, help = "Maximum generated tokens per model call")]
    pub(super) max_tokens: Option<usize>,
    #[arg(
        long,
        help = "Thinking effort: auto, none, minimal, low, medium, high, xhigh, max (model dependent)"
    )]
    pub(super) effort: Option<String>,
    #[arg(short, long, help = "Model (or config.model / API_MODEL)")]
    pub(super) model: Option<String>,
    #[arg(
        long,
        value_name = "JSON",
        help = "Narrow fleet preferences for this task (requires user fleet.json)"
    )]
    pub(super) fleet_task: Option<String>,
    #[arg(
        long,
        value_name = "auto|solo|parallel|fleet",
        help = "Override this session's agent mode for one task; never grants delegation"
    )]
    pub(super) agent_mode: Option<i_services::fleet::mode::Preference>,
    #[arg(long, help = "API base URL (or config.base_url / API_BASE_URL)")]
    pub(super) base_url: Option<String>,
    #[arg(long, help = "Session JSON file", conflicts_with = "session_name")]
    pub(super) session: Option<PathBuf>,
    #[arg(long, help = "Named session in WORKSPACE/.i/sessions")]
    pub(super) session_name: Option<String>,
    #[arg(long, value_parser = ["list", "show", "delete", "backup", "restore", "page", "search", "verify-history", "reindex-history"], conflicts_with_all = ["task","clean_disk","provider_action","analyze"])]
    pub(super) sessions: Option<String>,
    #[arg(
        long,
        requires = "sessions",
        help = "Zero-based start for --sessions page or search"
    )]
    pub(super) history_start: Option<usize>,
    #[arg(
        long,
        requires = "sessions",
        help = "Literal text for --sessions search (strings and text parts only); up to 4096 records per page"
    )]
    pub(super) history_query: Option<String>,
    #[arg(
        long,
        requires = "sessions",
        help = "Directory for session backup or restore"
    )]
    pub(super) session_bundle: Option<PathBuf>,
    #[arg(long, conflicts_with_all = ["task","session","session_name","sessions","provider_action","analyze"], help = "Preview removable workspace session storage")]
    pub(super) clean_disk: bool,
    #[arg(
        long,
        requires = "clean_disk",
        help = "Include verified unreferenced image blobs older than the retention period"
    )]
    pub(super) orphan_images: bool,
    #[arg(
        long,
        requires = "clean_disk",
        help = "Ask for confirmation and remove eligible stale files"
    )]
    pub(super) apply_cleanup: bool,
    #[arg(long, requires="clean_disk", value_parser=clap::value_parser!(u32).range(24..), help="Minimum age of stale journals in hours (at least 24)")]
    pub(super) cleanup_age_hours: Option<u32>,
    #[arg(
        long,
        requires = "clean_disk",
        help = "Keep up to this many MiB of eligible stale journals, oldest removed first"
    )]
    pub(super) cleanup_keep_mib: Option<u32>,
    #[arg(long, value_parser = ["show","set","clear"], conflicts_with_all = ["task","sessions","clean_disk","provider_action","analyze","verify"])]
    pub(super) task_card: Option<String>,
    #[arg(long, requires = "task_card", help = "Local JSON task card to save")]
    pub(super) task_card_file: Option<PathBuf>,
    #[arg(long, conflicts_with_all=["task","images","sessions","clean_disk","analyze","provider_action","task_card"])]
    pub(super) fork_session: Option<PathBuf>,
    #[arg(long, requires = "fork_session")]
    pub(super) fork_at: Option<usize>,
    #[arg(long, conflicts_with_all=["task","images","sessions","clean_disk","fork_session","provider_action","analyze","task_card"])]
    pub(super) fork_worktree: Option<String>,
    #[arg(long, conflicts_with_all=["task","images","sessions","clean_disk","fork_session","fork_worktree","provider_action","analyze","task_card"])]
    pub(super) session_export: bool,
    #[arg(long, requires = "session_export")]
    pub(super) export_to: Option<PathBuf>,
    #[arg(long, requires = "session_export")]
    pub(super) export_evidence: Vec<String>,
    #[arg(long, value_parser=["show","undo","diff","diff1","diff2","diff3","diff4"], conflicts_with_all=["task","images","sessions","fork_session","provider_action","analyze","task_card"])]
    pub(super) session_context: Option<String>,
    #[arg(long, value_parser=["list","preview","apply"], conflicts_with_all=["task","images","sessions","fork_session","session_context","provider_action","analyze","task_card"])]
    pub(super) file_rewind: Option<String>,
    #[arg(long, requires = "file_rewind")]
    pub(super) rewind_id: Option<String>,
    #[arg(long, conflicts_with_all = ["sessions","clean_disk","provider_action","analyze"], help = "Run an explicitly selected JSON verification plan after the proposed final answer")]
    pub(super) verify: Option<PathBuf>,
    #[arg(long, conflicts_with_all = ["task","sessions","clean_disk","task_card","provider_action","analyze","verify","task_report","handoff_check"], help = "Export selected project context to a new directory")]
    pub(super) handoff_dir: Option<PathBuf>,
    #[arg(
        long,
        requires = "handoff_dir",
        help = "Workspace-relative file to include in a handoff (repeatable)"
    )]
    pub(super) handoff_file: Vec<PathBuf>,
    #[arg(
        long,
        requires = "handoff_dir",
        help = "Explicitly include the selected session's task card"
    )]
    pub(super) handoff_card: bool,
    #[arg(
        long,
        requires = "handoff_card",
        help = "Allow exporting a task card from a session that used private memory; review it first"
    )]
    pub(super) handoff_allow_private_card: bool,
    #[arg(long, conflicts_with_all = ["task","sessions","session","session_name","clean_disk","task_card","provider_action","analyze","verify","task_report"], help = "Verify a handoff directory without importing or executing anything")]
    pub(super) handoff_check: Option<PathBuf>,
    #[arg(long, help = "Do not load the workspace-root AGENTS.md for this task")]
    pub(super) no_project_instructions: bool,
    #[arg(long, conflicts_with_all = ["sessions","clean_disk","task_card","provider_action","analyze"], help = "Write local task timing and usage to a new JSON file")]
    pub(super) task_report: Option<PathBuf>,
    #[arg(
        long,
        requires = "task_report",
        help = "Allow the model to record local blocker categories"
    )]
    pub(super) report_blockers: bool,
    #[arg(long, value_parser = ["add","list","show","delete"],
        conflicts_with_all = ["task","task_card","sessions","clean_disk","handoff_dir","handoff_check","provider_action","analyze","verify","task_report","session","session_name","use_memory"],
        help = "Manage private notes for the current workspace without making model requests")]
    pub(super) memory: Option<String>,
    #[arg(
        long,
        requires = "memory",
        help = "Private memory ID for show or delete"
    )]
    pub(super) memory_id: Option<String>,
    #[arg(long, requires = "memory", help = "Title for a new private memory")]
    pub(super) memory_title: Option<String>,
    #[arg(
        long,
        requires = "memory",
        help = "Local UTF-8 text file for a new private memory"
    )]
    pub(super) memory_file: Option<PathBuf>,
    #[arg(long, conflicts_with_all = ["sessions","clean_disk","task_card","handoff_dir","handoff_check","provider_action","analyze","memory"],
        help = "Send an explicitly selected private memory to the model for this task only (repeatable, max 4)")]
    pub(super) use_memory: Vec<String>,
    #[arg(long, conflicts_with_all = ["sessions","clean_disk","task_card","handoff_dir","handoff_check","provider_action","analyze","memory"],
        help = "Read existing session context but do not save this task to session history or output archives")]
    pub(super) private_turn: bool,
    #[arg(
        long = "yolo",
        visible_alias = "dangerously-skip-permissions",
        help = "Default to auto approval; trusted environments ONLY"
    )]
    pub(super) yes: bool,
    #[arg(
        long,
        help = "Allow unsandboxed Shell without default confirmation for this launch; explicit policy still applies"
    )]
    pub(super) allow_unsandboxed_shell: bool,
    #[arg(
        long,
        help = "Pre-approve tool prompts (including unsandboxed Shell) and allow local reads, writes and edits outside the workspace in auto mode; denials and interrupted-batch recovery checks still apply"
    )]
    pub(super) allow_all: bool,
    #[arg(long, default_value_t = usize::MAX)]
    pub(super) max_steps: usize,
    #[arg(
        long,
        help = "Shell time cap in seconds (default: 120 unless the tool specifies a duration; 0 disables the cap)"
    )]
    pub(super) timeout: Option<u64>,
}
