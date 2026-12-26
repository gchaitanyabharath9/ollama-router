//! Routing rules: loading, validation and the `route` decision.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::path::Path;

/// Largest config file we are willing to read.
pub const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// One routing rule: prompts for `task` up to `max_prompt_bytes` go to the
/// first installed model in `models`.
///
/// In JSON a rule names either one `"model"` or a `"models"` list
/// (`[primary, fallback, ...]`); both forms load into [`Rule::models`].
///
/// ```
/// use ollama_router::RouterConfig;
/// let cfg = RouterConfig::from_json(r#"{
///   "rules": [{"task":"code","max_prompt_bytes":100,
///              "models":["qwen2.5-coder:7b","qwen2.5-coder:1.5b"],"max_tokens":64}],
///   "fallback": {"model":"llama3.1:8b","max_tokens":64}
/// }"#).unwrap();
/// assert_eq!(cfg.rules[0].model(), "qwen2.5-coder:7b");
/// assert_eq!(cfg.route("code", "x").candidates.len(), 2);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawRule", into = "RawRule")]
pub struct Rule {
    /// Task name; matched exactly against the request task.
    pub task: String,
    /// Largest prompt (UTF-8 bytes) this rule accepts, inclusive.
    pub max_prompt_bytes: usize,
    /// Model chain: the primary model first, then fallbacks in order.
    pub models: Vec<String>,
    /// Sent to Ollama as `options.num_predict`.
    pub max_tokens: u32,
}

impl Rule {
    /// The primary model (first of [`Rule::models`]), or `""` if the list is empty.
    pub fn model(&self) -> &str {
        self.models.first().map(String::as_str).unwrap_or("")
    }
}

/// On-disk form of a rule: exactly one of `model` or `models`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    task: String,
    max_prompt_bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    models: Option<Vec<String>>,
    max_tokens: u32,
}

impl TryFrom<RawRule> for Rule {
    type Error = String;
    fn try_from(raw: RawRule) -> Result<Self, String> {
        let models = match (raw.model, raw.models) {
            (Some(m), None) => vec![m],
            (None, Some(list)) => list,
            (Some(_), Some(_)) => {
                return Err("a rule has both \"model\" and \"models\"; use one".to_string())
            }
            (None, None) => return Err("a rule needs \"model\" or \"models\"".to_string()),
        };
        Ok(Rule {
            task: raw.task,
            max_prompt_bytes: raw.max_prompt_bytes,
            models,
            max_tokens: raw.max_tokens,
        })
    }
}

impl From<Rule> for RawRule {
    fn from(r: Rule) -> Self {
        let (model, models) = if r.models.len() == 1 {
            (r.models.into_iter().next(), None)
        } else {
            (None, Some(r.models))
        };
        RawRule {
            task: r.task,
            max_prompt_bytes: r.max_prompt_bytes,
            model,
            models,
            max_tokens: r.max_tokens,
        }
    }
}

/// Model used when no rule matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fallback {
    /// Model name.
    pub model: String,
    /// Sent to Ollama as `options.num_predict`.
    pub max_tokens: u32,
}

/// A validated set of routing rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouterConfig {
    /// Routing rules, in file order.
    pub rules: Vec<Rule>,
    /// Used when no rule matches.
    pub fallback: Fallback,
}

/// The optional `options` objects of a config's rules and fallback, to be
/// forwarded to Ollama with [`Client::with_options`](crate::Client::with_options).
///
/// Load it with [`RouterConfig::from_json_with_options`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RouteOptions {
    rules: Vec<Map<String, Value>>,
    fallback: Map<String, Value>,
}

impl RouteOptions {
    /// The options of the rule (or fallback) that produced `decision`; empty
    /// when it has none.
    pub fn for_decision(&self, decision: &Decision) -> Map<String, Value> {
        match decision.matched_rule {
            Some(i) => self.rules.get(i).cloned().unwrap_or_default(),
            None => self.fallback.clone(),
        }
    }
}

/// Config file form that also accepts `options` on each route.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigWithOptions {
    rules: Vec<RuleWithOptions>,
    fallback: FallbackWithOptions,
}

/// Fields are repeated from [`RawRule`] because `flatten` would switch off
/// `deny_unknown_fields`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleWithOptions {
    task: String,
    max_prompt_bytes: usize,
    model: Option<String>,
    models: Option<Vec<String>>,
    max_tokens: u32,
    options: Option<Map<String, Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FallbackWithOptions {
    model: String,
    max_tokens: u32,
    options: Option<Map<String, Value>>,
}

