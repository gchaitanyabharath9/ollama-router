//! Minimal blocking HTTP/1.1 client for Ollama's `/api/generate`, `/api/chat`
//! and `/api/tags`.
//!
//! Plain `http://` only (no TLS). One request per connection (`Connection: close`).
//! Response bodies may use `Content-Length` or `Transfer-Encoding: chunked`.
//! Streaming responses (`"stream": true`) are read incrementally and parsed
//! with [`NdjsonParser`].

use crate::config::Decision;
use crate::ndjson::NdjsonParser;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// Ollama's default local address.
pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434";
/// Default time allowed for the TCP connect.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Default overall time allowed for sending a request and reading the whole response.
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(120);
/// Largest response body accepted (streamed or not).
pub const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Upper bound for [`RetryPolicy::max_retries`].
pub const MAX_RETRIES: u32 = 10;
/// Largest status line + headers accepted.
const MAX_HEAD_BYTES: usize = 64 * 1024;
/// How much of a non-200 body is kept in the error.
const ERROR_BODY_PREVIEW: usize = 512;
/// Read size for body pieces.
const PIECE: usize = 8 * 1024;

/// Which part of a call timed out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Opening the TCP connection.
    Connect,
    /// Sending the request or reading the response.
    Response,
}

impl std::fmt::Display for Phase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Phase::Connect => "connecting",
            Phase::Response => "waiting for the response",
        })
    }
}

/// Everything that can go wrong talking to Ollama.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The base URL is not `http://` (for example `https://`).
    #[error("unsupported URL scheme in {0:?}: only plain http:// is supported (no TLS)")]
    UnsupportedScheme(String),
    /// The base URL is malformed or has a path, query or user info.
    #[error("invalid base URL {url:?}: {reason}")]
    InvalidBaseUrl {
        /// The URL as given.
        url: String,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// The host name did not resolve.
    #[error("cannot resolve {host:?}: {source}")]
    Resolve {
        /// The host name.
        host: String,
        /// The resolver error.
        source: io::Error,
    },
    /// Connection refused (after any retries).
    #[error("Ollama is not running at {addr} (connection refused); start it with `ollama serve`")]
    OllamaNotRunning {
        /// `host:port` as written in the base URL.
        addr: String,
    },
    /// The connect timeout or the overall response deadline passed.
    #[error("timed out after {after:?} while {phase}")]
    Timeout {
        /// Which part timed out.
        phase: Phase,
        /// The configured limit.
        after: Duration,
    },
    /// Any other connect failure.
    #[error("cannot connect to {addr}: {source}")]
    Connect {
        /// `host:port` as written in the base URL.
        addr: String,
        /// The socket error.
        source: io::Error,
    },
    /// I/O failure after connecting.
    #[error("I/O error talking to Ollama: {0}")]
    Io(io::Error),
    /// A non-200 HTTP status.
    #[error("Ollama returned HTTP {status}: {message}")]
    Status {
        /// HTTP status code.
        status: u16,
        /// Ollama's `error` text, or the start of the body.
        message: String,
    },
    /// Ollama sent an `{"error": ...}` object in the middle of a stream.
    #[error("Ollama reported an error mid-stream: {0}")]
    Stream(String),
    /// The body was not the JSON shape Ollama documents.
    #[error("malformed JSON from Ollama: {0}")]
    MalformedJson(String),
    /// The HTTP framing was wrong (bad status line, missing length, ...).
    #[error("unexpected HTTP response: {0}")]
    Protocol(&'static str),
    /// The body was larger than [`MAX_BODY_BYTES`].
    #[error("response body exceeds {MAX_BODY_BYTES} bytes")]
    ResponseTooLarge,
    /// None of the decision's candidate models is installed.
    #[error("none of the candidate models is installed: {}; pull one with `ollama pull <model>`", .tried.join(", "))]
    ModelNotInstalled {
        /// The candidates, in the order they were checked.
        tried: Vec<String>,
    },
}

/// A parsed `http://host[:port]` base URL.
///
/// ```
/// use ollama_router::BaseUrl;
/// let u = BaseUrl::parse("http://127.0.0.1:11434").unwrap();
/// assert_eq!((u.host.as_str(), u.port), ("127.0.0.1", 11434));
/// assert!(BaseUrl::parse("https://127.0.0.1:11434").is_err());
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseUrl {
    /// `host:port` as written (used for the Host header and for resolving).
    pub authority: String,
    /// Host name or IP address (IPv6 without brackets).
    pub host: String,
    /// Port; 80 when not written.
    pub port: u16,
}

impl BaseUrl {
    /// Parse `http://host[:port]` (an optional trailing `/` is allowed).
    pub fn parse(url: &str) -> Result<Self, Error> {
        let invalid = |reason| Error::InvalidBaseUrl {
            url: url.to_string(),
            reason,
        };
        let Some((scheme, rest)) = url.split_once("://") else {
            return Err(invalid("expected http://host[:port]"));
        };
        if !scheme.eq_ignore_ascii_case("http") {
            return Err(Error::UnsupportedScheme(url.to_string()));
        }
        let authority = rest.strip_suffix('/').unwrap_or(rest);
        if authority.is_empty() {
            return Err(invalid("missing host"));
        }
        if authority.contains(['/', '?', '#']) {
            return Err(invalid("paths, queries and fragments are not supported"));
        }
        if authority.contains('@') {
            return Err(invalid("user info is not supported"));
        }
        if authority
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(invalid("whitespace or control characters"));
        }
        let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
            let (h, tail) = v6
                .split_once(']')
                .ok_or_else(|| invalid("unclosed [ in IPv6 host"))?;
            match tail {
                "" => (h, None),
                t => match t.strip_prefix(':') {
                    Some(p) => (h, Some(p)),
                    None => return Err(invalid("junk after IPv6 host")),
                },
            }
        } else {
            match authority.rsplit_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (authority, None),
            }
        };
        if host.is_empty() {
            return Err(invalid("missing host"));
        }
        let port = match port {
            None => 80,
            Some(p) => match p.parse::<u16>() {
                Ok(n) if n != 0 && p.bytes().all(|b| b.is_ascii_digit()) => n,
                _ => return Err(invalid("port must be 1-65535")),
            },
        };
        Ok(BaseUrl {
            authority: authority.to_string(),
            host: host.to_string(),
            port,
        })
    }
}

