//! HTTP tests against an in-process mock server on 127.0.0.1:0. No real Ollama needed.

use ollama_rust_router::{Client, Error, Phase, RouterConfig};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// What the mock server does after reading the request.
enum Reply {
    Raw(Vec<u8>),
    /// Send a header, then sleep before sending anything else.
    Stall(Duration),
}

/// Start a one-shot server. Returns the base URL and a receiver for (request head, body).
fn mock(reply: Reply) -> (String, mpsc::Receiver<(String, String)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let (head, body) = read_request(&stream);
        let _ = tx.send((head, body));
        let mut stream = stream;
        match reply {
            Reply::Raw(bytes) => {
                let _ = stream.write_all(&bytes);
            }
            Reply::Stall(d) => {
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\n");
                thread::sleep(d);
            }
        }
    });
    (url, rx)
}

fn read_request(stream: &TcpStream) -> (String, String) {
    let mut r = BufReader::new(stream);
    let mut head = String::new();
    let mut len = 0usize;
    loop {
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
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

fn http(status: &str, body: &str) -> Reply {
    Reply::Raw(
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes(),
    )
}

fn client(url: &str) -> Client {
    Client::new(url)
        .unwrap()
        .with_timeouts(Duration::from_secs(5), Duration::from_secs(5))
}

#[test]
fn success_sends_routed_model_and_returns_response_text() {
    let (url, rx) = mock(http(
        "200 OK",
        r#"{"model":"qwen2.5:1.5b","response":"not spam","done":true}"#,
    ));
    let decision = RouterConfig::default().route("classify", "is \"this\" spam?");
    let text = client(&url)
        .generate(&decision, "is \"this\" spam?")
        .unwrap();
    assert_eq!(text, "not spam");

    let (head, body) = rx.recv().unwrap();
    assert!(
        head.starts_with("POST /api/generate HTTP/1.1\r\n"),
        "{head}"
    );
    let sent: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(sent["model"], "qwen2.5:1.5b");
    assert_eq!(sent["prompt"], "is \"this\" spam?");
    assert_eq!(sent["stream"], false);
    assert_eq!(sent["options"]["num_predict"], 256);
}

#[test]
fn chunked_success_is_decoded() {
    let body = r#"{"response":"hi there","done":true}"#;
    let (a, b) = body.split_at(10);
    let raw = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{a}\r\n{:x}\r\n{b}\r\n0\r\n\r\n",
        a.len(),
        b.len()
    );
    let (url, _rx) = mock(Reply::Raw(raw.into_bytes()));
    let d = RouterConfig::default().route("chat", "hello");
    assert_eq!(client(&url).generate(&d, "hello").unwrap(), "hi there");
}

#[test]
fn http_500_is_a_status_error_with_ollama_message() {
    let (url, _rx) = mock(http(
        "500 Internal Server Error",
        r#"{"error":"model 'qwen2.5:1.5b' not found"}"#,
    ));
    let d = RouterConfig::default().route("classify", "x");
    match client(&url).generate(&d, "x").unwrap_err() {
        Error::Status { status, message } => {
            assert_eq!(status, 500);
            assert_eq!(message, "model 'qwen2.5:1.5b' not found");
        }
        e => panic!("unexpected error: {e}"),
    }
}

#[test]
fn malformed_json_bodies_are_reported() {
    for body in ["{not json", r#"{"done":true}"#, r#"{"response":42}"#, ""] {
        let (url, _rx) = mock(http("200 OK", body));
        let d = RouterConfig::default().route("classify", "x");
        let err = client(&url).generate(&d, "x").unwrap_err();
        assert!(matches!(err, Error::MalformedJson(_)), "{body:?} -> {err}");
    }
}

#[test]
fn slow_server_hits_the_read_timeout() {
    let (url, _rx) = mock(Reply::Stall(Duration::from_secs(5)));
    let c = Client::new(&url)
        .unwrap()
        .with_timeouts(Duration::from_secs(2), Duration::from_millis(300));
    let d = RouterConfig::default().route("classify", "x");
    let start = Instant::now();
    let err = c.generate(&d, "x").unwrap_err();
    assert!(
        matches!(
            err,
            Error::Timeout {
                phase: Phase::Response,
                ..
            }
        ),
        "{err}"
    );
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn connection_refused_means_ollama_not_running() {
    // Bind to get a free port, then close it so nothing is listening.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("http://127.0.0.1:{port}");
    let d = RouterConfig::default().route("classify", "x");
    let err = client(&url).generate(&d, "x").unwrap_err();
    assert!(matches!(err, Error::OllamaNotRunning { .. }), "{err}");
    assert!(err.to_string().contains("not running"));
}

#[test]
fn https_base_url_is_rejected_before_any_network_use() {
    let err = Client::new("https://127.0.0.1:11434").unwrap_err();
    assert!(matches!(err, Error::UnsupportedScheme(_)));
    assert!(err.to_string().contains("only plain http://"));
}
