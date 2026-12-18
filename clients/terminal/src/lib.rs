//! Terminal adapters consume session and capability APIs, not the application binary.
use i_services::{
    approval, brand, codex_usage, connections, desktop, executable, handle, model_settings, option,
    paths, personal_memory, resolve_manifest, statusline,
};
use i_session::{image_markers, output_archive, session_log, session_meter, state, steering};
mod clipboard;
mod command_catalog;
pub mod console;
mod console_editor;
mod console_history;
mod console_sessions;
mod console_tools;
mod console_ui;
mod file_link;
mod labels;
mod markdown;
pub mod readline;
pub mod share;
pub mod terminal_mode;
#[cfg(test)]
mod tests;
