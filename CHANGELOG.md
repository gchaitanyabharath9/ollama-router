# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
uses [Semantic Versioning](https://semver.org/) (0.x: minor versions may
break the API).

## [Unreleased]

### Fuzzing

- Added cargo-fuzz targets, run on pull requests and nightly.

### Security scan, 2026-12-29 (not released)

- fix(security): address the 2026-12-28 scan findings (#23)
- build(deps): bump the github_actions group with 4 updates (#24)


## [0.4.0] - 2026-12-27

### Added

- Per-route `options` in the JSON config (for example `temperature`, `num_ctx`), forwarded to Ollama. Library: `RouterConfig::from_json_with_options`, `load_with_options`, `RouteOptions` and `Client::with_options`.
- `--local-only` (library: `Decision::without_cloud_models`) leaves remote `:cloud` models out of the fallback chain and reports each one.
- CI: CodeQL analysis of the Rust code on pull requests, pushes to main and weekly.

## [0.3.1] - 2026-12-24

No change to the library or its behavior; you can skip this release if you are on 0.3.0.

### Changed

- README: install from crates.io (`cargo install ollama-router`) and status badges. The README shipped with 0.3.0 still said nothing was published and installed from git.

## [0.3.0] - 2026-12-10

### Changed

- Renamed from `ollama-rust-router` to `ollama-router` (repository, package). GitHub redirects the old repository URL.

### Added

- `/api/chat` with a messages array: `Client::chat`, CLI `run --chat` and
  `--system TEXT`.
- Streaming (`"stream": true`) for generate and chat: `Client::generate_stream`,
  `Client::chat_stream`, CLI `--stream`. The body is read as it arrives and
  parsed by the new incremental `NdjsonParser`.
- `/api/tags`: `Client::list_models` and `Client::select_installed`, which keeps
  the first installed model of a rule's chain. The CLI does this check before
  each `run` unless `--no-model-check` is given.
- Model chains in rules: `"models": [primary, fallback, ...]` as an
  alternative to `"model"`. `Decision` gains `candidates`.
- `RetryPolicy`: bounded exponential backoff (at most 10 retries) on
  connection refused only. The library default is no retries; the CLI
  defaults to `--retries 2`.
- Fixed-seed hostile-input tests (10,000 cases per entry point).
- API docs for every public item, CI on Linux, Windows and macOS, an MSRV
  job (1.82) and a `cargo doc` job.

### Changed

- `Rule.model` became `Rule.models` (`Rule::model()` returns the primary).
- New `Error` variants: `Stream`, `ModelNotInstalled`.
- `route` output JSON includes `candidates`.

## [0.2.0] - 2026-12-10 (not tagged)

### Changed

- Rewrite. The previous code was a placeholder; 0.2.0 is the first version
  that routes and calls Ollama.

### Added

- Rule-based routing by exact task name and prompt byte length, built-in
  rules, JSON config with validation (1 MiB limit, unknown fields rejected).
- Minimal blocking HTTP/1.1 client over `std::net::TcpStream` for
  `POST /api/generate` (`stream: false`): plain `http://` only, connect
  timeout and one overall response deadline, `Content-Length` and chunked
  bodies, 16 MiB body cap, typed errors.
- CLI: `route` (prints the decision as JSON) and `run`.
- Unit tests and mock-server tests; no real Ollama needed.

[Unreleased]: https://github.com/gchaitanyabharath9/ollama-router/compare/v0.4.0...HEAD
[0.4.0]: https://github.com/gchaitanyabharath9/ollama-router/releases/tag/v0.4.0
[0.3.1]: https://github.com/gchaitanyabharath9/ollama-router/releases/tag/v0.3.1
[0.3.0]: https://github.com/gchaitanyabharath9/ollama-router/releases/tag/v0.3.0
