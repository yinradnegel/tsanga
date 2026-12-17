# Tsanga

Small local AI coding agent in safe Rust (`#![forbid(unsafe_code)]`) built around one practical goal: make 1.5B-4B models on consumer hardware write valid edits without hallucinating APIs or breaking your project.

It works in two layers:
1. Compile your engine or SDK API into a compact binary schema (`TSCAP001`, e.g. 1,074 classes and 17,821 methods dumped straight from a Godot 4 binary).
2. Constrain edits with token-level `%llguidance` grammars, stage patches in an isolated sandbox, run your real compiler/engine check (`oracle_cmd`), retry using cached KV prefixes on errors, show a diff, back up originals, and write only after `[y/N]`.

No Python runtime, Node.js, async runtime, or cloud lock-in.

## Repository Layout
- `core/`: Rust source, `Tree-sitter` AST extractors, socket HTTP/SSE client, sandboxed patch pipeline
- `examples/capsules/`: ready-to-copy declarative capsule templates (`gdscript.cap`, `rust.cap`, `python.cap`, `blender_py.cap`, `sdk_schema_example.json`)
- `capsules/`: active `.cap` files at runtime (git-ignored)
- `plugins/`: external inference server binaries such as `llama-server` (git-ignored)
- `weights/`: local `.gguf` model files (git-ignored)
- `data/`: event traces (`traces/`), automatic pre-commit backups (`backups/`), and verified patch records (`verified/`)
- `run/`: local Unix socket and server log at runtime

## Quickstart (3 Steps)

### 1. Build `tsanga`
Requires stable Rust (`>= 1.85`) and a C compiler (`gcc` or `clang` for `tree-sitter` parsers):
```bash
cargo test --manifest-path core/Cargo.toml
cargo build --release --manifest-path core/Cargo.toml
cp core/target/release/tsanga ./tsanga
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

* **External OpenAI-compatible server** (`llama-server`, `kinetic`, `ollama`, `vllm`, etc.): set `endpoint = tcp://127.0.0.1:PORT` and `api_compat = openai` in `config.local.conf`. `tsanga` attaches via `/health` without spawning a server.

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
- `--project <dir>`: attach project directory for `Tree-sitter` AST context and `RepoMap`
- `--capsule <name>`: load one or more capsules (repeatable)
- `--patch`: dry-run line-range JSON edits, run sandbox + static/engine checks, print colored diff (0 bytes written to project)
- `--apply` / `--yes`: commit verified edits after `[y/N]` confirmation (`--yes` skips prompt), backing up originals to `data/backups/`
- `--map <dir>`: print compressed `Tree-sitter` `RepoMap` without starting an LLM
- `--api <ClassName>`: inspect class methods, constructors, properties, constants, and signals from binary capsules
- `--import-api <kind> <src> <out.cap>`: compile `godot` or `json` SDK schema into `TSCAP001`
- `--caps`: list detected backends, AST grammars, capsules, and configured tools
- `--schema <file|json>`: enforce arbitrary JSON Schema output via `response_format` and validate locally
- `./tsanga eval <suite.jsonl> [--out r.json]`: run repeatable benchmark tasks (JSON assertions, substring checks, schemas, or sandboxed patch oracles)
- `--model <path>` / `--root <dir>` / `--no-trace` / `--replay <file>`: runtime overrides and trace replay

## Writing Your Own Capsule
Text `.cap` files configure scanning, syntax checks, and oracle commands without editing Rust:
- `extensions`: source extensions parsed by `Tree-sitter`
- `sandbox_exts`, `sandbox_files`: project files copied into the temp sandbox
- `meta_file`, `meta_sections`: optional INI metadata sections injected into `RepoMap`
- `header_ext`, `header_prefixes`: optional non-code file line extractor (such as scene node trees)
- `func_prefix`, `inherit_prefix`, `comment_prefix`, `self_keyword`, `annotation_prefix`, `decl_keywords`, `builtin_calls`: syntax rules
- `oracle_cmd`, `oracle_per_file_ext`, `oracle_trigger_ext`, `oracle_errors`: verification command and error markers
- `system_rules`: prompt rules loaded when the capsule is active

## Measured Baseline & Security Boundaries
* **Measured on `i3-10105F` + `GTX 1650 (4 GB, Vulkan)` with `MiniCPM5-2B-Q4_K_M`:**
  * `tsanga` release binary: ~3.4 MB (`strip`, `thin LTO`, `panic = "abort"`).
  * Generation speed (`~65-70 tok/s`) comes from external `llama-server`; `tsanga` keeps orchestration overhead tiny and reuses KV prompt prefixes (`cache_n` follow-up prompt eval ~250-420 ms).
  * EvalPlus subset (first 25 tasks, single-pass `--deep` `pass@1`): `21/25 (84.0%)` on HumanEval and `20/25 (80.0%)` on HumanEval+.
* **Security reality check:**
  * Rust core forbids `unsafe` (`#![forbid(unsafe_code)]`), blocks `..` and symlink traversal, sets `0o700` on `run/`, strips common API key env vars from oracle subprocesses, and executes `oracle_cmd` directly without a shell (requiring `{tool:<name>}` to be explicitly configured in your local config).
  * On Linux, `sandbox_mode = auto` (or `bwrap`) wraps `oracle_cmd` in `bubblewrap` (`--unshare-net`, read-only system libs, hidden `/home`, writable access restricted to the temp sandbox). When `bwrap` is not installed (or on non-Linux), `oracle_cmd` runs with standard OS user permissions; `tree-sitter` also compiles C parser code. Run `--project` and capsules only on repositories and `.cap` files you trust.

## License
[MIT](LICENSE). Transitive crates in `core/Cargo.lock` use permissive licenses (`MIT`, `Apache-2.0`, `BSL-1.0`, `Zlib`, `Unlicense`).
