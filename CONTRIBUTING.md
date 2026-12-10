# Contributing

PRs welcome. Before submitting, run the same gates as CI:

```
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Tests must not need a running Ollama server or any network access beyond `127.0.0.1`.
