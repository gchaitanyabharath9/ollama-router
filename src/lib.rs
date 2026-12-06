pub fn route_local(prompt: &str) -> &str { if prompt.len() < 160 { "qwen2.5-coder:7b" } else { "llama3.2:3b" } }
#[cfg(test)] mod tests { use super::*; #[test] fn t() { assert_eq!(route_local("hi"), "qwen2.5-coder:7b"); } }
