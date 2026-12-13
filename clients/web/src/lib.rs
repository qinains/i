use i_agent as agent;
use i_agent::analysis;
use i_tools as workspace;
pub mod platform {
    #[cfg(all(target_arch = "wasm32", feature = "wasm"))]
    pub use crate::wasm;
    pub use i_tools::platform::*;
}
mod anthropic;
pub mod input;
#[cfg(feature = "wasm")]
pub mod plugins;
pub mod provider;
mod responses;
#[cfg(all(target_arch = "wasm32", feature = "wasm"))]
mod runtime;
pub mod session;
#[cfg(all(target_arch = "wasm32", feature = "wasm"))]
mod verification;
#[cfg(all(target_arch = "wasm32", feature = "wasm"))]
pub mod wasm;
#[cfg(all(target_arch = "wasm32", feature = "wasm"))]
pub use runtime::BrowserAgent;