/// One chat message for `/api/chat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    /// `system`, `user` or `assistant`.
    pub role: String,
    /// Message text.
    pub content: String,
}

impl Message {
    /// A message with any role.
    pub fn new(role: &str, content: &str) -> Self {
        Message {
            role: role.to_string(),
            content: content.to_string(),
        }
    }
    /// A `system` message.
    pub fn system(content: &str) -> Self {
        Self::new("system", content)
    }
    /// A `user` message.
    pub fn user(content: &str) -> Self {
        Self::new("user", content)
    }
    /// An `assistant` message.
    pub fn assistant(content: &str) -> Self {
        Self::new("assistant", content)
    }
}

/// Bounded retry with exponential backoff, used only when the connection is
/// refused (the request was never sent, so retrying cannot repeat work).
///
/// ```
/// use ollama_router::RetryPolicy;
/// use std::time::Duration;
/// let p = RetryPolicy::new(3, Duration::from_millis(100), Duration::from_millis(250));
/// assert_eq!(p.delay(0), Duration::from_millis(100));
/// assert_eq!(p.delay(1), Duration::from_millis(200));
/// assert_eq!(p.delay(2), Duration::from_millis(250)); // capped
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Extra attempts after the first (at most [`MAX_RETRIES`]).
    pub max_retries: u32,
    /// Delay before the first retry; doubled for each further retry.
    pub initial_backoff: Duration,
    /// Upper bound for any single delay.
    pub max_backoff: Duration,
}

impl RetryPolicy {
    /// No retries (the library default).
    pub const NONE: RetryPolicy = RetryPolicy {
        max_retries: 0,
        initial_backoff: Duration::ZERO,
        max_backoff: Duration::ZERO,
    };

    /// A policy; `max_retries` is clamped to [`MAX_RETRIES`].
    pub fn new(max_retries: u32, initial_backoff: Duration, max_backoff: Duration) -> Self {
        RetryPolicy {
            max_retries: max_retries.min(MAX_RETRIES),
            initial_backoff,
            max_backoff,
        }
    }

    /// Delay before retry number `retry` (0-based).
    pub fn delay(&self, retry: u32) -> Duration {
        let factor = 1u32.checked_shl(retry.min(31)).unwrap_or(u32::MAX);
        self.initial_backoff
            .checked_mul(factor)
            .unwrap_or(self.max_backoff)
            .min(self.max_backoff)
    }
}

/// True when two Ollama model names refer to the same model. A name without
/// a tag means `:latest`; surrounding whitespace is ignored.
///
/// ```
/// use ollama_router::model_names_match;
/// assert!(model_names_match("llama3.2", "llama3.2:latest"));
/// assert!(!model_names_match("llama3.2:3b", "llama3.2:1b"));
/// ```
pub fn model_names_match(a: &str, b: &str) -> bool {
    normalize_model(a) == normalize_model(b)
}

fn normalize_model(name: &str) -> String {
    let name = name.trim();
    let last = name.rsplit('/').next().unwrap_or(name);
    if last.contains(':') {
        name.to_string()
    } else {
        format!("{name}:latest")
    }
}

/// Blocking Ollama client.
#[derive(Debug, Clone)]
pub struct Client {
    base: BaseUrl,
    /// Time allowed for the TCP connect.
    pub connect_timeout: Duration,
    /// Overall budget for sending the request and reading the whole response.
    pub read_timeout: Duration,
    /// Retries on connection refused; [`RetryPolicy::NONE`] by default.
    pub retry: RetryPolicy,
    options: serde_json::Map<String, Value>,
}

