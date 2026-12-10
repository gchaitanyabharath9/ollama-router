# Contributing

Issues and pull requests are welcome. Keep changes small and focused, and
add a test for any new behaviour.

## Gates

CI runs these; please run them before opening a pull request:

```
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
```

CI also runs `cargo test` on Windows and macOS, and on the minimum supported
Rust version (`rust-version` in `Cargo.toml`, currently 1.82).

## Rules for tests

- Tests must not need a running Ollama server or any network beyond
  `127.0.0.1`; use the in-process mock servers in `tests/`.
- Do not delete, weaken or `#[ignore]` an existing test to make a change pass.
- Hostile-input tests use a fixed-seed generator so failures reproduce.

## Dependencies

The crate depends only on `serde`, `serde_json` and `thiserror`. A new
dependency needs a clear reason in the pull request.
