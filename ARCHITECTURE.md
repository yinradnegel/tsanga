# Tsanga Architecture

## Principles
- Engine-agnostic, domain-agnostic portable runtime in a single folder; all paths resolve relative to the executable or `--root`.
- Zero hidden runtime bloat: pure safe Rust (`#![forbid(unsafe_code)]`), no Python, no async runtime, no TLS stack in core.
- Parnas information-hiding decomposition & strict acyclic dependency graph: each module encapsulates one technical decision (`llm`, `index`, `sdk`, `policy`, `patch`, `sandbox`, `trace`), and the library kernel (`src/lib.rs`) never depends on terminal UI (`cli.rs`).
- Sandboxed verification before write: candidate edits are patched inside a disposable sandbox, checked against static `TSCAP001` schemas, invariant guards, and user-configured `{tool:<name>}` oracles, shown as a diff, backed up, and written atomically only upon confirmation.

## Core Modules (`src/` + `tests/`)
- `lib.rs` — reusable library kernel (`#![forbid(unsafe_code)]`, decoupled from terminal I/O).
- `types.rs` — core message, request, response, stats, and error types.
- `config.rs` — atomic `key = value` loader (`config.conf` + `config.local.conf`), bounds validation, generic `tool.<name>` registry.
- `llm/` — `LlmClient` port trait (`mod.rs`), token-budgeted history trimmer, HTTP/SSE wire decoder (`sse.rs`), and server/endpoint client (`http.rs`).
- `index/` — incremental `mtime`-cached project scanner (`mod.rs`), metadata/outline extractors (`outline.rs`), BM25 line-window chunk retriever (`bm25.rs`), and `Tree-sitter` AST signature extractor (`ast.rs`).
- `sdk/` — bounded `TSCAP001` API schema & query selector (`mod.rs`), Godot/JSON schema importers (`import_godot.rs`, `import_json.rs`), and static call checker (`call_check.rs`).
- `policy/` — declarative `.cap` profile loader (`mod.rs`), JSON Schema validator (`json_schema.rs`), and `%llguidance` grammar builder (`grammar.rs`).
- `patch/` — `PatchProposal` types, path traversal & symlink checks, base/tab/space indentation normalization, atomic backup commit (`mod.rs`), and anti-cheat invariants (`invariants.rs`).
- `sandbox/` — local Unix `0o700` / TCP transport and worker process guard (`mod.rs`), plus capability-gated `bwrap` oracle runner (`bwrap.rs`).
- `runtime/` — session & context assembler (`mod.rs`), single-turn & two-phase DCCD schema runner (`turn.rs`), and verified patch repair loop (`repair.rs`).
- `trace/` — rotating JSONL event traces (`mod.rs`), runtime capability probe (`probe.rs`), and verified dataset log (`verified.rs`).
- `eval/` — deterministic benchmark runner (`mod.rs`) and paired Bare vs Tsanga A/B comparison suite (`ab.rs`).
- `main.rs` + `cli.rs` — thin terminal REPL (`rustyline`), piped stdin/stderr separation, and CLI dispatch.
- `tests/` — mock-backed end-to-end integration tests for DCCD, repair loop, and A/B eval.