impl Client {
    /// A client for `base_url` (`http://host[:port]`) with default timeouts
    /// and no retries. No network use happens here.
    ///
    /// ```
    /// use ollama_router::Client;
    /// let c = Client::new("http://127.0.0.1:11434").unwrap();
    /// assert_eq!(c.base_url().port, 11434);
    /// ```
    pub fn new(base_url: &str) -> Result<Self, Error> {
        Ok(Client {
            base: BaseUrl::parse(base_url)?,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            read_timeout: DEFAULT_READ_TIMEOUT,
            retry: RetryPolicy::NONE,
            options: serde_json::Map::new(),
        })
    }

    /// Set the connect timeout and the overall response deadline.
    pub fn with_timeouts(mut self, connect: Duration, read: Duration) -> Self {
        self.connect_timeout = connect;
        self.read_timeout = read;
        self
    }

    /// Set the retry policy for connection refused (`max_retries` is clamped
    /// to [`MAX_RETRIES`]).
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.retry = RetryPolicy::new(
            policy.max_retries,
            policy.initial_backoff,
            policy.max_backoff,
        );
        self
    }

    /// Extra Ollama `options` (for example `temperature`, `num_ctx`), sent as
    /// they are with every generate and chat request. `num_predict` is always
    /// taken from [`Decision::max_tokens`].
    pub fn with_options(mut self, options: serde_json::Map<String, Value>) -> Self {
        self.options = options;
        self
    }

    /// The parsed base URL.
    pub fn base_url(&self) -> &BaseUrl {
        &self.base
    }

    /// POST `{base}/api/generate` with `stream:false` and return the `response` text.
    ///
    /// ```
    /// # use std::io::{Read, Write};
    /// # let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    /// # let url = format!("http://{}", listener.local_addr().unwrap());
    /// # std::thread::spawn(move || {
    /// #     let (mut s, _) = listener.accept().unwrap();
    /// #     let mut buf = [0u8; 4096];
    /// #     let _ = s.read(&mut buf);
    /// #     let body = r#"{"response":"hi","done":true}"#;
    /// #     write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    /// #     // Drain the rest of the request before closing, so the socket is not reset.
    /// #     let _ = std::io::copy(&mut s, &mut std::io::sink());
    /// # });
    /// use ollama_router::{Client, RouterConfig};
    /// // `url` points at a local server (a stand-in for Ollama in this example).
    /// let decision = RouterConfig::default().route("chat", "say hi");
    /// let text = Client::new(&url)?.generate(&decision, "say hi")?;
    /// assert_eq!(text, "hi");
    /// # Ok::<(), ollama_router::Error>(())
    /// ```
    pub fn generate(&self, decision: &Decision, prompt: &str) -> Result<String, Error> {
        let body = generate_body(decision, prompt, false, &self.options);
        let value = self.call_json("POST", "/api/generate", Some(&body))?;
        match value.get("response") {
            Some(Value::String(s)) => Ok(s.clone()),
            Some(_) => Err(Error::MalformedJson(
                "\"response\" is not a string".to_string(),
            )),
            None => Err(Error::MalformedJson(
                "missing \"response\" field".to_string(),
            )),
        }
    }

    /// POST `{base}/api/generate` with `stream:true`. `on_token` is called with
    /// each non-empty `response` piece as it arrives; the full text is returned.
    pub fn generate_stream<F: FnMut(&str)>(
        &self,
        decision: &Decision,
        prompt: &str,
        mut on_token: F,
    ) -> Result<String, Error> {
        let body = generate_body(decision, prompt, true, &self.options);
        let mut text = String::new();
        self.call_stream("/api/generate", &body, |obj| {
            match obj.get("response") {
                Some(Value::String(s)) => {
                    if !s.is_empty() {
                        on_token(s);
                        text.push_str(s);
                    }
                }
                None | Some(Value::Null) => {}
                Some(_) => {
                    return Err(Error::MalformedJson(
                        "\"response\" is not a string".to_string(),
                    ))
                }
            }
            done_flag(obj)
        })?;
        Ok(text)
    }

    /// POST `{base}/api/chat` with a messages array and `stream:false`; returns
    /// the assistant's message.
    pub fn chat(&self, decision: &Decision, messages: &[Message]) -> Result<Message, Error> {
        let body = chat_body(decision, messages, false, &self.options);
        let value = self.call_json("POST", "/api/chat", Some(&body))?;
        let msg = value
            .get("message")
            .ok_or_else(|| Error::MalformedJson("missing \"message\" field".to_string()))?;
        let content = match msg.get("content") {
            Some(Value::String(s)) => s.clone(),
            _ => {
                return Err(Error::MalformedJson(
                    "\"message.content\" is missing or not a string".to_string(),
                ))
            }
        };
        let role = match msg.get("role") {
            Some(Value::String(s)) => s.clone(),
            _ => "assistant".to_string(),
        };
        Ok(Message { role, content })
    }

    /// POST `{base}/api/chat` with `stream:true`. `on_token` is called with each
    /// non-empty `message.content` piece; the joined message is returned.
    pub fn chat_stream<F: FnMut(&str)>(
        &self,
        decision: &Decision,
        messages: &[Message],
        mut on_token: F,
    ) -> Result<Message, Error> {
        let body = chat_body(decision, messages, true, &self.options);
        let mut out = Message::assistant("");
        let mut role_seen = false;
        self.call_stream("/api/chat", &body, |obj| {
            if let Some(msg) = obj.get("message") {
                if let (false, Some(Value::String(r))) = (role_seen, msg.get("role")) {
                    out.role = r.clone();
                    role_seen = true;
                }
                match msg.get("content") {
                    Some(Value::String(s)) => {
                        if !s.is_empty() {
                            on_token(s);
                            out.content.push_str(s);
                        }
                    }
                    None | Some(Value::Null) => {}
                    Some(_) => {
                        return Err(Error::MalformedJson(
                            "\"message.content\" is not a string".to_string(),
                        ))
                    }
                }
            }
            done_flag(obj)
        })?;
        Ok(out)
    }

    /// GET `{base}/api/tags` and return the installed model names.
    pub fn list_models(&self) -> Result<Vec<String>, Error> {
        let value = self.call_json("GET", "/api/tags", None)?;
        let Some(Value::Array(models)) = value.get("models") else {
            return Err(Error::MalformedJson("missing \"models\" array".to_string()));
        };
        models
            .iter()
            .map(|m| match (m.get("name"), m.get("model")) {
                (Some(Value::String(n)), _) | (None, Some(Value::String(n))) => Ok(n.clone()),
                _ => Err(Error::MalformedJson(
                    "a model entry has no \"name\" string".to_string(),
                )),
            })
            .collect()
    }

    /// Check `/api/tags` and return a copy of `decision` whose `model` is the
    /// first of `decision.candidates` that is installed. Fails with
    /// [`Error::ModelNotInstalled`] when none is.
    pub fn select_installed(&self, decision: &Decision) -> Result<Decision, Error> {
        let installed = self.list_models()?;
        let candidates: &[String] = if decision.candidates.is_empty() {
            std::slice::from_ref(&decision.model)
        } else {
            &decision.candidates
        };
        for cand in candidates {
            if installed.iter().any(|m| model_names_match(m, cand)) {
                let mut d = decision.clone();
                d.model = cand.clone();
                return Ok(d);
            }
        }
        Err(Error::ModelNotInstalled {
            tried: candidates.to_vec(),
        })
    }

    fn connect_once(&self) -> Result<TcpStream, Error> {
        let addrs: Vec<SocketAddr> = (self.base.host.as_str(), self.base.port)
            .to_socket_addrs()
            .map_err(|source| Error::Resolve {
                host: self.base.host.clone(),
                source,
            })?
            .collect();
        let mut last = None;
        for addr in &addrs {
            match TcpStream::connect_timeout(addr, self.connect_timeout) {
                Ok(s) => return Ok(s),
                Err(e) => last = Some((addr, e)),
            }
        }
        let addr_text = self.base.authority.clone();
        Err(match last {
            None => Error::Resolve {
                host: self.base.host.clone(),
                source: io::Error::new(io::ErrorKind::NotFound, "no addresses"),
            },
            Some((_, e)) => match e.kind() {
                io::ErrorKind::ConnectionRefused => Error::OllamaNotRunning { addr: addr_text },
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Error::Timeout {
                    phase: Phase::Connect,
                    after: self.connect_timeout,
                },
                _ => Error::Connect {
                    addr: addr_text,
                    source: e,
                },
            },
        })
    }

    /// Connect, retrying only on connection refused, per `self.retry`.
    fn connect(&self) -> Result<TcpStream, Error> {
        retry_refused(&self.retry, std::thread::sleep, || self.connect_once())
    }

    fn timeout_or_io(&self, e: io::Error) -> Error {
        match e.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Error::Timeout {
                phase: Phase::Response,
                after: self.read_timeout,
            },
            _ => Error::Io(e),
        }
    }

    fn map_read(&self, e: ReadError) -> Error {
        match e {
            ReadError::Io(io) => self.timeout_or_io(io),
            ReadError::Http(err) => err,
        }
    }

    /// Send a request and read the status line and headers.
    fn open(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
        accept: &str,
    ) -> Result<(u16, Framing, BufReader<DeadlineStream>), Error> {
        let stream = self.connect()?;
        let deadline = Instant::now() + self.read_timeout;
        let mut conn = DeadlineStream { stream, deadline };
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nAccept: {accept}\r\nConnection: close\r\n",
            self.base.authority
        );
        if let Some(b) = body {
            request.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                b.len()
            ));
        }
        request.push_str("\r\n");
        let write = |conn: &mut DeadlineStream| -> io::Result<()> {
            conn.write_all(request.as_bytes())?;
            if let Some(b) = body {
                conn.write_all(b.as_bytes())?;
            }
            conn.flush()
        };
        write(&mut conn).map_err(|e| self.timeout_or_io(e))?;
        let mut reader = BufReader::new(conn);
        let (status, framing) = read_head(&mut reader).map_err(|e| self.map_read(e))?;
        Ok((status, framing, reader))
    }

    /// Non-streaming call: whole body, 200 required, parsed as JSON.
    fn call_json(&self, method: &str, path: &str, body: Option<&str>) -> Result<Value, Error> {
        let (status, framing, mut reader) = self.open(method, path, body, "application/json")?;
        let body = read_body(&mut reader, framing).map_err(|e| self.map_read(e))?;
        if status != 200 {
            return Err(Error::Status {
                status,
                message: error_message(&body),
            });
        }
        serde_json::from_slice(&body).map_err(|e| Error::MalformedJson(e.to_string()))
    }

    /// Streaming call: feeds each NDJSON object to `on_obj` as it arrives;
    /// `on_obj` returns whether this object carried `"done": true`.
    fn call_stream<F>(&self, path: &str, body: &str, mut on_obj: F) -> Result<(), Error>
    where
        F: FnMut(&Value) -> Result<bool, Error>,
    {
        let (status, framing, mut reader) =
            self.open("POST", path, Some(body), "application/x-ndjson")?;
        if status != 200 {
            let body = read_body(&mut reader, framing).map_err(|e| self.map_read(e))?;
            return Err(Error::Status {
                status,
                message: error_message(&body),
            });
        }
        let mut parser = NdjsonParser::new();
        let mut done = false;
        let mut handle = |v: &Value, done: &mut bool| -> Result<(), Error> {
            if *done {
                return Ok(()); // ignore anything after the final object
            }
            if let Some(err) = v.get("error") {
                let msg = match err {
                    Value::String(s) => s.chars().take(ERROR_BODY_PREVIEW).collect(),
                    other => other.to_string(),
                };
                return Err(Error::Stream(msg));
            }
            if !v.is_object() {
                return Err(Error::MalformedJson(
                    "stream item is not a JSON object".to_string(),
                ));
            }
            *done = on_obj(v)?;
            Ok(())
        };
        for_each_piece(&mut reader, framing, |piece| {
            let values = parser
                .push(piece)
                .map_err(|e| ReadError::Http(Error::MalformedJson(e.to_string())))?;
            for v in &values {
                handle(v, &mut done).map_err(ReadError::Http)?;
            }
            Ok(())
        })
        .map_err(|e| self.map_read(e))?;
        if let Some(v) = parser
            .finish()
            .map_err(|e| Error::MalformedJson(e.to_string()))?
        {
            handle(&v, &mut done)?;
        }
        if !done {
            return Err(Error::Protocol(
                "stream ended without a final \"done\": true object",
            ));
        }
        Ok(())
    }
}

