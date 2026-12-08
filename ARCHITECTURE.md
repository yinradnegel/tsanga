# Tsanga Architecture

## Principles
- Engine-agnostic portable runtime in a single folder; all paths resolve relative to the executable or `--root`.
- Zero hidden runtime bloat: pure safe Rust (`#![forbid(unsafe_code)]`), no Python, no async runtime, no TLS stack in core.
- Declarative environment isolation: the Rust core contains no hardcoded engines, languages, or paths. Tools, metadata rules, AST scanners, and verification commands are loaded from `config.conf`, `config.local.conf`, and `.cap` capsules.
- Sandboxed verification before write: candidate edits are patched inside a disposable sandbox, checked against static `TSCAP001` schemas and user-configured `{tool:<name>}` oracles, shown as a diff, backed up, and written atomically only upon confirmation.

## Core Modules (`core/src/`)
- `main.rs` — CLI argument dispatch, signal handler, bootstrap.
- `cli.rs` — terminal REPL (`rustyline`), piped stdin/stderr separation, two-phase verified repair loop, diff confirmation.
- `config.rs` — `key = value` loader (`config.conf` + `config.local.conf`), bounds validation, generic `tool.<name>` registry.
- `platform/mod.rs` — OS boundary, `0o700` Unix socket directory, loopback TCP fallback, worker process guard.
- `abi/` — core types (`mod.rs`), rotating JSONL event traces (`bus.rs`), runtime capability probe (`capabilities.rs`).
- `brain/` — `BrainEngine` dispatch, byte-budgeted history trimmer (`mod.rs`), HTTP/SSE + non-streaming JSON client (`llama_http.rs`).
- `context/` — incremental `mtime`-cached project scanner driven by `ScanRules` (`mod.rs`) and `Tree-sitter` AST signature extractor (`treesitter.rs`).
- `capsule/` — binary `TSCAP001` API schema (`api_schema.rs`), Godot/JSON schema importers (`importers.rs`), declarative capsule loader and `%llguidance` grammar builder (`mod.rs`).
- `hands/` — path traversal & symlink checks, tab/space normalization, atomic backup commit (`mod.rs`), and capability-gated sandbox oracle runner (`oracle.rs`).
- `flywheel/` — verified dataset writer (`data/verified/verified.jsonl`).
