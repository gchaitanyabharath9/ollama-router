# Architecture

| File | Role |
| :--- | :--- |
| `src/main.rs` | CLI: `route` (no network) and `run` |
| `src/lib.rs` | public exports; `#![forbid(unsafe_code)]` |
| `src/config.rs` | rules, fallback, config validation, routing to a `Decision` |
| `src/client.rs` | HTTP client on `std::net` for `/api/generate`, `/api/chat`, `/api/tags` |
| `src/ndjson.rs` | incremental NDJSON parser for streamed answers |

## Flow of `run`

1. Load the rules and route the task and prompt size to a model chain and `max_tokens`.
2. With `--local-only`, leave remote (`cloud`-tagged) model names out of the chain.
3. Unless `--no-model-check` is given, read `/api/tags` and take the first installed model.
4. Call Ollama, optionally streaming.

## Bounds and limits

- Plain `http://` only; no TLS, proxy or redirect support.
- Connect timeout and one overall deadline per response.
- Size caps: 16 MiB body, 1 MiB NDJSON line, 1 MiB config file.
- Only a refused connection is retried, so a request is not sent twice.