/// Run `attempt`, retrying per `policy` only while it fails with
/// [`Error::OllamaNotRunning`]; `sleep` is called with each backoff delay.
fn retry_refused<T>(
    policy: &RetryPolicy,
    mut sleep: impl FnMut(Duration),
    mut attempt: impl FnMut() -> Result<T, Error>,
) -> Result<T, Error> {
    let max = policy.max_retries.min(MAX_RETRIES);
    let mut retry = 0;
    loop {
        match attempt() {
            Err(Error::OllamaNotRunning { .. }) if retry < max => {
                sleep(policy.delay(retry));
                retry += 1;
            }
            other => return other,
        }
    }
}

fn request_options(
    decision: &Decision,
    extra: &serde_json::Map<String, Value>,
) -> serde_json::Map<String, Value> {
    let mut options = extra.clone();
    options.insert("num_predict".to_string(), decision.max_tokens.into());
    options
}

fn generate_body(
    decision: &Decision,
    prompt: &str,
    stream: bool,
    options: &serde_json::Map<String, Value>,
) -> String {
    serde_json::json!({
        "model": decision.model,
        "prompt": prompt,
        "stream": stream,
        "options": request_options(decision, options),
    })
    .to_string()
}

fn chat_body(
    decision: &Decision,
    messages: &[Message],
    stream: bool,
    options: &serde_json::Map<String, Value>,
) -> String {
    serde_json::json!({
        "model": decision.model,
        "messages": messages,
        "stream": stream,
        "options": request_options(decision, options),
    })
    .to_string()
}

