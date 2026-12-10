//! Routing rules: loading, validation and the `route` decision.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

/// Largest config file we are willing to read.
pub const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// One routing rule: prompts for `task` up to `max_prompt_bytes` go to `model`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub task: String,
    pub max_prompt_bytes: usize,
    pub model: String,
    pub max_tokens: u32,
}

/// Model used when no rule matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fallback {
    pub model: String,
    pub max_tokens: u32,
}

/// A validated set of routing rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouterConfig {
    pub rules: Vec<Rule>,
    pub fallback: Fallback,
}

/// The routing result. `matched_rule` is the index into `rules`, or `None` for the fallback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Decision {
    pub task: String,
    pub prompt_bytes: usize,
    pub model: String,
    pub max_tokens: u32,
    pub matched_rule: Option<usize>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read config file: {0}")]
    Read(#[from] std::io::Error),
    #[error("config file is larger than {MAX_CONFIG_BYTES} bytes")]
    TooLarge,
    #[error("config is not valid JSON for this schema: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("config has no rules")]
    NoRules,
    #[error("rule {index}: task is empty")]
    EmptyTask { index: usize },
    #[error("rule {index}: model is empty")]
    EmptyModel { index: usize },
    #[error("rule {index}: max_prompt_bytes must be greater than zero")]
    ZeroPromptLimit { index: usize },
    #[error("rule {index}: max_tokens must be greater than zero")]
    ZeroMaxTokens { index: usize },
    #[error("rule {index}: duplicate of an earlier rule (task {task:?}, max_prompt_bytes {max_prompt_bytes})")]
    DuplicateRule {
        index: usize,
        task: String,
        max_prompt_bytes: usize,
    },
    #[error("fallback model is empty")]
    EmptyFallbackModel,
    #[error("fallback max_tokens must be greater than zero")]
    ZeroFallbackTokens,
}

impl Default for RouterConfig {
    /// Built-in rules used when no config file is given.
    fn default() -> Self {
        let rule = |task: &str, max_prompt_bytes, model: &str, max_tokens| Rule {
            task: task.to_string(),
            max_prompt_bytes,
            model: model.to_string(),
            max_tokens,
        };
        RouterConfig {
            rules: vec![
                rule("classify", 4_096, "qwen2.5:1.5b", 256),
                rule("code", 16_384, "qwen2.5-coder:7b", 2_048),
                rule("chat", 8_192, "llama3.2:3b", 1_024),
            ],
            fallback: Fallback {
                model: "llama3.1:8b".to_string(),
                max_tokens: 4_096,
            },
        }
    }
}

fn blank(s: &str) -> bool {
    s.trim().is_empty()
}

