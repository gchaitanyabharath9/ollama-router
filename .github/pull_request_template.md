## What and why

## Checks

- [ ] `cargo fmt --check`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo test` (no test needs a running Ollama or network beyond `127.0.0.1`)
- [ ] `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps`
- [ ] New behaviour has a test; no existing test was removed or ignored
- [ ] README / CHANGELOG updated if user-visible behaviour changed
