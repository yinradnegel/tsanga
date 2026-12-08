# Tsanga

Portable, modular local AI runtime and verification harness in pure safe Rust (`#![forbid(unsafe_code)]`).

This repository contains **only the clean core skeleton** — no bundled weights, no prebuilt inference servers, and no engine-specific capsules. You plug in any compatible local or remote model and any declarative `.cap` capsule for your own toolchain.

## Build
Requirements: Rust stable (`rustc >= 1.85`, edition 2024) and a C compiler (`gcc` or `clang`) for `tree-sitter` grammars.

```bash
cd core
cargo test
cargo build --release
cp target/release/tsanga ../tsanga
```

## Installing Any AI Model

`Tsanga` is model-agnostic and speaks the OpenAI-compatible `/v1/chat/completions` protocol over a local Unix socket (`unix://...`) or TCP (`tcp://127.0.0.1:...`).

### Option 1: Local GGUF via `llama.cpp` (CPU AVX2 or Vulkan GPU)
1. Build `llama.cpp` with Vulkan (no CUDA toolkit required) and native `LLGuidance` grammar support:
```bash
git clone --depth 1 https://github.com/ggml-org/llama.cpp.git
cmake -S llama.cpp -B llama.cpp/build -G Ninja -DCMAKE_BUILD_TYPE=Release \
  -DGGML_VULKAN=ON -DLLAMA_LLGUIDANCE=ON -DLLAMA_BUILD_SERVER=ON
cmake --build llama.cpp/build -j --target llama-server
```
2. Copy `llama-server` and its shared libs into `plugins/llama-vulkan/` (or point `server_bin` in `config.local.conf` to your existing `llama-server` binary).
3. Download any `.gguf` model into `weights/` (for example `MiniCPM5-2B`, `Qwen3.5`, `LFM3-1.7B`, `Ling-3.0-tiny`) and set it in git-ignored `config.local.conf`:
```ini
model_path = weights/your-model.gguf
gpu_layers = 99
ctx_size = 4096
thinking_param = enable_thinking
temperature_fast = 0.7
temperature_deep = 0.9
min_p = 0.0
```
*(For non-thinking models, set `thinking_param = none` and `min_p = 0.05`.)*

### Option 2: Any External OpenAI-Compatible Endpoint
Point `endpoint = tcp://127.0.0.1:PORT` in `config.local.conf` to any already-running local runner (`llama-server`, `kinetic`, `ollama`, `vllm`) — `tsanga` detects `/health` and connects directly without spawning a child server.

## Creating Any Capsule (`.cap`)

Capsules live in `capsules/` and keep the Rust core 100% decoupled from your tools. There are two kinds:

### 1. Declarative Language / Environment Capsules (Plain Text `.cap`)
Define file scanning rules, syntax guards, and sandbox oracle commands without touching Rust:

```ini
name = my_lang
extensions = py
sandbox_exts = py,toml
sandbox_files = pyproject.toml
func_prefix = def
inherit_prefix = class
comment_prefix = #
self_keyword = self
oracle_cmd = {tool:python} -m py_compile {file}
oracle_per_file_ext = py
oracle_errors = SyntaxError:,IndentationError:,Error:
system_rules = Write clean typed Python 3.12 code.
```

Map the required tool explicitly in your local `config.local.conf`:
```ini
tool.python = python3
```

**Security rule:** `oracle_cmd` must invoke a `{tool:<name>}` key explicitly approved in your `config.conf` / `config.local.conf`, executed directly without a shell. Never load unreviewed `.cap` files or untrusted repositories whose build scripts/tools execute code.

### 2. Binary API Capsules (`TSCAP001`)
Import any SDK API from a clean JSON schema (classes, inheritance, methods, argument bounds, signals, properties, constants, constructors, utility functions):

```bash
./tsanga --import-api json path/to/sdk_schema.json my_sdk.cap
```

Or import directly from a Godot 4 binary (`tool.godot` set in `config.local.conf`):
```bash
./tsanga --import-api godot godot godot4.cap
```

## Usage
```bash
./tsanga --caps
./tsanga                                 # Free-chat mode (no capsules required)
./tsanga --map /path/to/project          # Print Tree-sitter AST map
./tsanga --api ClassName                 # Inspect binary API capsule
./tsanga --project /path/to/proj --capsule my_sdk --capsule my_lang --patch -p "Task"
./tsanga --project /path/to/proj --capsule my_sdk --capsule my_lang --patch --apply -p "Task"
```

## Verified Reference Numbers (Local Baseline)
Tested on `i3-10105F` + `GTX 1650 (4 GB, Vulkan)` with `MiniCPM5-2B-Q4_K_M`:
- **Release binary:** ~3.3 MB (`strip`, `thin LTO`, `panic = "abort"`)
- **Inference speed:** ~65-70 tok/s (`cache_n` prefix reuse ~250-420 ms)
- **EvalPlus subset (first 25 tasks, `--deep`):** HumanEval pass@1 `21/25 (84.0%)`, HumanEval+ pass@1 `20/25 (80.0%)`

## License
Core source code is licensed under [MIT](LICENSE). Transitive crates in `core/Cargo.lock` are permissive open-source (`MIT`, `Apache-2.0`, and `BSL-1.0` for `clipboard-win` on Windows targets). Model weights and external tools are governed by their respective licenses.
