#![allow(async_fn_in_trait)]

pub use i_agent as agent;
pub use i_agent::analysis;
pub mod application;
pub use i_web as browser;
pub mod error;
pub mod i18n;
#[cfg(not(target_arch = "wasm32"))]
pub use i_kernel as kernel;
pub use i_tools as workspace;
pub use i_web::platform;