/// The routing result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Decision {
    /// The request task, as given.
    pub task: String,
    /// UTF-8 byte length of the prompt.
    pub prompt_bytes: usize,
    /// The model to call: the first candidate, until
    /// [`Client::select_installed`](crate::Client::select_installed) picks another.
    pub model: String,
    /// Sent to Ollama as `options.num_predict`.
    pub max_tokens: u32,
    /// Index into `rules`, or `None` when the fallback was used.
    pub matched_rule: Option<usize>,
    /// The model chain to try in order (the matched rule's `models`, or the
    /// fallback model alone).
    pub candidates: Vec<String>,
}

/// `name:cloud` and `name:<size>-cloud` are the tags Ollama gives remote models.
fn is_cloud_model(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    name.ends_with(":cloud") || (name.contains(':') && name.ends_with("-cloud"))
}

impl Decision {
    /// A copy of the decision with remote `:cloud` models left out of the chain,
    /// and `model` set to the first one that remains. `None` if none remains.
    ///
    /// Models are recognised by name only (a tag of `cloud`, or one ending in
    /// `-cloud`), so a copy of a remote model under another name is not caught.
    ///
    /// ```
    /// use ollama_router::RouterConfig;
    /// let cfg = RouterConfig::from_json(r#"{
    ///   "rules": [{"task":"t","max_prompt_bytes":9,"models":["a:cloud","b:1b"],"max_tokens":1}],
    ///   "fallback": {"model":"b:1b","max_tokens":1}
    /// }"#).unwrap();
    /// let d = cfg.route("t", "hi").without_cloud_models().unwrap();
    /// assert_eq!((d.model.as_str(), d.candidates.len()), ("b:1b", 1));
    /// ```
    pub fn without_cloud_models(&self) -> Option<Decision> {
        let chain = if self.candidates.is_empty() {
            std::slice::from_ref(&self.model)
        } else {
            &self.candidates
        };
        let candidates: Vec<String> = chain
            .iter()
            .filter(|m| !is_cloud_model(m))
            .cloned()
            .collect();
        let model = candidates.first()?.clone();
        Some(Decision {
            model,
            candidates,
            ..self.clone()
        })
    }
}

