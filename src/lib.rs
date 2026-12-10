//! Rule-based model router that picks an Ollama model per task and calls a local Ollama server.
//!
//! ```
//! use ollama_rust_router::RouterConfig;
//! let decision = RouterConfig::default().route("classify", "is this spam?");
//! assert_eq!(decision.model, "qwen2.5:1.5b");
//! ```
#![forbid(unsafe_code)]

pub mod client;
pub mod config;

pub use client::{BaseUrl, Client, Error, Phase, DEFAULT_BASE_URL};
pub use config::{ConfigError, Decision, Fallback, RouterConfig, Rule};
