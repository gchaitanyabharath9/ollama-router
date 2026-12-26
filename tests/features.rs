//! Mock-server tests for /api/chat, NDJSON streaming, /api/tags, the model
//! fallback chain and retry on connection refused. No real Ollama needed.

use ollama_router::{
    client::MAX_RETRIES, Client, Decision, Error, Message, RetryPolicy, RouterConfig,
};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// One scripted response: a list of (bytes, pause after writing them).
type Script = Vec<(Vec<u8>, Duration)>;

/// Serve `scripts.len()` connections in order. Returns the base URL and a
/// receiver of (request head, request body) per connection.
fn mock(scripts: Vec<Script>) -> (String, mpsc::Receiver<(String, String)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || serve(listener, scripts, tx));
    (url, rx)
}

fn serve(listener: TcpListener, scripts: Vec<Script>, tx: mpsc::Sender<(String, String)>) {
    for script in scripts {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let req = read_request(&stream);
        let _ = tx.send(req);
        for (bytes, pause) in script {
            let _ = stream.write_all(&bytes);
            let _ = stream.flush();
            thread::sleep(pause);
        }
    }
}

fn read_request(stream: &TcpStream) -> (String, String) {
    let mut r = BufReader::new(stream);
    let mut head = String::new();
    let mut len = 0usize;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            len = v.trim().parse().unwrap();
        }
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).unwrap();
    (head, String::from_utf8(body).unwrap())
}

fn json(status: &str, body: &str) -> Script {
    vec![(
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes(),
        Duration::ZERO,
    )]
}

/// A chunked NDJSON response. Each element of `pieces` becomes one HTTP chunk
/// written separately, with `pause` after it, so pieces arrive in separate reads.
fn chunked(pieces: &[&str], pause: Duration) -> Script {
    let mut s: Script = vec![(
        b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\n\r\n"
            .to_vec(),
        Duration::ZERO,
    )];
    for p in pieces {
        s.push((format!("{:x}\r\n{p}\r\n", p.len()).into_bytes(), pause));
    }
    s.push((b"0\r\n\r\n".to_vec(), Duration::ZERO));
    s
}

fn client(url: &str) -> Client {
    Client::new(url)
        .unwrap()
        .with_timeouts(Duration::from_secs(5), Duration::from_secs(5))
}

fn chain(models: &[&str]) -> Decision {
    let mut d = RouterConfig::default().route("chat", "hi");
    d.model = models[0].to_string();
    d.candidates = models.iter().map(|m| m.to_string()).collect();
    d
}

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ollama-router"))
}

// ---------------------------------------------------------------- options

const OPTIONS_CONFIG: &str = r#"{
  "rules": [{"task":"t","max_prompt_bytes":99,"model":"m","max_tokens":8,
             "options":{"temperature":0.2,"num_ctx":4096,"num_predict":999,"stop":["END"]}}],
  "fallback": {"model":"fb","max_tokens":5,"options":{"seed":7}}
}"#;