fn done_flag(obj: &Value) -> Result<bool, Error> {
    match obj.get("done") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(Error::MalformedJson(
            "\"done\" is not a boolean".to_string(),
        )),
    }
}

/// Pull a readable message out of an error body (Ollama sends `{"error":"..."}`).
fn error_message(body: &[u8]) -> String {
    if let Ok(v) = serde_json::from_slice::<Value>(body) {
        if let Some(Value::String(s)) = v.get("error") {
            return s.chars().take(ERROR_BODY_PREVIEW).collect();
        }
    }
    String::from_utf8_lossy(&body[..body.len().min(ERROR_BODY_PREVIEW)])
        .trim()
        .to_string()
}

/// A TcpStream whose reads and writes share one overall deadline, so a server
/// that trickles bytes cannot keep the call alive past `read_timeout`.
struct DeadlineStream {
    stream: TcpStream,
    deadline: Instant,
}

impl DeadlineStream {
    fn remaining(&self) -> io::Result<Duration> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            Err(io::Error::new(io::ErrorKind::TimedOut, "deadline reached"))
        } else {
            Ok(left)
        }
    }
}

impl Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.remaining()?;
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }
}

impl Write for DeadlineStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let left = self.remaining()?;
        self.stream.set_write_timeout(Some(left))?;
        self.stream.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

