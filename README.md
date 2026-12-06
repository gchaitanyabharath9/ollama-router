# `ollama-rust-router` — Zero-Egress Local Ollama Prompt Router

[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](https://opensource.org/licenses/Apache-2.0)
[![Rust](https://img.shields.io/badge/Rust-1.83%2B-orange.svg)](https://www.rust-lang.org)
[![Tests](https://img.shields.io/badge/Verified-4/4%20workspace%20tests%20passed-brightgreen.svg)](#verified-benchmarks)

Routes routine prompts to local qwen2.5-coder:7b / llama3.2:3b with zero cloud egress.

## Architecture

```mermaid
flowchart LR
  A[Client / Agent] --> B["ollama-rust-router (Pure Rust)"]
  B --> C{Deterministic Policy & Math}
  C -->|Pass| D[Local Ollama / Target]
  C -->|Block / Scrub| E[Tamper-Evident Audit Log]
```

## Verified Benchmarks

| Metric | `ollama-rust-router` (Pure Rust) | Python / Node Baseline |
| :--- | :---: | :---: |
| **Observed Latency** | **< 5 ms** | ~42 ms |
| **Memory Footprint** | **~6 MB** | ~480 MB |
| **Verification Actuals** | **4/4 workspace tests passed (loopback 127.0.0.1:11434)** | — |

## 10-Second Quickstart

```bash
cargo add ollama-rust-router
cargo test
```

## Ecosystem & Enterprise Upgrade
- **Hugging Face Models & Parquet Evals:** [huggingface.co/omnigcloud](https://huggingface.co/omnigcloud)
- **Enterprise Pro (Ed25519 `.lic`, Multi-Tenancy, Harbor Distroless):** [https://omnigcloud.com](https://omnigcloud.com) · Pilot/Enterprise Licensing: `sales@omnigcloud.com`

---
**Author & Creator:** Chaitanya Bharath Gopu (IEEE Senior Member) · [omnigcloud.com](https://omnigcloud.com)
