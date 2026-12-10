//! Runs the built binary. Only `route` and error paths; no network except a refused local port.

use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ollama-rust-router"))
}

#[test]
fn route_prints_decision_json() {
    let out = bin()
        .args(["route", "code", "fn main() {}"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["model"], "qwen2.5-coder:7b");
    assert_eq!(v["max_tokens"], 2048);
    assert_eq!(v["prompt_bytes"], 12);
    assert_eq!(v["matched_rule"], 1);
}

#[test]
fn bad_config_and_bad_usage_exit_2() {
    let dir = std::env::temp_dir().join(format!("orr-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("dup.json");
    std::fs::write(
        &cfg,
        r#"{"rules":[{"task":"t","max_prompt_bytes":5,"model":"a","max_tokens":1},
                     {"task":"t","max_prompt_bytes":5,"model":"b","max_tokens":1}],
            "fallback":{"model":"f","max_tokens":1}}"#,
    )
    .unwrap();
    let out = bin()
        .args(["route", "t", "x", "--config"])
        .arg(&cfg)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("duplicate"));

    let out = bin().args(["route", "only-two"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let out = bin()
        .args(["run", "t", "x", "--base-url", "https://127.0.0.1:11434"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("only plain http://"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn run_against_closed_port_reports_not_running() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let out = bin()
        .args(["run", "chat", "hi", "--base-url"])
        .arg(format!("http://127.0.0.1:{port}"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not running"));
}

#[test]
fn shipped_example_config_is_valid() {
    let cfg =
        ollama_rust_router::RouterConfig::from_json(include_str!("../rules.example.json")).unwrap();
    assert_eq!(cfg.route("classify", "short").model, "qwen2.5:0.5b");
    assert_eq!(cfg.route("summarize", "x").model, "llama3.1:8b");
}
