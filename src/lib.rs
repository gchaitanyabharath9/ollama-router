//! Rule-based model router that picks an Ollama model per task and calls a local Ollama server.
//!
//! - [`RouterConfig::route`] picks a model chain and `max_tokens` from rules (no network).
//! - [`Client`] calls Ollama's `/api/generate`, `/api/chat` (both with optional
//!   NDJSON streaming) and `/api/tags`, over plain `http://`.
//! - [`Client::select_installed`] walks the model chain and keeps the first
//!   installed model.
//!
//! ```
//! use ollama_router::RouterConfig;
//! let decision = RouterConfig::default().route("classify", "is this spam?");
//! assert_eq!(decision.model, "qwen2.5:1.5b");
//! ```
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod client;
pub mod config;
pub mod ndjson;

pub use client::{
    model_names_match, BaseUrl, Client, Error, Message, Phase, RetryPolicy, DEFAULT_BASE_URL,
};
pub use config::{ConfigError, Decision, Fallback, RouteOptions, RouterConfig, Rule};
pub use ndjson::{NdjsonError, NdjsonParser};
