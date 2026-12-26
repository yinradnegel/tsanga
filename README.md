# Tsanga

Lightweight portable AI runtime and verification harness in safe Rust (`#![forbid(unsafe_code)]`). Designed to amplify any local or external language model across general reasoning, structured data extraction, document/table lookup, system configuration, and sandboxed code editing without hallucinating APIs or corrupting project files.

How it works:
1. Ground prompts with incremental project scanning, `Tree-sitter` AST outlines, and compact binary API schemas (`TSCAP001`, e.g. 1,074 classes and 17,821 methods imported directly from Godot 4).
2. Enforce structured outputs via JSON Schema or token-level `%llguidance` grammars, verify edits inside an isolated `bubblewrap` sandbox (`oracle_cmd`), retry using cached KV prefixes on errors, show a diff, back up originals, and commit atomically on `[y/N]`.
3. Measure actual end-to-end gain over the bare model via `tsanga eval --ab`.

No Python runtime, Node.js, async runtime, or cloud lock-in.

## Repository Layout
- `src/`: Rust library (`lib.rs`) + thin CLI binary (`main.rs`), `Tree-sitter` AST extractors, socket HTTP/SSE client, sandboxed patch pipeline, `eval` harness
- `tests/`: end-to-end integration tests using `MockLlm`
- `examples/capsules/`: declarative capsule templates (`gdscript.cap`, `rust.cap`, `python.cap`, `blender_py.cap`, `sdk_schema_example.json`)
- `examples/eval/`: cross-domain A/B benchmark suites (`universal_suite.jsonl`, `everyday_suite.jsonl`) and fixtures
- `capsules/`: active `.cap` files at runtime (git-ignored)
- `plugins/`: external inference server binaries such as `llama-server` (git-ignored)
- `weights/`: local `.gguf` model files (git-ignored)
- `data/`: event traces (`traces/`), automatic pre-commit backups (`backups/`), and verified patch records (`verified/`)
- `run/`: local Unix socket and server log at runtime

## Quickstart (3 Steps)

### 1. Build `tsanga`
Requires stable Rust (`>= 1.88`) and a C compiler (`gcc` or `clang` for default `ast` parsers; library-only builds with `--no-default-features` require only `serde` and `serde_json`):
```bash
cargo test
cargo build --release
cp target/release/tsanga ./tsanga
```

### 2. Connect any model
`tsanga` speaks `/v1/chat/completions` over a local Unix socket or TCP.

* **Local GGUF via `llama.cpp`** (build with `-DGGML_VULKAN=ON -DLLAMA_LLGUIDANCE=ON -DLLAMA_BUILD_SERVER=ON`, place `llama-server` in `plugins/llama-vulkan/`, and put any `.gguf` in `weights/`):
```ini
# config.local.conf (git-ignored)
model_path = weights/MiniCPM5-2B-Q4_K_M.gguf
api_compat = llama
thinking_param = enable_thinking
```
*(For non-thinking models, set `thinking_param = none` and `min_p = 0.05`.)*

* **External OpenAI-compatible server** (`llama-server`, `ollama`, `vllm`, `sglang`, etc.): set `endpoint = tcp://127.0.0.1:PORT`, `api_compat = openai`, and `model_name = <model_id>` (plus optional `api_key`) in `config.local.conf`. `tsanga` attaches via `/health`, `/v1/models`, or `/` without spawning a server.

### 3. Enable a capsule
Copy a template from `examples/capsules/` into `capsules/` and register its tool in `config.local.conf`:
```bash
cp examples/capsules/python.cap capsules/python.cap
echo "tool.python = python3" >> config.local.conf
./tsanga --caps
```

For Godot 4, also compile the binary API schema directly from your Godot executable:
```bash
cp examples/capsules/gdscript.cap capsules/gdscript.cap
echo "tool.godot = /path/to/Godot_v4_linux.x86_64" >> config.local.conf
./tsanga --import-api godot godot godot4.cap
```

Or compile any custom SDK from JSON (see `examples/capsules/sdk_schema_example.json`):
```bash
./tsanga --import-api json examples/capsules/sdk_schema_example.json my_sdk.cap
```