enum ReadError {
    Io(io::Error),
    Http(Error),
}

impl From<io::Error> for ReadError {
    fn from(e: io::Error) -> Self {
        ReadError::Io(e)
    }
}

fn protocol(msg: &'static str) -> ReadError {
    ReadError::Http(Error::Protocol(msg))
}

/// How the body is delimited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framing {
    Length(usize),
    Chunked,
}

/// Read one CRLF-terminated line, counting it against `budget`.
fn read_line<R: BufRead>(r: &mut R, budget: &mut usize) -> Result<String, ReadError> {
    let mut line = Vec::new();
    let n = r
        .take(*budget as u64 + 1)
        .read_until(b'\n', &mut line)
        .map_err(ReadError::Io)?;
    if n == 0 {
        return Err(protocol(
            "connection closed before the response was complete",
        ));
    }
    if n > *budget {
        return Err(protocol("response head or chunk header too long"));
    }
    *budget -= n;
    if line.last() != Some(&b'\n') {
        return Err(protocol("connection closed in the middle of a line"));
    }
    line.pop();
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    String::from_utf8(line).map_err(|_| protocol("non-UTF-8 header line"))
}

/// Read `n` body bytes, handing them to `f` as they arrive.
fn read_pieces<R: Read>(
    r: &mut R,
    mut n: usize,
    buf: &mut [u8],
    f: &mut dyn FnMut(&[u8]) -> Result<(), ReadError>,
) -> Result<(), ReadError> {
    while n > 0 {
        let want = n.min(buf.len());
        let got = match r.read(&mut buf[..want]) {
            Ok(0) => return Err(protocol("connection closed before the full body arrived")),
            Ok(k) => k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(ReadError::Io(e)),
        };
        f(&buf[..got])?;
        n -= got;
    }
    Ok(())
}

/// Read the status line and headers.
fn read_head<R: BufRead>(r: &mut R) -> Result<(u16, Framing), ReadError> {
    let mut budget = MAX_HEAD_BYTES;
    let status_line = read_line(r, &mut budget)?;
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/1.") {
        return Err(protocol("not an HTTP/1.x status line"));
    }
    let status = parts
        .next()
        .filter(|s| s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| protocol("bad status code"))?;

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    loop {
        let line = read_line(r, &mut budget)?;
        if line.is_empty() {
            break;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| protocol("malformed header line"))?;
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            let n = value
                .parse::<usize>()
                .map_err(|_| protocol("bad Content-Length"))?;
            if content_length.is_some_and(|prev| prev != n) {
                return Err(protocol("conflicting Content-Length headers"));
            }
            content_length = Some(n);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            if value.eq_ignore_ascii_case("chunked") {
                chunked = true;
            } else {
                return Err(protocol("unsupported Transfer-Encoding"));
            }
        }
    }
    match (chunked, content_length) {
        (true, Some(_)) => Err(protocol(
            "both Content-Length and Transfer-Encoding present",
        )),
        (false, None) => Err(protocol("response has no Content-Length")),
        (false, Some(n)) => Ok((status, Framing::Length(n))),
        (true, None) => Ok((status, Framing::Chunked)),
    }
}

