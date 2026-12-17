//! Hook process controls exposed to host adapters.

pub use crate::runtime_config::hook::{
    enter_hook_runtime_mode, hook_embedding_timeout_secs, hook_runtime_mode,
    DEFAULT_HOOK_EMBEDDING_TIMEOUT_SECS, ENV_HOOK_EMBEDDING_TIMEOUT_SECS,
};