/// Why a config was rejected.
#[allow(missing_docs)] // variant names and messages say it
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
    #[error("rule {index}: model {model:?} is listed twice")]
    DuplicateModel { index: usize, model: String },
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
            models: vec![model.to_string()],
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

    /// Like [`RouterConfig::from_json`], but each rule and the fallback may
    /// also have an `options` object, returned as [`RouteOptions`].
    /// (`from_json` and `load` reject that field.)
    ///
    /// ```
    /// use ollama_router::RouterConfig;
    /// let (cfg, options) = RouterConfig::from_json_with_options(r#"{
    ///   "rules": [{"task":"t","max_prompt_bytes":9,"model":"m","max_tokens":1,
    ///              "options":{"temperature":0.2}}],
    ///   "fallback": {"model":"m","max_tokens":1}
    /// }"#).unwrap();
    /// let decision = cfg.route("t", "hi");
    /// assert_eq!(options.for_decision(&decision)["temperature"], 0.2);
    /// ```
    pub fn from_json_with_options(text: &str) -> Result<(Self, RouteOptions), ConfigError> {
        let raw: ConfigWithOptions = serde_json::from_str(text)?;
        let mut options = RouteOptions::default();
        let mut rules = Vec::new();
        for r in raw.rules {
            options.rules.push(r.options.unwrap_or_default());
            let rule = Rule::try_from(RawRule {
                task: r.task,
                max_prompt_bytes: r.max_prompt_bytes,
                model: r.model,
                models: r.models,
                max_tokens: r.max_tokens,
            })
            .map_err(<serde_json::Error as serde::de::Error>::custom)?;
            rules.push(rule);
        }
        options.fallback = raw.fallback.options.unwrap_or_default();
        let cfg = RouterConfig {
            rules,
            fallback: Fallback {
                model: raw.fallback.model,
                max_tokens: raw.fallback.max_tokens,
            },
        };
        cfg.validate()?;
        Ok((cfg, options))
    }

    /// [`RouterConfig::load`] for [`RouterConfig::from_json_with_options`].
    pub fn load_with_options(path: &Path) -> Result<(Self, RouteOptions), ConfigError> {
        if std::fs::metadata(path)?.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge);
        }
        Self::from_json_with_options(&std::fs::read_to_string(path)?)
    }

    /// Check the rules: at least one rule, no blank task or model, no zero
    /// limits, no duplicate `(task, max_prompt_bytes)` pair, no model listed
    /// twice in one rule, and a non-blank fallback.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.rules.is_empty() {
            return Err(ConfigError::NoRules);
        }
        let mut seen = HashSet::new();
        for (index, r) in self.rules.iter().enumerate() {
            if blank(&r.task) {
                return Err(ConfigError::EmptyTask { index });
            }
            if r.models.is_empty() || r.models.iter().any(|m| blank(m)) {
                return Err(ConfigError::EmptyModel { index });
            }
            let mut names = HashSet::new();
            for m in &r.models {
                if !names.insert(m.as_str()) {
                    return Err(ConfigError::DuplicateModel {
                        index,
                        model: m.clone(),
                    });
                }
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
    /// with the smallest limit wins (ties go to the earlier rule); otherwise
    /// the fallback is used. Rules with an empty `models` list are skipped.
    ///
    /// ```
    /// use ollama_router::RouterConfig;
    /// let d = RouterConfig::default().route("code", "fn main() {}");
    /// assert_eq!(d.model, "qwen2.5-coder:7b");
    /// assert_eq!(d.matched_rule, Some(1));
    /// ```
    pub fn route(&self, task: &str, prompt: &str) -> Decision {
        let prompt_bytes = prompt.len();
        let best = self
            .rules
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.task == task && prompt_bytes <= r.max_prompt_bytes && !r.models.is_empty()
            })
            .min_by_key(|(i, r)| (r.max_prompt_bytes, *i));
        match best {
            Some((i, r)) => Decision {
                task: task.to_string(),
                prompt_bytes,
                model: r.model().to_string(),
                max_tokens: r.max_tokens,
                matched_rule: Some(i),
                candidates: r.models.clone(),
            },
            None => Decision {
                task: task.to_string(),
                prompt_bytes,
                model: self.fallback.model.clone(),
                max_tokens: self.fallback.max_tokens,
                matched_rule: None,
                candidates: vec![self.fallback.model.clone()],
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

    #[test]
    fn models_list_gives_a_candidate_chain_and_round_trips() {
        let c = RouterConfig::from_json(&cfg(
            r#"{"task":"t","max_prompt_bytes":9,"models":["a","b","c"],"max_tokens":1},
               {"task":"u","max_prompt_bytes":9,"model":"solo","max_tokens":1}"#,
        ))
        .unwrap();
        let d = c.route("t", "x");
        assert_eq!(d.model, "a");
        assert_eq!(d.candidates, ["a", "b", "c"]);
        assert_eq!(c.route("u", "x").candidates, ["solo"]);
        assert_eq!(c.route("none", "x").candidates, ["fb"]);
        let json = serde_json::to_string(&c).unwrap();
        assert!(json.contains(r#""models":["a","b","c"]"#), "{json}");
        assert!(json.contains(r#""model":"solo""#), "{json}");
        assert_eq!(RouterConfig::from_json(&json).unwrap(), c);
    }

    #[test]
    fn rejects_bad_model_lists() {
        let err = |rules: &str| RouterConfig::from_json(&cfg(rules)).unwrap_err();
        assert!(matches!(
            err(r#"{"task":"t","max_prompt_bytes":1,"models":[],"max_tokens":1}"#),
            ConfigError::EmptyModel { index: 0 }
        ));
        assert!(matches!(
            err(r#"{"task":"t","max_prompt_bytes":1,"models":["a"," "],"max_tokens":1}"#),
            ConfigError::EmptyModel { index: 0 }
        ));
        assert!(matches!(
            err(r#"{"task":"t","max_prompt_bytes":1,"models":["a","a"],"max_tokens":1}"#),
            ConfigError::DuplicateModel { index: 0, .. }
        ));
        for both_or_neither in [
            r#"{"task":"t","max_prompt_bytes":1,"model":"a","models":["b"],"max_tokens":1}"#,
            r#"{"task":"t","max_prompt_bytes":1,"max_tokens":1}"#,
        ] {
            assert!(matches!(err(both_or_neither), ConfigError::Parse(_)));
        }
        // A hand-built config with an empty chain is skipped, not a panic.
        let mut c = RouterConfig::default();
        c.rules[0].models.clear();
        assert_eq!(c.route("classify", "x").matched_rule, None);
    }
}