impl RouterConfig {
    /// Parse and validate a JSON config.
    pub fn from_json(text: &str) -> Result<Self, ConfigError> {
        let cfg: RouterConfig = serde_json::from_str(text)?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Read, parse and validate a JSON config file (at most [`MAX_CONFIG_BYTES`]).
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        if std::fs::metadata(path)?.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge);
        }
        Self::from_json(&std::fs::read_to_string(path)?)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.rules.is_empty() {
            return Err(ConfigError::NoRules);
        }
        let mut seen = HashSet::new();
        for (index, r) in self.rules.iter().enumerate() {
            if blank(&r.task) {
                return Err(ConfigError::EmptyTask { index });
            }
            if blank(&r.model) {
                return Err(ConfigError::EmptyModel { index });
            }
            if r.max_prompt_bytes == 0 {
                return Err(ConfigError::ZeroPromptLimit { index });
            }
            if r.max_tokens == 0 {
                return Err(ConfigError::ZeroMaxTokens { index });
            }
            if !seen.insert((r.task.as_str(), r.max_prompt_bytes)) {
                return Err(ConfigError::DuplicateRule {
                    index,
                    task: r.task.clone(),
                    max_prompt_bytes: r.max_prompt_bytes,
                });
            }
        }
        if blank(&self.fallback.model) {
            return Err(ConfigError::EmptyFallbackModel);
        }
        if self.fallback.max_tokens == 0 {
            return Err(ConfigError::ZeroFallbackTokens);
        }
        Ok(())
    }

    /// Pick a model. Among rules whose `task` equals `task` exactly and whose
    /// `max_prompt_bytes` is at least the prompt's UTF-8 byte length, the one
    /// with the smallest limit wins; otherwise the fallback is used.
    pub fn route(&self, task: &str, prompt: &str) -> Decision {
        let prompt_bytes = prompt.len();
        let best = self
            .rules
            .iter()
            .enumerate()
            .filter(|(_, r)| r.task == task && prompt_bytes <= r.max_prompt_bytes)
            .min_by_key(|(i, r)| (r.max_prompt_bytes, *i));
        match best {
            Some((i, r)) => Decision {
                task: task.to_string(),
                prompt_bytes,
                model: r.model.clone(),
                max_tokens: r.max_tokens,
                matched_rule: Some(i),
            },
            None => Decision {
                task: task.to_string(),
                prompt_bytes,
                model: self.fallback.model.clone(),
                max_tokens: self.fallback.max_tokens,
                matched_rule: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(rules: &str) -> String {
        format!(r#"{{"rules":[{rules}],"fallback":{{"model":"fb","max_tokens":10}}}}"#)
    }

    #[test]
    fn default_config_is_valid_and_routes_by_task() {
        let c = RouterConfig::default();
        c.validate().unwrap();
        let d = c.route("classify", "is this spam?");
        assert_eq!(d.model, "qwen2.5:1.5b");
        assert_eq!(d.max_tokens, 256);
        assert_eq!(d.matched_rule, Some(0));
        assert_eq!(c.route("code", "fn main() {}").model, "qwen2.5-coder:7b");
    }

    #[test]
    fn oversized_prompt_and_unknown_task_use_fallback() {
        let c = RouterConfig::default();
        let big = "x".repeat(4_097);
        let d = c.route("classify", &big);
        assert_eq!(d.model, "llama3.1:8b");
        assert_eq!(d.matched_rule, None);
        assert_eq!(d.prompt_bytes, 4_097);
        assert_eq!(
            c.route("CLASSIFY", "hi").matched_rule,
            None,
            "task match is exact"
        );
        assert_eq!(c.route("", "hi").matched_rule, None);
    }

    #[test]
    fn limit_is_inclusive_and_counts_utf8_bytes() {
        let c = RouterConfig::from_json(&cfg(
            r#"{"task":"t","max_prompt_bytes":4,"model":"m","max_tokens":1}"#,
        ))
        .unwrap();
        assert_eq!(c.route("t", "abcd").matched_rule, Some(0));
        // "é" is 2 bytes in UTF-8, so "ééé" is 6 bytes even though it is 3 chars.
        assert_eq!(c.route("t", "ééé").matched_rule, None);
    }

    #[test]
    fn smallest_fitting_limit_wins_regardless_of_order() {
        let c = RouterConfig::from_json(&cfg(
            r#"{"task":"t","max_prompt_bytes":1000,"model":"big","max_tokens":9},
               {"task":"t","max_prompt_bytes":10,"model":"small","max_tokens":1}"#,
        ))
        .unwrap();
        assert_eq!(c.route("t", "short").model, "small");
        assert_eq!(c.route("t", &"y".repeat(500)).model, "big");
        assert_eq!(c.route("t", &"y".repeat(1001)).model, "fb");
    }

    #[test]
    fn rejects_empty_model_zero_limits_and_duplicates() {
        let err = |rules: &str| RouterConfig::from_json(&cfg(rules)).unwrap_err();
        assert!(matches!(
            err(r#"{"task":"t","max_prompt_bytes":1,"model":"  ","max_tokens":1}"#),
            ConfigError::EmptyModel { index: 0 }
        ));
        assert!(matches!(
            err(r#"{"task":"t","max_prompt_bytes":0,"model":"m","max_tokens":1}"#),
            ConfigError::ZeroPromptLimit { index: 0 }
        ));
        assert!(matches!(
            err(r#"{"task":"t","max_prompt_bytes":1,"model":"m","max_tokens":0}"#),
            ConfigError::ZeroMaxTokens { index: 0 }
        ));
        assert!(matches!(
            err(r#"{"task":"","max_prompt_bytes":1,"model":"m","max_tokens":1}"#),
            ConfigError::EmptyTask { index: 0 }
        ));
        assert!(matches!(
            err(
                r#"{"task":"t","max_prompt_bytes":5,"model":"a","max_tokens":1},
                   {"task":"t","max_prompt_bytes":5,"model":"b","max_tokens":2}"#
            ),
            ConfigError::DuplicateRule { index: 1, .. }
        ));
        assert!(matches!(err(""), ConfigError::NoRules));
    }

    #[test]
    fn rejects_bad_fallback_unknown_fields_and_bad_types() {
        let bad_fb = r#"{"rules":[{"task":"t","max_prompt_bytes":1,"model":"m","max_tokens":1}],
                         "fallback":{"model":"","max_tokens":1}}"#;
        assert!(matches!(
            RouterConfig::from_json(bad_fb).unwrap_err(),
            ConfigError::EmptyFallbackModel
        ));
        let zero_fb = bad_fb.replace(r#""model":"""#, r#""model":"x""#).replace(
            r#""fallback":{"model":"x","max_tokens":1}"#,
            r#""fallback":{"model":"x","max_tokens":0}"#,
        );
        assert!(matches!(
            RouterConfig::from_json(&zero_fb).unwrap_err(),
            ConfigError::ZeroFallbackTokens
        ));
        for hostile in [
            "",
            "{",
            "null",
            "[]",
            r#"{"rules":[],"fallback":{"model":"m","max_tokens":1},"extra":1}"#,
            &cfg(r#"{"task":"t","max_prompt_bytes":-1,"model":"m","max_tokens":1}"#),
            &cfg(r#"{"task":"t","max_prompt_bytes":"10","model":"m","max_tokens":1}"#),
            &cfg(r#"{"task":"t","max_prompt_bytes":1,"model":"m","max_tokens":99999999999}"#),
        ] {
            assert!(
                matches!(
                    RouterConfig::from_json(hostile).unwrap_err(),
                    ConfigError::Parse(_)
                ),
                "expected parse error for {hostile:?}"
            );
        }
    }

    #[test]
    fn load_rejects_missing_and_oversized_files() {
        let dir = std::env::temp_dir().join(format!("orr-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(matches!(
            RouterConfig::load(&dir.join("missing.json")).unwrap_err(),
            ConfigError::Read(_)
        ));
        let big = dir.join("big.json");
        std::fs::write(&big, vec![b' '; MAX_CONFIG_BYTES as usize + 1]).unwrap();
        assert!(matches!(
            RouterConfig::load(&big).unwrap_err(),
            ConfigError::TooLarge
        ));
        let ok = dir.join("ok.json");
        std::fs::write(
            &ok,
            serde_json::to_string(&RouterConfig::default()).unwrap(),
        )
        .unwrap();
        assert_eq!(RouterConfig::load(&ok).unwrap(), RouterConfig::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