## CLI Reference
- `./tsanga`: interactive REPL (`/fast`, `/deep`, `/paste`, `/caps`, `/stats`, `/clear`, `/exit`)
- `./tsanga -p "prompt"`: single non-interactive query (when piped, `[think]` goes to `stderr` and final answer to `stdout`)
- `--fast` / `--deep`: toggle thinking mode (`fast` disables `enable_thinking`; `deep` enables it and raises `max_tokens_deep`)
- `--project <dir>`: attach project directory for AST context, text outline, and `RepoMap`
- `--capsule <name>`: load one or more capsules (repeatable; accepts names in `capsules/` or relative `.cap` paths)
- `--patch`: dry-run line-range JSON edits, run sandbox + static/engine checks, print colored diff (0 bytes written to project)
- `--apply` / `--yes`: commit verified edits after `[y/N]` confirmation (`--yes` skips prompt), backing up originals to `data/backups/`
- `--map <dir>`: print compressed `RepoMap` without starting an LLM
- `--api <ClassName>`: inspect class methods, constructors, properties, constants, and signals from binary capsules
- `--import-api <kind> <src> <out.cap>`: compile `godot` or `json` SDK schema into `TSCAP001`
- `--caps`: list detected backends, AST grammars, capsules, and configured tools
- `--schema <file|json>`: enforce arbitrary JSON Schema output via `response_format` and validate locally
- `./tsanga eval <suite.jsonl> [--ab] [--out r.json]`: run repeatable benchmark tasks or paired Bare vs Tsanga A/B comparisons
- `--model <path>` / `--root <dir>` / `--no-trace` / `--replay <file>`: runtime overrides and trace replay

## Writing Your Own Capsule
Text `.cap` files configure scanning, syntax checks, and oracle commands without editing Rust:
- `extensions`: source extensions parsed by `Tree-sitter`
- `sandbox_exts`, `sandbox_files`: project files copied into the temp sandbox
- `meta_file`, `meta_sections`: optional INI metadata sections injected into `RepoMap`
- `header_ext`, `header_prefixes`: optional non-code file line extractor (such as scene node trees)
- `func_prefix`, `inherit_prefix`, `comment_prefix`, `self_keyword`, `annotation_prefix`, `decl_keywords`, `builtin_calls`: syntax rules
- `oracle_cmd`, `oracle_per_file_ext`, `oracle_trigger_ext`, `oracle_errors`: verification command and error markers
- `output_schema`: optional JSON Schema path loaded automatically with the capsule
- `system_rules`: prompt rules loaded when the capsule is active

## Measured Baseline & Security Boundaries
* **Measured on `i3-10105F` + `GTX 1650 (4 GB, Vulkan)` with `MiniCPM5-2B-Q4_K_M`:**
  * `tsanga` release binary: ~3.7 MB (`strip`, `thin LTO`, `panic = "abort"`).
  * Generation speed (`~65-70 tok/s`) comes from external `llama-server`; `tsanga` keeps orchestration overhead low and reuses KV prompt prefixes (`cache_n` follow-up prompt eval ~250-420 ms).
  * `universal_suite.jsonl` (18 tasks across instructions, >24 KB retrieval, math/logic, tool/log triage, Python/Rust patches): `--fast` `4/18 (22.2%)` bare -> `14/18 (77.8%)` Tsanga (`+55.6 pp`); `--deep` `4/18 (22.2%)` bare -> `15/18 (83.3%)` Tsanga (`+61.1 pp`).
  * `everyday_suite.jsonl` (12 zero-code everyday tasks including Cyrillic >27 KB lookup, budget CSV, cross-file contradiction, finance, scheduling, timezones, `df -h`): `--fast` `4/12 (33.3%)` bare -> `11/12 (91.7%)` Tsanga (`+58.3 pp`); `--deep` `4/12 (33.3%)` bare -> `10/12 (83.3%)` Tsanga (`+50.0 pp`).
  * EvalPlus subset (`v0.6`, 25 tasks, single-pass `--deep` `pass@1`): `21/25 (84.0%)` on HumanEval and `20/25 (80.0%)` on HumanEval+.
* **Security boundaries:**
  * Rust core forbids `unsafe` (`#![forbid(unsafe_code)]`), blocks `..` and symlink traversal, sets `0o700` on `run/`, strips common API key env vars from oracle subprocesses, and executes `oracle_cmd` directly without a shell (requiring `{tool:<name>}` to be explicitly configured in local config).
  * On Linux, `sandbox_mode = auto` (or `bwrap`) wraps `oracle_cmd` in `bubblewrap` (`--unshare-net`, read-only system libs, optional comma-separated `sandbox_ro_binds` in `config.conf`/`config.local.conf`, hidden `/home`, writable access restricted to the temp sandbox). When `bwrap` is not installed (or on non-Linux), `oracle_cmd` runs with standard OS user permissions; `tree-sitter` also compiles C parser code. Run `--project` and capsules only on repositories and `.cap` files you trust.

## License
[MIT](LICENSE). Transitive crates in `Cargo.lock` use permissive licenses (`MIT`, `Apache-2.0`, `BSL-1.0`, `Zlib`, `Unlicense`).
