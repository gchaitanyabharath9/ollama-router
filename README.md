Rule-based model router that picks an Ollama model per task and calls a local Ollama server.

# ollama-rust-router

Version 0.2.0. A small Rust library and CLI that:

1. **Routes**: given a task name and a prompt, picks a model and a `max_tokens` value from a
   list of rules (built-in defaults, or a JSON file you supply).
2. **Calls Ollama**: POSTs `{base_url}/api/generate` with `"stream": false` and
   `options.num_predict = max_tokens`, and returns the `response` text.

## Routing rules

A rule is `task`, `max_prompt_bytes`, `model`, `max_tokens`. For a request, the router looks at
rules whose `task` equals the request task exactly and whose `max_prompt_bytes` is at least the
prompt's UTF-8 byte length; the one with the smallest `max_prompt_bytes` wins. If none match,
the `fallback` model is used.

Built-in rules (used without `--config`):

| task       | max_prompt_bytes | model              | max_tokens |
|------------|------------------|--------------------|------------|
| `classify` | 4096             | `qwen2.5:1.5b`     | 256        |
| `code`     | 16384            | `qwen2.5-coder:7b` | 2048       |
| `chat`     | 8192             | `llama3.2:3b`      | 1024       |
| fallback   |                  | `llama3.1:8b`      | 4096       |

Config file format (see [`rules.example.json`](rules.example.json)):

```json
{
  "rules": [
    { "task": "classify", "max_prompt_bytes": 2048, "model": "qwen2.5:0.5b", "max_tokens": 64 }
  ],
  "fallback": { "model": "llama3.1:8b", "max_tokens": 4096 }
}
```

A config is rejected (exit status 2) when: it is not valid JSON for this shape, has unknown
fields, has no rules, a task or model is empty or blank, `max_prompt_bytes` or `max_tokens` is
zero, two rules share the same `task` and `max_prompt_bytes`, the fallback model is empty or its
`max_tokens` is zero, or the file is over 1 MiB.

## HTTP client

HTTP choice: a minimal HTTP/1.1 client over `std::net::TcpStream`, so the crate needs no TLS
or HTTP dependency for a loopback server.

- Base URL default `http://127.0.0.1:11434`; override with `--base-url` / `Client::new`.
  Only `http://host[:port]` is accepted. `https://` and every other scheme are rejected with
  `Error::UnsupportedScheme`; paths, queries and user info are rejected too.
- Connect timeout (default 3 s) and one overall deadline for writing the request and reading
  the full response (default 120 s), so a server that trickles bytes still times out.
- Response bodies with `Content-Length` or `Transfer-Encoding: chunked`; max 16 MiB body,
  64 KiB headers. One request per connection (`Connection: close`).
- Typed errors (`ollama_rust_router::Error`): `OllamaNotRunning` (connection refused),
  `Timeout { phase }`, `Status { status, message }` (non-200, with Ollama's `error` text when
  present), `MalformedJson`, `Protocol`, `ResponseTooLarge`, `UnsupportedScheme`,
  `InvalidBaseUrl`, `Resolve`, `Connect`, `Io`.

## Usage

```
cargo build
ollama-rust-router route <task> <prompt> [--config FILE]
ollama-rust-router run   <task> <prompt> [--config FILE] [--base-url URL]
                                         [--connect-timeout-secs N] [--timeout-secs N]
```

`route` prints the decision as JSON and makes no network call. `run` routes, prints the decision
summary to stderr, calls Ollama and prints the response text to stdout.
Exit status: 0 ok, 1 runtime error (for example Ollama not reachable), 2 usage or config error.

Real output (Windows 11, debug build; no Ollama server was running on that machine, so the
`run` example shows the not-running error):

```
$ ollama-rust-router route classify "is this spam?"
{
  "task": "classify",
  "prompt_bytes": 13,
  "model": "qwen2.5:1.5b",
  "max_tokens": 256,
  "matched_rule": 0
}

$ ollama-rust-router run chat "Say hi in three words."
routing task "chat" (22 bytes) to llama3.2:3b (max_tokens 1024)
error: Ollama is not running at 127.0.0.1:11434 (connection refused); start it with `ollama serve`
exit=1

$ ollama-rust-router run code "x" --base-url https://127.0.0.1:11434
error: unsupported URL scheme in "https://127.0.0.1:11434": only plain http:// is supported (no TLS)
exit=2
```

Library:

```rust
use ollama_rust_router::{Client, RouterConfig};

let decision = RouterConfig::default().route("code", "write fizzbuzz in rust");
let text = Client::new("http://127.0.0.1:11434")?.generate(&decision, "write fizzbuzz in rust")?;
```

## Tests

`cargo test` runs unit tests for routing, config validation, URL parsing and HTTP response
parsing (including hostile responses), plus integration tests against an in-process mock server
(`TcpListener` on `127.0.0.1:0`): success, chunked success, HTTP 500, malformed JSON, slow
server timeout and connection refused. No real Ollama is needed. Gate output is in
[`upgrade-evidence/gates.txt`](upgrade-evidence/gates.txt).

## Limitations

- Not tested against a real Ollama server yet; the HTTP tests use a mock that follows
  Ollama's documented `/api/generate` request and response shape.
- No TLS, no proxies, no redirects, no keep-alive, no streaming responses, no `/api/chat`.
- Routing is by exact task name and prompt byte length only; no token counting, no checks
  that the chosen model is installed, no retries or fallback to another model on error.
- Config is JSON only (no TOML).
- No benchmarks; no performance claims are made.

License: Apache-2.0 (see `LICENSE-APACHE`). © Chaitanya Bharath Gopu.
