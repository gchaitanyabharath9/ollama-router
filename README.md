# ollama-router

Rule-based model router that picks an Ollama model per task and calls a local Ollama server.

[![ci](https://github.com/gchaitanyabharath9/ollama-router/actions/workflows/ci.yml/badge.svg)](https://github.com/gchaitanyabharath9/ollama-router/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/ollama-router.svg)](https://crates.io/crates/ollama-router)
[![docs.rs](https://docs.rs/ollama-router/badge.svg)](https://docs.rs/ollama-router)
[![license](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![OpenSSF Scorecard](https://api.securityscorecards.dev/projects/github.com/gchaitanyabharath9/ollama-router/badge)](https://securityscorecards.dev/viewer/?uri=github.com/gchaitanyabharath9/ollama-router)

A small Rust library and CLI. Given a task name and a prompt, it picks a model chain and a
`max_tokens` value from your rules, checks which of those models is installed, and calls
Ollama's `/api/generate` or `/api/chat`, optionally streaming the answer. Dependencies:
`serde`, `serde_json`, `thiserror`; the HTTP client is written on `std::net`.

## Install

Install from crates.io (Rust 1.82 or newer):

```
cargo install ollama-router
```

As a library:

```toml
[dependencies]
ollama-router = "0.4"
```

## Quick start

With `ollama serve` running locally and `llama3.2:1b` pulled, save this as `chain.json`:

```json
{
  "rules": [
    { "task": "chat", "max_prompt_bytes": 8192, "models": ["llama3.2:3b", "llama3.2:1b"], "max_tokens": 32 }
  ],
  "fallback": { "model": "llama3.2:1b", "max_tokens": 64 }
}
```

Real output (Windows 11, debug build, Ollama 0.40.21 with `llama3.2:1b` installed and
`llama3.2:3b` not installed; model answers vary between runs):

```
$ ollama-router run chat "Reply with exactly: hello from ollama" --config chain.json
model llama3.2:3b is not installed; falling back to llama3.2:1b
routing task "chat" (37 bytes) to llama3.2:1b (max_tokens 32)
Hello from Ollama

$ ollama-router run chat "Count from 1 to 5, digits only." --config chain.json --chat --stream
model llama3.2:3b is not installed; falling back to llama3.2:1b
routing task "chat" (31 bytes) to llama3.2:1b (max_tokens 32)
One, two, three, four, five.

$ ollama-router run classify "is this spam?"
error: none of the candidate models is installed: qwen2.5:1.5b; pull one with `ollama pull <model>`
exit=1
```

`route` makes no network call and shows the decision:

```
$ ollama-router route code "write fizzbuzz in rust" --config rules.example.json
{
  "task": "code",
  "prompt_bytes": 22,
  "model": "qwen2.5-coder:7b",
  "max_tokens": 2048,
  "matched_rule": 2,
  "candidates": [
    "qwen2.5-coder:7b",
    "qwen2.5-coder:1.5b"
  ]
}
```

## Features

- **Routing.** A rule is `task`, `max_prompt_bytes`, `model` (or `models`, a chain
  `[primary, fallback, ...]`) and `max_tokens`. Among rules whose `task` equals the request
  task exactly and whose `max_prompt_bytes` is at least the prompt's UTF-8 byte length, the
  smallest limit wins. If none match, the `fallback` model is used.
- **Ollama options.** A rule, and the fallback, may have an `options` object in the config
  file, for example `"options": {"temperature": 0.2, "num_ctx": 8192}`. It is sent as it is
  in the request's `options` field; Ollama, not the router, checks the names and values.
  `num_predict` always comes from `max_tokens`. In the library, load with
  `RouterConfig::from_json_with_options` (or `load_with_options`) and pass
  `options.for_decision(&decision)` to `Client::with_options`.
- **Model check and fallback chain.** Before each `run`, `GET /api/tags` lists the installed
  models and the first installed model of the chain is used (a name without a tag means
  `:latest`). If none is installed, `run` exits 1. `--no-model-check` skips this.
- **Generate and chat.** `/api/generate` with a prompt, or `/api/chat` with a messages array
  (`--chat`, plus an optional `--system TEXT`).
- **Streaming.** `--stream` sends `"stream": true` and prints tokens as they arrive. The body
  is read piece by piece and parsed by an incremental NDJSON parser (lines may be split
  anywhere, 1 MiB line limit). A mid-stream `{"error": ...}` and a stream that ends without
  `"done": true` are reported as errors.
- **Retry on connection refused.** Bounded exponential backoff (`--retries N`, 0-10,
  default 2, starting at 250 ms and doubling, capped at 2 s). Only connection refused is
  retried, so a request is never sent twice. The library default is no retries.
- **HTTP client.** Plain `http://host[:port]` only (`https://` and other schemes are rejected
  with exit status 2); connect timeout (default 3 s) and one overall deadline for the whole
  response (default 120 s); `Content-Length` or chunked bodies; 16 MiB body cap; typed
  errors (`OllamaNotRunning`, `Timeout`, `Status`, `Stream`, `ModelNotInstalled`, ...).
- **Config validation.** Rejected with exit status 2: invalid JSON or unknown fields, no
  rules, blank task or model, both or neither of `model`/`models`, a model listed twice in
  a chain, zero limits, duplicate `(task, max_prompt_bytes)`, a blank fallback, or a file
  over 1 MiB.

Built-in rules (used without `--config`):

| task       | max_prompt_bytes | model              | max_tokens |
|------------|------------------|--------------------|------------|
| `classify` | 4096             | `qwen2.5:1.5b`     | 256        |
| `code`     | 16384            | `qwen2.5-coder:7b` | 2048       |
| `chat`     | 8192             | `llama3.2:3b`      | 1024       |
| fallback   |                  | `llama3.1:8b`      | 4096       |

## CLI

```
ollama-router route <task> <prompt> [--config FILE] [--local-only]
ollama-router run   <task> <prompt> [--config FILE] [--base-url URL]
                                         [--connect-timeout-secs N] [--timeout-secs N]
                                         [--chat] [--system TEXT] [--stream]
                                         [--retries N] [--no-model-check] [--local-only]
```

`--local-only` leaves remote models out of the chain (a tag of `cloud`, such as
`name:cloud`, or one ending in `-cloud`) and lists each one it left out on stderr. If no
local model remains, the command exits 1. In the library, use
`Decision::without_cloud_models`.

Exit status: 0 ok, 1 runtime error (Ollama not reachable, model not installed, HTTP error),
2 usage or config error.

## Library

```rust,no_run
use ollama_router::{Client, Message, RetryPolicy, RouterConfig};
use std::time::Duration;

let decision = RouterConfig::default().route("chat", "hello");
let client = Client::new("http://127.0.0.1:11434")?
    .with_retry(RetryPolicy::new(2, Duration::from_millis(250), Duration::from_secs(2)));
let decision = client.select_installed(&decision)?; // first installed model of the chain
let reply = client.chat_stream(&decision, &[Message::user("hello")], |t| print!("{t}"))?;
# Ok::<(), ollama_router::Error>(())
```

API docs: `cargo doc --open`.

## Limitations

- No TLS, proxies, redirects or keep-alive; one request per connection.
- The fallback chain is chosen from `/api/tags` before the call. A model that is listed but
  fails at call time is reported, not retried with the next model.
- `/api/tags` also lists remote (`:cloud`) models. Unless you pass `--local-only`, a chain
  that names one may send the prompt off the machine. `--local-only` goes by the name, so a
  remote model copied under another name is not caught.
- Routing is by exact task name and prompt byte length; no token counting.
- No embeddings, tool calls or images.
- Config is JSON only.
- On Windows a refused connection takes about 2 s per attempt, so `--retries 2` can take
  several seconds before reporting that Ollama is not running.
- No benchmarks; no performance claims are made.

## Security

Report vulnerabilities privately, as described in [SECURITY.md](SECURITY.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Tests need no Ollama server: they use in-process
mock servers on `127.0.0.1`, plus fixed-seed hostile-input tests. Changes are listed in
[CHANGELOG.md](CHANGELOG.md); gate output is in
[`upgrade-evidence/gates.txt`](upgrade-evidence/gates.txt).

## Licence

Apache-2.0 (see [`LICENSE`](LICENSE)). © Chaitanya Bharath Gopu.
