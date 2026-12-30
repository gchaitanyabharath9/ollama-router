# AGENTS.md

Rule-based router that picks an Ollama model per task. Rust library and CLI, Rust 1.82 or newer.

## Build, test, lint

```sh
cargo build
cargo test --locked
cargo fmt --check
cargo clippy --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked
```

## Layout

- `src/`: library and CLI. `tests/`: CLI, HTTP, feature and hostile-input tests.
- `rules.example.json`: example routing rules. `upgrade-evidence/`: recorded gate output.
- `.github/workflows/`: CI, CodeQL and Scorecard.

## Scanning

- `cargo deny --locked check advisories` (run by CI).
- CodeQL and OpenSSF Scorecard run from `.github/workflows/`.

The tools used for the last recorded scan are listed in [SECURITY.md](SECURITY.md).

A clean run shows that no known pattern was found, not that the code has no flaws.

## Rules for AI agents

- Tests must not need a running Ollama server or any network beyond `127.0.0.1`.
- A new dependency needs a clear reason; today there are `serde`, `serde_json`, `thiserror`.
- Do not delete, weaken or `#[ignore]` an existing test to make a change pass.
- Do not edit `LICENSE`. Do not commit or print secrets.
- Keep LF line endings (`.gitattributes`).
- Put only numbers and claims that a command or file in this repository supports.
- Commit, push, publish or merge only when the maintainer asks.