/// Decode the body, handing each piece to `f` as soon as it is read.
/// The total is capped at [`MAX_BODY_BYTES`].
fn for_each_piece<R: BufRead>(
    r: &mut R,
    framing: Framing,
    mut f: impl FnMut(&[u8]) -> Result<(), ReadError>,
) -> Result<(), ReadError> {
    let mut buf = vec![0u8; PIECE];
    match framing {
        Framing::Length(n) => {
            if n > MAX_BODY_BYTES {
                return Err(ReadError::Http(Error::ResponseTooLarge));
            }
            read_pieces(r, n, &mut buf, &mut f)
        }
        Framing::Chunked => {
            let mut total = 0usize;
            loop {
                let mut line_budget = 1024;
                let size_line = read_line(r, &mut line_budget)?;
                let size_hex = size_line.split(';').next().unwrap_or("").trim();
                let size =
                    usize::from_str_radix(size_hex, 16).map_err(|_| protocol("bad chunk size"))?;
                if size == 0 {
                    // Skip optional trailers up to the terminating empty line.
                    let mut trailer_budget = MAX_HEAD_BYTES;
                    while !read_line(r, &mut trailer_budget)?.is_empty() {}
                    return Ok(());
                }
                if total.saturating_add(size) > MAX_BODY_BYTES {
                    return Err(ReadError::Http(Error::ResponseTooLarge));
                }
                total += size;
                read_pieces(r, size, &mut buf, &mut f)?;
                let mut crlf_budget = 2;
                if !read_line(r, &mut crlf_budget)?.is_empty() {
                    return Err(protocol("missing CRLF after chunk"));
                }
            }
        }
    }
}

fn read_body<R: BufRead>(r: &mut R, framing: Framing) -> Result<Vec<u8>, ReadError> {
    let mut body = Vec::new();
    for_each_piece(r, framing, |p| {
        body.extend_from_slice(p);
        Ok(())
    })?;
    Ok(body)
}

