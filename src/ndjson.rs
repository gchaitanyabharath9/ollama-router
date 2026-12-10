//! Incremental parser for newline-delimited JSON (NDJSON), the format Ollama
//! uses for streaming responses.
//!
//! Bytes may arrive split anywhere, including inside a line or inside a
//! multi-byte UTF-8 character; complete lines are parsed as soon as their
//! newline arrives.
//!
//! ```
//! use ollama_rust_router::NdjsonParser;
//! let mut p = NdjsonParser::new();
//! assert!(p.push(b"{\"response\":\"he").unwrap().is_empty());
//! let values = p.push(b"llo\"}\n{\"done\":true}\n").unwrap();
//! assert_eq!(values.len(), 2);
//! assert_eq!(values[0]["response"], "hello");
//! assert_eq!(p.finish().unwrap(), None);
//! ```

use serde_json::Value;

/// Default limit for one line.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;

/// Why an NDJSON stream was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NdjsonError {
    /// A line (or an unterminated tail) grew past the limit.
    #[error("NDJSON line longer than {limit} bytes")]
    LineTooLong {
        /// The limit in bytes.
        limit: usize,
    },
    /// A non-blank line was not valid JSON (or not valid UTF-8).
    #[error("NDJSON line {line} is not valid JSON: {message}")]
    InvalidJson {
        /// 1-based line number.
        line: usize,
        /// The JSON parser's message.
        message: String,
    },
}

/// Incremental NDJSON parser. Feed bytes with [`push`](Self::push); call
/// [`finish`](Self::finish) at end of input. Blank lines and `\r\n` endings
/// are accepted.
#[derive(Debug, Clone)]
pub struct NdjsonParser {
    buf: Vec<u8>,
    /// Bytes of `buf` already known to hold no newline.
    scanned: usize,
    line: usize,
    max_line: usize,
}

impl Default for NdjsonParser {
    fn default() -> Self {
        Self::new()
    }
}

impl NdjsonParser {
    /// A parser with the [`MAX_LINE_BYTES`] line limit.
    pub fn new() -> Self {
        Self::with_max_line(MAX_LINE_BYTES)
    }

    /// A parser with a custom line limit (at least 1 byte).
    pub fn with_max_line(max_line: usize) -> Self {
        NdjsonParser {
            buf: Vec::new(),
            scanned: 0,
            line: 0,
            max_line: max_line.max(1),
        }
    }

    /// Add bytes and return every JSON value whose line is now complete.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Value>, NdjsonError> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        let mut start = 0;
        let mut search_from = self.scanned;
        while let Some(pos) = self.buf[search_from..].iter().position(|&b| b == b'\n') {
            let end = search_from + pos;
            if end - start > self.max_line {
                return Err(NdjsonError::LineTooLong {
                    limit: self.max_line,
                });
            }
            self.line += 1;
            if let Some(v) = parse_line(&self.buf[start..end], self.line)? {
                out.push(v);
            }
            start = end + 1;
            search_from = start;
        }
        self.buf.drain(..start);
        self.scanned = self.buf.len();
        if self.buf.len() > self.max_line {
            return Err(NdjsonError::LineTooLong {
                limit: self.max_line,
            });
        }
        Ok(out)
    }

    /// End of input: parse a final line that had no trailing newline.
    pub fn finish(mut self) -> Result<Option<Value>, NdjsonError> {
        let rest = std::mem::take(&mut self.buf);
        parse_line(&rest, self.line + 1)
    }
}

fn parse_line(raw: &[u8], line: usize) -> Result<Option<Value>, NdjsonError> {
    let trimmed = raw.trim_ascii();
    if trimmed.is_empty() {
        return Ok(None);
    }
    serde_json::from_slice(trimmed)
        .map(Some)
        .map_err(|e| NdjsonError::InvalidJson {
            line,
            message: e.to_string(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_anywhere_give_the_same_values() {
        let input = "{\"a\":\"é漢\"}\r\n\n{\"b\":[1,2]}\n{\"c\":null}";
        let mut whole = NdjsonParser::new();
        let mut expected = whole.push(input.as_bytes()).unwrap();
        expected.extend(whole.finish().unwrap());
        assert_eq!(expected.len(), 3);
        for cut in 0..=input.len() {
            let (a, b) = input.as_bytes().split_at(cut);
            let mut p = NdjsonParser::new();
            let mut got = p.push(a).unwrap();
            got.extend(p.push(b).unwrap());
            got.extend(p.finish().unwrap());
            assert_eq!(got, expected, "cut at {cut}");
        }
    }

    #[test]
    fn rejects_bad_json_and_long_lines() {
        let mut p = NdjsonParser::new();
        assert_eq!(
            p.push(b"{}\n{oops}\n").unwrap_err(),
            NdjsonError::InvalidJson {
                line: 2,
                message: p_message(b"{oops}"),
            }
        );
        let mut p = NdjsonParser::with_max_line(8);
        assert!(p.push(b"{\"a\":1}\n").is_ok());
        assert_eq!(
            p.push(b"123456789").unwrap_err(),
            NdjsonError::LineTooLong { limit: 8 }
        );
        let mut p = NdjsonParser::with_max_line(4);
        assert!(p.push(b"\"abcdef\"\n").is_err());
        let p = {
            let mut p = NdjsonParser::new();
            p.push(b"{\"unterminated").unwrap();
            p
        };
        assert!(matches!(
            p.finish(),
            Err(NdjsonError::InvalidJson { line: 1, .. })
        ));
        let mut p = NdjsonParser::new();
        assert!(p.push(&[0xff, b'\n']).is_err(), "invalid UTF-8");
    }

    fn p_message(raw: &[u8]) -> String {
        serde_json::from_slice::<Value>(raw)
            .unwrap_err()
            .to_string()
    }
}
