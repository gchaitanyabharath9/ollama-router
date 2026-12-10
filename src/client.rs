//! Minimal blocking HTTP/1.1 client for Ollama's `POST /api/generate`.
//!
//! Plain `http://` only (no TLS). One request per connection (`Connection: close`).
//! Response bodies may use `Content-Length` or `Transfer-Encoding: chunked`.

use crate::config::Decision;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434";
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(120);
/// Largest response body accepted.
pub const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Largest status line + headers accepted.
const MAX_HEAD_BYTES: usize = 64 * 1024;
/// How much of a non-200 body is kept in the error.
const ERROR_BODY_PREVIEW: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Connect,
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

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("unsupported URL scheme in {0:?}: only plain http:// is supported (no TLS)")]
    UnsupportedScheme(String),
    #[error("invalid base URL {url:?}: {reason}")]
    InvalidBaseUrl { url: String, reason: &'static str },
    #[error("cannot resolve {host:?}: {source}")]
    Resolve { host: String, source: io::Error },
    #[error("Ollama is not running at {addr} (connection refused); start it with `ollama serve`")]
    OllamaNotRunning { addr: String },
    #[error("timed out after {after:?} while {phase}")]
    Timeout { phase: Phase, after: Duration },
    #[error("cannot connect to {addr}: {source}")]
    Connect { addr: String, source: io::Error },
    #[error("I/O error talking to Ollama: {0}")]
    Io(io::Error),
    #[error("Ollama returned HTTP {status}: {message}")]
    Status { status: u16, message: String },
    #[error("malformed JSON from Ollama: {0}")]
    MalformedJson(String),
    #[error("unexpected HTTP response: {0}")]
    Protocol(&'static str),
    #[error("response body exceeds {MAX_BODY_BYTES} bytes")]
    ResponseTooLarge,
}

/// A parsed `http://host[:port]` base URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseUrl {
    /// `host:port` as written (used for the Host header and for resolving).
    pub authority: String,
    pub host: String,
    pub port: u16,
}

impl BaseUrl {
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

/// Blocking Ollama client.
#[derive(Debug, Clone)]
pub struct Client {
    base: BaseUrl,
    pub connect_timeout: Duration,
    /// Overall budget for sending the request and reading the whole response.
    pub read_timeout: Duration,
}

impl Client {
    pub fn new(base_url: &str) -> Result<Self, Error> {
        Ok(Client {
            base: BaseUrl::parse(base_url)?,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            read_timeout: DEFAULT_READ_TIMEOUT,
        })
    }

    pub fn with_timeouts(mut self, connect: Duration, read: Duration) -> Self {
        self.connect_timeout = connect;
        self.read_timeout = read;
        self
    }

    pub fn base_url(&self) -> &BaseUrl {
        &self.base
    }

    /// POST `{base}/api/generate` with `stream:false` and return the `response` text.
    pub fn generate(&self, decision: &Decision, prompt: &str) -> Result<String, Error> {
        let body = serde_json::json!({
            "model": decision.model,
            "prompt": prompt,
            "stream": false,
            "options": { "num_predict": decision.max_tokens },
        })
        .to_string();
        let (status, body) = self.post("/api/generate", &body)?;
        if status != 200 {
            return Err(Error::Status {
                status,
                message: error_message(&body),
            });
        }
        let value: serde_json::Value =
            serde_json::from_slice(&body).map_err(|e| Error::MalformedJson(e.to_string()))?;
        match value.get("response") {
            Some(serde_json::Value::String(s)) => Ok(s.clone()),
            Some(_) => Err(Error::MalformedJson(
                "\"response\" is not a string".to_string(),
            )),
            None => Err(Error::MalformedJson(
                "missing \"response\" field".to_string(),
            )),
        }
    }

    fn connect(&self) -> Result<TcpStream, Error> {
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

    fn post(&self, path: &str, body: &str) -> Result<(u16, Vec<u8>), Error> {
        let stream = self.connect()?;
        let deadline = Instant::now() + self.read_timeout;
        let timeout = |e: io::Error| match e.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Error::Timeout {
                phase: Phase::Response,
                after: self.read_timeout,
            },
            _ => Error::Io(e),
        };
        let mut conn = DeadlineStream { stream, deadline };
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\n\
             Accept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.base.authority,
            body.len()
        );
        conn.write_all(request.as_bytes()).map_err(timeout)?;
        conn.write_all(body.as_bytes()).map_err(timeout)?;
        conn.flush().map_err(timeout)?;
        read_response(&mut BufReader::new(conn)).map_err(|e| match e {
            ReadError::Io(io) => timeout(io),
            ReadError::Http(err) => err,
        })
    }
}

/// Pull a readable message out of an error body (Ollama sends `{"error":"..."}`).
fn error_message(body: &[u8]) -> String {
    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) {
        if let Some(serde_json::Value::String(s)) = v.get("error") {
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

fn read_exact_body<R: Read>(r: &mut R, out: &mut Vec<u8>, n: usize) -> Result<(), ReadError> {
    if out.len().saturating_add(n) > MAX_BODY_BYTES {
        return Err(ReadError::Http(Error::ResponseTooLarge));
    }
    let start = out.len();
    out.resize(start + n, 0);
    r.read_exact(&mut out[start..]).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            protocol("connection closed before the full body arrived")
        } else {
            ReadError::Io(e)
        }
    })
}

fn read_response<R: BufRead>(r: &mut R) -> Result<(u16, Vec<u8>), ReadError> {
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

    let mut body = Vec::new();
    match (chunked, content_length) {
        (true, Some(_)) => {
            return Err(protocol(
                "both Content-Length and Transfer-Encoding present",
            ))
        }
        (false, None) => return Err(protocol("response has no Content-Length")),
        (false, Some(n)) => read_exact_body(r, &mut body, n)?,
        (true, None) => loop {
            let mut line_budget = 1024;
            let size_line = read_line(r, &mut line_budget)?;
            let size_hex = size_line.split(';').next().unwrap_or("").trim();
            let size =
                usize::from_str_radix(size_hex, 16).map_err(|_| protocol("bad chunk size"))?;
            if size == 0 {
                // Skip optional trailers up to the terminating empty line.
                let mut trailer_budget = MAX_HEAD_BYTES;
                while !read_line(r, &mut trailer_budget)?.is_empty() {}
                break;
            }
            read_exact_body(r, &mut body, size)?;
            let mut crlf_budget = 2;
            if !read_line(r, &mut crlf_budget)?.is_empty() {
                return Err(protocol("missing CRLF after chunk"));
            }
        },
    }
    Ok((status, body))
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
}