/// Read a whole non-streaming response (used by the parser tests).
#[cfg(test)]
fn read_response<R: BufRead>(r: &mut R) -> Result<(u16, Vec<u8>), ReadError> {
    let (status, framing) = read_head(r)?;
    Ok((status, read_body(r, framing)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: &[u8]) -> Result<(u16, Vec<u8>), Error> {
        read_response(&mut io::Cursor::new(raw)).map_err(|e| match e {
            ReadError::Io(e) => Error::Io(e),
            ReadError::Http(e) => e,
        })
    }

    #[test]
    fn base_url_accepts_plain_http_forms() {
        let u = BaseUrl::parse(DEFAULT_BASE_URL).unwrap();
        assert_eq!((u.host.as_str(), u.port), ("127.0.0.1", 11434));
        let u = BaseUrl::parse("HTTP://localhost/").unwrap();
        assert_eq!((u.host.as_str(), u.port), ("localhost", 80));
        let u = BaseUrl::parse("http://[::1]:8080").unwrap();
        assert_eq!((u.host.as_str(), u.port), ("::1", 8080));
    }

    #[test]
    fn base_url_rejects_other_schemes_and_junk() {
        for url in [
            "https://127.0.0.1:11434",
            "ftp://x",
            "file:///etc/passwd",
            "unix://sock",
        ] {
            assert!(
                matches!(BaseUrl::parse(url), Err(Error::UnsupportedScheme(_))),
                "{url}"
            );
        }
        for url in [
            "127.0.0.1:11434",
            "http://",
            "http://:11434",
            "http://host:0",
            "http://host:99999",
            "http://host:+80",
            "http://host:11434/api",
            "http://user@host",
            "http://ho st",
            "http://[::1",
            "http://[::1]x",
        ] {
            assert!(
                matches!(BaseUrl::parse(url), Err(Error::InvalidBaseUrl { .. })),
                "{url}"
            );
        }
    }

    #[test]
    fn parses_content_length_and_chunked_bodies() {
        let (s, b) = parse(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello").unwrap();
        assert_eq!((s, b.as_slice()), (200, &b"hello"[..]));
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n\
                    3;ext=1\r\nhel\r\n2\r\nlo\r\n0\r\nX-Trailer: y\r\n\r\n";
        assert_eq!(parse(raw).unwrap().1, b"hello");
    }

    #[test]
    fn rejects_hostile_responses() {
        let cases: &[&[u8]] = &[
            b"",
            b"SSH-2.0-OpenSSH\r\n\r\n",
            b"HTTP/1.1 2000 OK\r\nContent-Length: 0\r\n\r\n",
            b"HTTP/1.1 200 OK\r\n\r\nbody without length",
            b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort",
            b"HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab",
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nabXX0\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nno-colon-header\r\n\r\n",
        ];
        for raw in cases {
            assert!(
                matches!(parse(raw), Err(Error::Protocol(_))),
                "{:?}",
                String::from_utf8_lossy(raw)
            );
        }
    }

    #[test]
    fn rejects_oversized_bodies_and_heads() {
        let raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        );
        assert!(matches!(
            parse(raw.as_bytes()),
            Err(Error::ResponseTooLarge)
        ));
        let chunk = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
            MAX_BODY_BYTES + 1
        );
        assert!(matches!(
            parse(chunk.as_bytes()),
            Err(Error::ResponseTooLarge)
        ));
        let head = format!(
            "HTTP/1.1 200 OK\r\nX: {}\r\n\r\n",
            "a".repeat(MAX_HEAD_BYTES)
        );
        assert!(matches!(parse(head.as_bytes()), Err(Error::Protocol(_))));
    }

    #[test]
    fn error_message_prefers_ollama_error_field() {
        assert_eq!(
            error_message(br#"{"error":"model 'x' not found"}"#),
            "model 'x' not found"
        );
        assert_eq!(error_message(b"  plain text \n"), "plain text");
        assert_eq!(error_message(&[b'a'; 2000]).len(), ERROR_BODY_PREVIEW);
    }

    #[test]
    fn retry_delays_double_and_are_capped() {
        let p = RetryPolicy::new(99, Duration::from_millis(10), Duration::from_millis(70));
        assert_eq!(p.max_retries, MAX_RETRIES);
        let d: Vec<u128> = (0..6).map(|i| p.delay(i).as_millis()).collect();
        assert_eq!(d, [10, 20, 40, 70, 70, 70]);
        assert_eq!(p.delay(u32::MAX), Duration::from_millis(70));
        assert_eq!(RetryPolicy::NONE.delay(3), Duration::ZERO);
    }

    #[test]
    fn retry_runs_exactly_max_retries_extra_attempts_on_refused_only() {
        let refused = || Error::OllamaNotRunning {
            addr: "x".to_string(),
        };
        let policy = RetryPolicy::new(3, Duration::from_millis(5), Duration::from_millis(8));
        let (mut attempts, mut sleeps) = (0, Vec::new());
        let r: Result<(), Error> = retry_refused(
            &policy,
            |d| sleeps.push(d.as_millis()),
            || {
                attempts += 1;
                Err(refused())
            },
        );
        assert!(matches!(r, Err(Error::OllamaNotRunning { .. })));
        assert_eq!(attempts, 4);
        assert_eq!(sleeps, [5, 8, 8]);

        // Success on the third attempt stops early.
        let mut attempts = 0;
        let r = retry_refused(
            &policy,
            |_| {},
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(refused())
                } else {
                    Ok(attempts)
                }
            },
        );
        assert_eq!(r.unwrap(), 3);

        // Other errors are not retried.
        let mut attempts = 0;
        let r: Result<(), Error> = retry_refused(
            &policy,
            |_| {},
            || {
                attempts += 1;
                Err(Error::Protocol("x"))
            },
        );
        assert!(r.is_err());
        assert_eq!(attempts, 1);

        // A hand-built policy above the cap is still bounded.
        let wild = RetryPolicy {
            max_retries: u32::MAX,
            initial_backoff: Duration::ZERO,
            max_backoff: Duration::ZERO,
        };
        let mut attempts = 0u32;
        let _: Result<(), Error> = retry_refused(
            &wild,
            |_| {},
            || {
                attempts += 1;
                Err(refused())
            },
        );
        assert_eq!(attempts, MAX_RETRIES + 1);
    }

    #[test]
    fn model_names_normalise_latest_tag() {
        assert!(model_names_match("llama3.2", "llama3.2:latest"));
        assert!(model_names_match(" qwen2.5:1.5b ", "qwen2.5:1.5b"));
        assert!(!model_names_match("qwen2.5:1.5b", "qwen2.5:0.5b"));
        assert!(model_names_match(
            "registry.example.com:5000/ns/m",
            "registry.example.com:5000/ns/m:latest"
        ));
    }

    /// 10,000 random and mutated responses: the parser never panics, and a
    /// success never returns more than MAX_BODY_BYTES.
    #[test]
    fn hostile_responses_never_panic() {
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let seeds: [&[u8]; 3] = [
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nhel\r\n2\r\nlo\r\n0\r\n\r\n",
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 17\r\n\r\n{\"error\":\"nope\"}\n",
        ];
        let alphabet = b"\r\n:0123456789abcdefHTP/. ;-";
        for i in 0..10_000 {
            let mut raw: Vec<u8> = seeds[i % seeds.len()].to_vec();
            if i % 4 == 0 {
                raw = (0..next() % 200).map(|_| next() as u8).collect();
            } else {
                for _ in 0..1 + next() % 6 {
                    let r = next();
                    let pos = (r >> 8) as usize % (raw.len() + 1);
                    let byte = if r & 1 == 0 {
                        alphabet[(r >> 32) as usize % alphabet.len()]
                    } else {
                        (r >> 40) as u8
                    };
                    match r % 3 {
                        0 if pos < raw.len() => raw[pos] = byte,
                        1 if pos < raw.len() => {
                            raw.remove(pos);
                        }
                        _ => raw.insert(pos, byte),
                    }
                }
            }
            if let Ok((status, body)) = parse(&raw) {
                assert!((100..=999).contains(&status));
                assert!(body.len() <= MAX_BODY_BYTES);
            }
        }
    }
}