#[test]
fn route_options_are_sent_in_the_request_body() {
    let path = std::env::temp_dir().join(format!("orr-options-{}.json", std::process::id()));
    std::fs::write(&path, OPTIONS_CONFIG).unwrap();
    for (task, extra, expected) in [
        (
            "t",
            None,
            r#"{"temperature":0.2,"num_ctx":4096,"num_predict":8,"stop":["END"]}"#,
        ),
        (
            "t",
            Some("--chat"),
            r#"{"temperature":0.2,"num_ctx":4096,"num_predict":8,"stop":["END"]}"#,
        ),
        ("other", None, r#"{"seed":7,"num_predict":5}"#),
    ] {
        let reply = r#"{"response":"ok","message":{"content":"ok"},"done":true}"#;
        let (url, rx) = mock(vec![json("200 OK", reply)]);
        let out = bin()
            .args(["run", task, "hi", "--no-model-check", "--base-url", &url])
            .args(extra)
            .arg("--config")
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let (_, body) = rx.recv().unwrap();
        let body: serde_json::Value = serde_json::from_str(&body).unwrap();
        let expected: serde_json::Value = serde_json::from_str(expected).unwrap();
        assert_eq!(body["options"], expected);
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn options_must_be_an_object_and_other_checks_still_apply() {
    for bad in [
        OPTIONS_CONFIG.replace(r#"{"seed":7}"#, "3"),
        OPTIONS_CONFIG.replace(r#""max_tokens":8,"#, r#""max_tokens":8,"extra":1,"#),
        OPTIONS_CONFIG.replace(r#""model":"m","#, ""),
        OPTIONS_CONFIG.replace(r#""max_tokens":8,"#, r#""max_tokens":0,"#),
    ] {
        assert!(RouterConfig::from_json_with_options(&bad).is_err(), "{bad}");
    }
    assert!(RouterConfig::from_json(OPTIONS_CONFIG).is_err());
}

// ---------------------------------------------------------------- local only

fn cloud_config(name: &str, models: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("orr-{name}-{}.json", std::process::id()));
    std::fs::write(
        &path,
        format!(
            r#"{{"rules":[{{"task":"t","max_prompt_bytes":99,"models":{models},"max_tokens":8}}],
                "fallback":{{"model":"fb","max_tokens":8}}}}"#
        ),
    )
    .unwrap();
    path
}

#[test]
fn local_only_skips_cloud_models_listed_by_api_tags() {
    let tags = r#"{"models":[{"name":"big:cloud"},{"name":"huge:70b-cloud"},{"name":"small:1b"}]}"#;
    let (url, rx) = mock(vec![
        json("200 OK", tags),
        json("200 OK", r#"{"response":"ok","done":true}"#),
    ]);
    let cfg = cloud_config("local", r#"["big:cloud","huge:70b-cloud","small:1b"]"#);
    let out = bin()
        .args(["run", "t", "hi", "--local-only", "--base-url", &url])
        .arg("--config")
        .arg(&cfg)
        .output()
        .unwrap();
    std::fs::remove_file(&cfg).unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("leaving out remote model big:cloud"));
    assert!(stderr.contains("leaving out remote model huge:70b-cloud"));
    rx.recv().unwrap(); // /api/tags
    let (_, body) = rx.recv().unwrap();
    assert!(body.contains(r#""model":"small:1b""#), "{body}");
}

#[test]
fn local_only_fails_without_a_call_when_every_model_is_remote() {
    let cfg = cloud_config("cloudonly", r#"["big:cloud"]"#);
    let out = bin()
        .args(["run", "t", "hi", "--local-only", "--no-model-check"])
        .args(["--base-url", "http://127.0.0.1:1", "--config"])
        .arg(&cfg)
        .output()
        .unwrap();
    std::fs::remove_file(&cfg).unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no local model in the chain"));
}

// ---------------------------------------------------------------- chat

#[test]
fn chat_sends_messages_array_and_returns_assistant_message() {
    let (url, rx) = mock(vec![json(
        "200 OK",
        r#"{"model":"llama3.2:3b","message":{"role":"assistant","content":"Hello there"},"done":true}"#,
    )]);
    let d = RouterConfig::default().route("chat", "hi");
    let msgs = [Message::system("be brief"), Message::user("hi")];
    let reply = client(&url).chat(&d, &msgs).unwrap();
    assert_eq!(reply, Message::assistant("Hello there"));

    let (head, body) = rx.recv().unwrap();
    assert!(head.starts_with("POST /api/chat HTTP/1.1\r\n"), "{head}");
    let sent: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(sent["model"], "llama3.2:3b");
    assert_eq!(sent["stream"], false);
    assert_eq!(sent["messages"][0]["role"], "system");
    assert_eq!(sent["messages"][1]["content"], "hi");
    assert_eq!(sent["options"]["num_predict"], 1024);
}

#[test]
fn chat_rejects_bad_shapes() {
    for body in [
        r#"{"done":true}"#,
        r#"{"message":{"role":"assistant"}}"#,
        r#"{"message":{"content":7}}"#,
    ] {
        let (url, _rx) = mock(vec![json("200 OK", body)]);
        let err = client(&url).chat(&chain(&["m"]), &[]).unwrap_err();
        assert!(matches!(err, Error::MalformedJson(_)), "{body} -> {err}");
    }
}

// ---------------------------------------------------------------- streaming

#[test]
fn generate_stream_handles_lines_split_across_chunks_and_reads() {
    // Lines are cut mid-JSON and mid-UTF-8 character ("é" is 0xC3 0xA9).
    let full = "{\"response\":\"Bonjour \",\"done\":false}\n{\"response\":\"caf\u{e9}\",\"done\":false}\n{\"response\":\"\",\"done\":true}\n";
    let bytes = full.as_bytes();
    let cut1 = 7;
    let cut2 = full.find('\u{e9}').unwrap() + 1; // inside the 2-byte "é"
    let raw_pieces = [&bytes[..cut1], &bytes[cut1..cut2], &bytes[cut2..]];
    // Build chunked framing on raw bytes (the pieces are not valid UTF-8 alone).
    let mut script: Script = vec![(
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec(),
        Duration::ZERO,
    )];
    for p in raw_pieces {
        let mut c = format!("{:x}\r\n", p.len()).into_bytes();
        c.extend_from_slice(p);
        c.extend_from_slice(b"\r\n");
        script.push((c, Duration::from_millis(30)));
    }
    script.push((b"0\r\n\r\n".to_vec(), Duration::ZERO));
    let (url, rx) = mock(vec![script]);

    let mut tokens = Vec::new();
    let text = client(&url)
        .generate_stream(&chain(&["m"]), "hi", |t| tokens.push(t.to_string()))
        .unwrap();
    assert_eq!(text, "Bonjour caf\u{e9}");
    assert_eq!(tokens, ["Bonjour ", "caf\u{e9}"]);
    let (_, body) = rx.recv().unwrap();
    assert!(body.contains(r#""stream":true"#), "{body}");
}

#[test]
fn stream_tokens_arrive_before_the_response_ends() {
    // The server sends one token, then waits for the client's callback to
    // signal before sending the rest. A client that buffered the whole body
    // would never signal, and the server would give up after 3 s.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (seen_tx, seen_rx) = mpsc::channel::<()>();
    let server = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        read_request(&s);
        let first = "{\"response\":\"one\",\"done\":false}\n";
        write!(
            s,
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{first}\r\n",
            first.len()
        )
        .unwrap();
        s.flush().unwrap();
        let incremental = seen_rx.recv_timeout(Duration::from_secs(3)).is_ok();
        let last = "{\"response\":\" two\",\"done\":true}\n";
        let _ = write!(s, "{:x}\r\n{last}\r\n0\r\n\r\n", last.len());
        incremental
    });
    let text = client(&url)
        .generate_stream(&chain(&["m"]), "x", |t| {
            if t == "one" {
                let _ = seen_tx.send(());
            }
        })
        .unwrap();
    assert_eq!(text, "one two");
    assert!(
        server.join().unwrap(),
        "first token was not delivered early"
    );
}

#[test]
fn chat_stream_joins_message_pieces() {
    let (url, _rx) = mock(vec![chunked(
        &[
            "{\"message\":{\"role\":\"assistant\",\"content\":\"He\"},\"done\":false}\n{\"mess",
            "age\":{\"role\":\"assistant\",\"content\":\"llo\"},\"done\":false}\n",
            "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"eval_count\":2}",
        ],
        Duration::from_millis(10),
    )]);
    let mut n = 0;
    let reply = client(&url)
        .chat_stream(&chain(&["m"]), &[Message::user("hi")], |_| n += 1)
        .unwrap();
    assert_eq!(reply, Message::assistant("Hello"));
    assert_eq!(n, 2);
}

#[test]
fn stream_errors_are_reported() {
    // Mid-stream {"error":...}
    let (url, _rx) = mock(vec![chunked(
        &["{\"response\":\"a\",\"done\":false}\n{\"error\":\"out of memory\"}\n"],
        Duration::ZERO,
    )]);
    let err = client(&url)
        .generate_stream(&chain(&["m"]), "x", |_| {})
        .unwrap_err();
    assert!(
        matches!(&err, Error::Stream(m) if m == "out of memory"),
        "{err}"
    );

    // Stream ends without done:true.
    let (url, _rx) = mock(vec![chunked(
        &["{\"response\":\"a\",\"done\":false}\n"],
        Duration::ZERO,
    )]);
    let err = client(&url)
        .generate_stream(&chain(&["m"]), "x", |_| {})
        .unwrap_err();
    assert!(matches!(err, Error::Protocol(_)), "{err}");

    // Garbage line.
    let (url, _rx) = mock(vec![chunked(&["not json\n"], Duration::ZERO)]);
    let err = client(&url)
        .generate_stream(&chain(&["m"]), "x", |_| {})
        .unwrap_err();
    assert!(matches!(err, Error::MalformedJson(_)), "{err}");

    // Non-200 before the stream starts.
    let (url, _rx) = mock(vec![json(
        "404 Not Found",
        r#"{"error":"model 'm' not found"}"#,
    )]);
    let err = client(&url)
        .chat_stream(&chain(&["m"]), &[Message::user("x")], |_| {})
        .unwrap_err();
    assert!(
        matches!(&err, Error::Status { status: 404, message } if message.contains("not found")),
        "{err}"
    );
}

// ---------------------------------------------------------------- tags and fallback

const TAGS: &str = r#"{"models":[
  {"name":"llama3.2:latest","model":"llama3.2:latest","size":1},
  {"name":"qwen2.5:1.5b","model":"qwen2.5:1.5b","size":2}]}"#;

#[test]
fn list_models_reads_api_tags() {
    let (url, rx) = mock(vec![json("200 OK", TAGS)]);
    let models = client(&url).list_models().unwrap();
    assert_eq!(models, ["llama3.2:latest", "qwen2.5:1.5b"]);
    let (head, body) = rx.recv().unwrap();
    assert!(head.starts_with("GET /api/tags HTTP/1.1\r\n"), "{head}");
    assert!(!head.to_ascii_lowercase().contains("content-length"));
    assert!(body.is_empty());

    for bad in [r#"{}"#, r#"{"models":[{"size":1}]}"#, r#"{"models":{}}"#] {
        let (url, _rx) = mock(vec![json("200 OK", bad)]);
        assert!(matches!(
            client(&url).list_models().unwrap_err(),
            Error::MalformedJson(_)
        ));
    }
}

#[test]
fn select_installed_walks_the_chain() {
    // Primary installed: kept.
    let (url, _rx) = mock(vec![json("200 OK", TAGS)]);
    let d = client(&url)
        .select_installed(&chain(&["qwen2.5:1.5b", "llama3.2"]))
        .unwrap();
    assert_eq!(d.model, "qwen2.5:1.5b");

    // Primary missing: first installed fallback, untagged name matches :latest.
    let (url, _rx) = mock(vec![json("200 OK", TAGS)]);
    let d = client(&url)
        .select_installed(&chain(&["missing:7b", "also-missing", "llama3.2"]))
        .unwrap();
    assert_eq!(d.model, "llama3.2");
    assert_eq!(d.candidates.len(), 3, "chain is kept");

    // None installed.
    let (url, _rx) = mock(vec![json("200 OK", TAGS)]);
    let err = client(&url)
        .select_installed(&chain(&["a:1b", "b:2b"]))
        .unwrap_err();
    match err {
        Error::ModelNotInstalled { tried } => assert_eq!(tried, ["a:1b", "b:2b"]),
        e => panic!("unexpected error: {e}"),
    }
}

#[test]
fn cli_run_falls_back_and_streams() {
    let dir = std::env::temp_dir().join(format!("orr-feat-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("chain.json");
    std::fs::write(
        &cfg,
        r#"{"rules":[{"task":"chat","max_prompt_bytes":100,
                      "models":["missing:7b","qwen2.5:1.5b"],"max_tokens":32}],
            "fallback":{"model":"llama3.1:8b","max_tokens":64}}"#,
    )
    .unwrap();
    let (url, rx) = mock(vec![
        json("200 OK", TAGS),
        chunked(
            &[
                "{\"message\":{\"role\":\"assistant\",\"content\":\"Hi\"},\"done\":false}\n",
                "{\"message\":{\"role\":\"assistant\",\"content\":\" you\"},\"done\":true}\n",
            ],
            Duration::from_millis(10),
        ),
    ]);
    let out = bin()
        .args([
            "run",
            "chat",
            "hello",
            "--chat",
            "--stream",
            "--base-url",
            &url,
        ])
        .arg("--config")
        .arg(&cfg)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "Hi you\n");
    assert!(
        stderr.contains("missing:7b is not installed; falling back to qwen2.5:1.5b"),
        "{stderr}"
    );
    let (tags_head, _) = rx.recv().unwrap();
    assert!(tags_head.starts_with("GET /api/tags "));
    let (chat_head, body) = rx.recv().unwrap();
    assert!(chat_head.starts_with("POST /api/chat "));
    let sent: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(sent["model"], "qwen2.5:1.5b");
    assert_eq!(sent["stream"], true);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn cli_run_with_no_installed_model_exits_1() {
    let (url, _rx) = mock(vec![json("200 OK", r#"{"models":[]}"#)]);
    let out = bin()
        .args(["run", "code", "x", "--base-url", &url])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("ollama pull"));
    let out = bin()
        .args(["run", "code", "x", "--retries", "11"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "retries above the cap");
}

// ---------------------------------------------------------------- retry

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
fn retry_limit_is_respected_on_connection_refused() {
    let url = format!("http://127.0.0.1:{}", free_port());
    let policy = RetryPolicy::new(3, Duration::from_millis(40), Duration::from_millis(80));
    let c = client(&url).with_retry(policy);
    let start = Instant::now();
    let err = c.list_models().unwrap_err();
    let took = start.elapsed();
    assert!(matches!(err, Error::OllamaNotRunning { .. }), "{err}");
    // 40 + 80 + 80 ms of backoff. (The exact attempt count is checked in a
    // unit test; refused connects take about 2 s each on Windows, so only a
    // loose upper bound is asserted here.)
    assert!(took >= Duration::from_millis(200), "{took:?}");
    assert!(took < Duration::from_secs(30), "{took:?}");

    // The cap applies to anything passed in.
    let c = client(&url).with_retry(RetryPolicy {
        max_retries: u32::MAX,
        initial_backoff: Duration::ZERO,
        max_backoff: Duration::ZERO,
    });
    assert_eq!(c.retry.max_retries, MAX_RETRIES);
}

#[test]
fn retry_succeeds_once_the_server_comes_up() {
    let port = free_port();
    let url = format!("http://127.0.0.1:{port}");
    let server = thread::spawn(move || {
        thread::sleep(Duration::from_millis(150));
        let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
        let (tx, _rx) = mpsc::channel();
        serve(listener, vec![json("200 OK", TAGS)], tx);
    });
    let c = client(&url).with_retry(RetryPolicy::new(
        8,
        Duration::from_millis(50),
        Duration::from_millis(200),
    ));
    assert_eq!(c.list_models().unwrap().len(), 2);
    server.join().unwrap();

    // Without retries the same situation fails at once.
    let url = format!("http://127.0.0.1:{}", free_port());
    assert!(matches!(
        client(&url).list_models().unwrap_err(),
        Error::OllamaNotRunning { .. }
    ));
}
