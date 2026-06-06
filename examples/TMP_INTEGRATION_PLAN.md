# TMP ↔ antigravity-sdk-rust — Examples Integration Plan

**Audience:** an executing agent. Do the steps in order. All paths are absolute or anchored to a stated file. Verify each phase's acceptance criteria before moving on.

---

## 0. Context you must internalize first

Two example crates are involved, and they are **architecturally different**:

| Example | Build target | Runs TMP? | Role |
|---|---|---|---|
| `examples/agent_server` | **native** bin (`src/main.rs`) | **YES** | Builds & runs the `Agent`; owns localharness + tools + MCP. This is the ONLY place TMP code executes. |
| `examples/leptos_ssr_axum` | **`wasm32-wasip2` `cdylib`** (Spin/WASI) | **NO** | Browser chat UI. Talks to `agent_server` over HTTP/SSE. Cannot open sockets or link `tmp-core`. |

**Hard rule:** Do **NOT** add `tmp-core` (or any std-fs/process crate) as a dependency of `leptos_ssr_axum`. It targets `wasm32-wasip2` and will fail to compile. Its TMP work is **UI-rendering only** (Section 5).

**Tool Mapping Protocol (TMP)** maps a natural-language intent → a verified, fail-closed CLI command, then runs it with output shaping. We expose it to the antigravity agent as **two tools**: `tmp_resolve` (intent → command) and `tmp_run` (execute the resolved command). The model calls them through the *existing* tool-call loop — we are not replacing tool calling, we are adding grounded tools.

We ship **both phases**, coexisting:
- **Phase A (MCP):** wire TMP's MCP server (`tmp agent mcp`) into `agent_server` via `McpServerConfig::Stdio`. ~config only. Validates UX, matches Claude-Desktop parity.
- **Phase B (native):** in-process `Tool` impls in `agent_server` calling `tmp-core` directly via a **relative path** dependency. Lower latency, curated 2-tool surface, full output shaping.

Both can be enabled behind env flags so they don't double-register the same tool names.

---

## 1. Repository layout & the relative path (verified)

```
/Volumes/goldcoders/
├── antigravity-sdk-rust/          # this repo
│   └── examples/
│       ├── agent_server/          # native — TMP runs here
│       └── leptos_ssr_axum/       # wasm — UI only
└── tool-mapping-protocol/         # TMP repo
    ├── tmp-core/                  # library (resolve/run/compile/context)
    ├── tmp/                       # `tmp` binary (CLI + `agent mcp`)
    └── crates/tmp-mcp/            # MCP server lib
```

From `examples/agent_server/Cargo.toml`, the relative path to `tmp-core` is:

```
../../../tool-mapping-protocol/tmp-core
```

(`..`=examples, `../..`=antigravity-sdk-rust, `../../..`=goldcoders, then `tool-mapping-protocol/tmp-core`.) **Verify** before editing:

```bash
test -f /Volumes/goldcoders/antigravity-sdk-rust/examples/agent_server/../../../tool-mapping-protocol/tmp-core/Cargo.toml && echo OK
```

---

## 2. Prerequisites (run once, before either phase)

TMP resolution reads JSON schemas from a config dir. Both phases need schemas; Phase A also needs the `tmp` binary built.

**Schemas location (verified):** `tmp_core::config::default_config_path()` resolves to `~/.config/tmp/config.toml`, and resolution reads schemas from the sibling `~/.config/tmp/schemas/` directory (`compile.rs:52-55`, `resolve.rs`). Override the whole config dir with the `TMP_CONFIG_DIR` env var (`config.rs:52`) — when set, schemas are read from `$TMP_CONFIG_DIR/schemas/`.

**Populate schemas** with `tmp init` (CLI `Init` subcommand: *"Download curated schemas and set up configuration"*, `tmp/src/main.rs:20-21`):

```bash
cd /Volumes/goldcoders/tool-mapping-protocol
cargo build -p tmp                      # produces target/debug/tmp (CLI + `agent mcp`)
./target/debug/tmp init                 # downloads curated schemas → ~/.config/tmp/schemas/
ls ~/.config/tmp/schemas/               # expect *.json schema files (e.g. cargo.json, git.json)
./target/debug/tmp resolve "run the tests"   # sanity: should print a command, not a NoMatch error
```

> If you must keep schemas project-local (not in `$HOME`), set `TMP_CONFIG_DIR=/some/dir` for `tmp init` AND export the same `TMP_CONFIG_DIR` for the `agent_server` process so native/MCP resolution sees them. Otherwise the default `~/.config/tmp/` is fine.

Record the built binary path for Phase A:
```
/Volumes/goldcoders/tool-mapping-protocol/target/debug/tmp
```

---

## 3. Phase A — MCP wiring in `agent_server` (config only)

### 3.1 Edit `examples/agent_server/src/main.rs`

The agent is built in `build_session()` (starts ~line 254). The builder chain ends at `.allow_all()` (line 361). `McpServerConfig` lives in `antigravity_sdk_rust::types`. Add it to the existing `use` (line 37-42) import list:

```rust
use antigravity_sdk_rust::types::{
    // ...existing...
    McpServerConfig,
};
```

Inside `build_session`, **before** `.allow_all()` in the builder chain (i.e. insert into the chain at line ~356, alongside `.hook(hook)`), conditionally add the TMP MCP server:

```rust
// --- TMP via MCP (Phase A). Enabled when TMP_MCP=1 and TMP_BIN is set. ---
let tmp_mcp = std::env::var("TMP_MCP").ok().as_deref() == Some("1");
let tmp_bin = std::env::var("TMP_BIN")
    .unwrap_or_else(|_| "tmp".to_string()); // falls back to PATH
```

Then in the builder chain (these methods are on `AgentBuilder<NoPolicies>`, so they MUST precede `.allow_all()`):

```rust
let mut b = base
    .app_data_dir(&config.app_data_dir)
    .default_model(model_name)
    .gemini_config(gemini_cfg)
    .hook(hook)
    .capabilities(capabilities)
    .system_instructions(SystemInstructions::Custom(CustomSystemInstructions { text: system_text }));

if tmp_mcp {
    b = b.mcp_server(McpServerConfig::Stdio {
        name: "tmp".into(),
        command: tmp_bin.clone(),
        args: vec!["agent".into(), "mcp".into()],
        // Expose only the safe surface; omit schema-generation tools for now.
        enabled_tools: Some(vec![
            "tmp_resolve".into(),
            "tmp_run".into(),
            "tmp_list_schemas".into(),
        ]),
        disabled_tools: None,
    });
}

let agent: Agent<Started> = b
    .allow_all()
    .build()
    .start()
    .await
    .map_err(|e| anyhow::anyhow!("Failed to start agent for session {session_id}: {e}"))?;
```

> Note: the current code assigns the chain directly to `agent`. Refactor to the intermediate `let mut b = ...` shown above so the conditional `.mcp_server()` compiles under the type-state builder. Keep `.allow_all().build().start()` as the tail.

### 3.2 Run Phase A

```bash
cd /Volumes/goldcoders/antigravity-sdk-rust/examples/agent_server
GEMINI_API_KEY=... \
TMP_MCP=1 \
TMP_BIN=/Volumes/goldcoders/tool-mapping-protocol/target/debug/tmp \
cargo run
```

### 3.3 Phase A acceptance
- Server boots; logs show the harness discovering MCP server `tmp`.
- A chat prompt like *"use tmp to resolve how to run the tests, then run it"* produces tool-call steps named `tmp_resolve` / `tmp_run` (they arrive over the existing SSE `tool_start`/`tool_result` events).
- No regression: with `TMP_MCP` unset, behavior is identical to today.

**Gotcha:** the harness spawns the MCP process with the harness's cwd, not the session workspace. `tmp_resolve`/`tmp_run` will resolve/run relative to that cwd. If you need workspace-relative resolution, prefer Phase B (which captures the workspace per session). Document this limitation in the example README.

---

## 4. Phase B — native `tmp-core` tools in `agent_server`

This is the substantive integration. It captures the **session workspace** so TMP resolves/runs in the right directory, and keeps TMP's output shaping.

### 4.1 Add the dependency — `examples/agent_server/Cargo.toml`

```toml
[dependencies]
antigravity-sdk-rust = { path = "../.." }
tmp-core = { path = "../../../tool-mapping-protocol/tmp-core" }   # <-- add
# ...existing deps unchanged...
```

### 4.2 New module — `examples/agent_server/src/tmp_tools.rs`

Implements the antigravity `Tool` trait (`name/description/parameters_json_schema(&str)/async call(Value)->Result<Value, anyhow::Error>`) over `tmp-core`. Each tool carries the session `cwd` so resolution is workspace-correct.

```rust
//! Native Tool Mapping Protocol (TMP) tools backed by `tmp-core`.
//!
//! Exposed to the agent as `tmp_resolve` (intent -> verified command, fail-closed)
//! and `tmp_run` (execute the resolved command through TMP's run path).

use antigravity_sdk_rust::tools::Tool;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

const RESOLVE_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "query": { "type": "string", "description": "Natural-language dev intent, e.g. 'run the unit tests'" },
    "tool":  { "type": "string", "description": "Optional schema filter, e.g. 'cargo'" }
  },
  "required": ["query"]
}"#;

const RUN_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "file":    { "type": "string", "description": "Optional TMP workflow file. Omit to run the last resolved command." },
    "dry_run": { "type": "boolean", "default": false }
  }
}"#;

/// Resolve a natural-language intent to a verified command. Fail-closed: errors on NoMatch.
pub struct TmpResolveTool {
    /// Session workspace directory; TMP resolves relative to this.
    pub cwd: String,
}

impl Tool for TmpResolveTool {
    fn name(&self) -> &str { "tmp_resolve" }
    fn description(&self) -> &str {
        "Resolve a natural-language dev intent into a verified CLI command via Tool Mapping \
         Protocol. Returns the exact command and parameters, never a guess. If no operation \
         matches, this errors instead of inventing a command. Call tmp_run afterward to execute."
    }
    fn parameters_json_schema(&self) -> &str { RESOLVE_SCHEMA }

    async fn call(&self, args: Value) -> Result<Value, anyhow::Error> {
        let query = args.get("query").and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("missing required `query`"))?;
        let tool_filter = args.get("tool").and_then(Value::as_str);

        let ctx = tmp_core::context::Context::detect(Path::new(&self.cwd), None, None);

        // Fail-closed: ResolveError::NoMatch surfaces to the model as an error.
        let r = tmp_core::resolve::resolve(query, &ctx, tool_filter, None)
            .map_err(|e| anyhow::anyhow!("tmp resolve failed: {e:?}"))?;

        // State handoff so `tmp_run` (no file arg) can execute this command:
        //   - core resolve() ALREADY wrote .tmp/last_operation.json (run() uses it for output
        //     shaping) and .tmp/last-resolve.json. It did NOT write last_command.json.
        //   - run() reads .tmp/last_command.json for the command string, so we write it here,
        //     mirroring the CLI `tmp resolve` (tmp/src/commands/resolve.rs:42-50).
        let project_root = ctx
            .project_root
            .clone()
            .unwrap_or_else(|| self.cwd.clone());
        let tmp_dir = Path::new(&project_root).join(".tmp");
        fs::create_dir_all(&tmp_dir)
            .map_err(|e| anyhow::anyhow!("failed to create .tmp dir: {e}"))?;
        let json_str = serde_json::to_string_pretty(&r)?;
        fs::write(tmp_dir.join("last_command.json"), &json_str)
            .map_err(|e| anyhow::anyhow!("failed to write last_command.json: {e}"))?;

        Ok(json!({
            "command": r.command,
            "tool": r.tool,
            "explanation": r.explanation,
            "confidence": r.confidence,
            "parameters_filled": r.parameters_filled,
        }))
    }
}

/// Execute the resolved command through TMP's run path (output shaping + approval).
pub struct TmpRunTool {
    pub cwd: String,
}

impl Tool for TmpRunTool {
    fn name(&self) -> &str { "tmp_run" }
    fn description(&self) -> &str {
        "Execute the last TMP-resolved command (or a named workflow file). Output is shaped by \
         the operation's output_policy. This is a write/execute action."
    }
    fn parameters_json_schema(&self) -> &str { RUN_SCHEMA }

    async fn call(&self, args: Value) -> Result<Value, anyhow::Error> {
        let file = args.get("file").and_then(Value::as_str);
        let dry_run = args.get("dry_run").and_then(Value::as_bool).unwrap_or(false);

        let res = tmp_core::run::run(file, dry_run, &self.cwd)
            .map_err(|e| anyhow::anyhow!("tmp run failed: {e}"))?;

        Ok(json!({
            "command": res.command,
            "working_dir": res.working_dir,
            "exit_code": res.status.code(),
            "success": res.status.success(),
        }))
    }
}
```

### 4.3 Register the module & tools — `examples/agent_server/src/main.rs`

Add near the top (after the doc comment, with the other items):
```rust
mod tmp_tools;
use tmp_tools::{TmpResolveTool, TmpRunTool};
```

In `build_session`, after `workspace` is resolved (it exists as a `String` by line ~269) and **before** `.allow_all()`, register the native tools when enabled:

```rust
let tmp_native = std::env::var("TMP_NATIVE").ok().as_deref() == Some("1");
```
```rust
if tmp_native {
    b = b
        .tool(std::sync::Arc::new(TmpResolveTool { cwd: workspace.clone() }))
        .tool(std::sync::Arc::new(TmpRunTool { cwd: workspace.clone() }));
}
```

(`.tool()` takes `Arc<dyn DynTool>`; the blanket `impl<T: Tool> DynTool for T` in `src/tools.rs:80` makes `Arc::new(TmpResolveTool{..})` coerce automatically. These methods are on `AgentBuilder<NoPolicies>`, so they MUST precede `.allow_all()`.)

### 4.4 Route `tmp_run` through the confirm gate

`agent_server` gates write tools via `ConfirmHook` using the `WRITE_TOOLS` const (`main.rs:72`). Add `tmp_run` so execution requires user approval (and `tmp_resolve` stays auto-approved since it is read-only):

```rust
const WRITE_TOOLS: &[&str] = &[
    "CREATE_FILE",
    "EDIT_FILE",
    "RUN_COMMAND",
    "FIND_FILE",
    "tmp_run",   // <-- add: executing a resolved command needs confirmation
];
```

### 4.5 Run Phase B

```bash
cd /Volumes/goldcoders/antigravity-sdk-rust/examples/agent_server
GEMINI_API_KEY=... TMP_NATIVE=1 cargo run
```

> Do NOT set both `TMP_MCP=1` and `TMP_NATIVE=1` at once — they register the same tool names `tmp_resolve`/`tmp_run` and will collide. Pick one per run.

### 4.6 Phase B acceptance
- `cargo build` succeeds for `agent_server` with the `tmp-core` path dep.
- Prompt *"resolve and run the tests with tmp"* → `tmp_resolve` returns a concrete command; `tmp_run` prompts for confirmation (via existing `/confirm` flow) and returns a shaped result.
- An unmatchable intent (*"do the flim flam"*) makes `tmp_resolve` return an error step (fail-closed), not a fabricated command.

---

## 5. `leptos_ssr_axum` — UI rendering only (NO crate dependency)

The two new tools flow to the browser through the **existing** `tool_start`/`tool_result` SSE events and become `MessageBlock::ToolCall` blocks. They already render with the generic fallback icon. Add first-class display.

### 5.1 Tool icons — `examples/leptos_ssr_axum/src/app.rs:226`

In the `match name.as_str()` block (line 226), add arms for the TMP tools before the `_ =>` fallback (line 262). Use any inline SVG consistent with the others (a "map"/"target" glyph fits "tool mapping"):

```rust
"tmp_resolve" => view! {
    <svg class="w-3.5 h-3.5 flex-shrink-0 opacity-60" fill="none" stroke="currentColor" stroke-width="2" viewBox="0 0 24 24">
        <path stroke-linecap="round" stroke-linejoin="round" d="M9 6.75V15m6-6v8.25m.503 3.498l4.875-2.437c.381-.19.622-.58.622-1.006V4.82c0-.836-.88-1.38-1.628-1.006l-3.869 1.934c-.317.159-.69.159-1.006 0L9.503 3.252a1.125 1.125 0 00-1.006 0L3.622 5.689C3.24 5.88 3 6.27 3 6.695V19.18c0 .836.88 1.38 1.628 1.006l3.869-1.934c.317-.159.69-.159 1.006 0l4.994 2.497c.317.158.69.158 1.006 0z" />
    </svg>
}.into_any(),
"tmp_run" => view! {
    <svg class="w-3.5 h-3.5 flex-shrink-0 opacity-60" fill="none" stroke="currentColor" stroke-width="2" viewBox="0 0 24 24">
        <path stroke-linecap="round" stroke-linejoin="round" d="M5.25 5.653c0-.856.917-1.398 1.667-.986l11.54 6.348a1.125 1.125 0 010 1.971l-11.54 6.347a1.125 1.125 0 01-1.667-.985V5.653z" />
    </svg>
}.into_any(),
```

### 5.2 Contextual subtitle — `examples/leptos_ssr_axum/src/app.rs:319`

In the subtitle `if/else` chain (line 320 onward), add branches so the cards show useful context:

```rust
} else if name == "tmp_resolve" {
    let q = args.get("query").and_then(|v| v.as_str())
        .map(|s| if s.len() > 40 { format!("\"{}…\"", &s[..40]) } else { format!("\"{}\"", s) });
    if let Some(q) = q {
        view! { <span class="font-mono text-[10px] opacity-60 truncate max-w-[220px]">{q}</span> }.into_any()
    } else { ().into_any() }
} else if name == "tmp_run" {
    // For tmp_run the resolved command arrives in the result, not args; show a static hint.
    view! { <span class="font-mono text-[10px] opacity-60 truncate max-w-[220px]">"resolved command"</span> }.into_any()
}
```

Insert these branches in the existing chain (after the `RUN_COMMAND` branch at line 335-342, before `GENERATE_IMAGE`). Keep the chain's `if/else if` structure intact.

### 5.3 (Optional) System-prompt nudge — `agent_server` `system_text` (main.rs:298)

Append one sentence so the model prefers TMP for known dev commands:
> "When the user asks to run a known dev command (tests, build, lint, git), prefer `tmp_resolve` then `tmp_run` over `RUN_COMMAND`; if `tmp_resolve` finds no match, fall back to `RUN_COMMAND`."

### 5.4 leptos acceptance
- `leptos_ssr_axum` still builds for `wasm32-wasip2` (its `Cargo.toml` is UNCHANGED — no `tmp-core`).
- In the browser, `tmp_resolve`/`tmp_run` cards show the new icons and a query/command subtitle instead of the generic fallback.

---

## 6. Build & verify everything

```bash
# Phase A/B host
cd /Volumes/goldcoders/antigravity-sdk-rust/examples/agent_server
cargo build                         # must succeed with tmp-core path dep

# UI (must remain wasm-clean)
cd /Volumes/goldcoders/antigravity-sdk-rust/examples/leptos_ssr_axum
cargo build --target wasm32-wasip2 --no-default-features --features ssr || \
  echo "use the project's documented spin/leptos build (spin build) if direct cargo target differs"

# End-to-end smoke (two terminals)
# T1: agent_server with native TMP
GEMINI_API_KEY=... TMP_NATIVE=1 cargo run         # in agent_server
# T2: spin build --up                              # in leptos_ssr_axum
# Then in the chat UI: "use tmp to resolve running the tests, then run it"
```

---

## 7. Risks & gotchas (READ before coding)

1. **resolve→run state handoff (Phase B) — RESOLVED, do not improvise.** The `.tmp/` files split across three names, verified:
   - core `tmp_core::resolve::resolve` writes `.tmp/last_operation.json` (the matched `Operation`; `run()` reads it for output-policy shaping — `resolve.rs:263`, `run.rs:58`) **and** `.tmp/last-resolve.json` (the `ResolveResult`; unused by run — `resolve.rs:297`).
   - core `resolve` does **NOT** write `.tmp/last_command.json`. That file is written only by the **CLI** wrapper `tmp/src/commands/resolve.rs:48`, and it is the file `run()` reads for the command string (`run.rs:23`).
   - `tmp_core::compile::Compiler::compile(_cwd, &Context, Option<&str>) -> Result<CompileOutput, CompileError>` returns an in-memory struct and writes **none** of these — it is irrelevant to this handoff. Do not call it for this purpose.
   - **Therefore:** `TmpResolveTool` writes `.tmp/last_command.json` itself (Section 4.2 does this), exactly mirroring the CLI. Then `TmpRunTool` calls `run(None, dry_run, cwd)` which finds the command (`last_command.json`) **and** the shaping op (`last_operation.json`, already written by core resolve). Output shaping is preserved. No `compile` call, no direct-exec fallback needed.
   - The write path uses `ctx.project_root.unwrap_or(self.cwd)` so it matches `run()`'s working-dir resolution (`run.rs:17-19`). Keep the same `cwd` for both tools (Section 4.3 passes `workspace.clone()` to both — correct).
2. **No double-registration.** `TMP_MCP=1` and `TMP_NATIVE=1` both create `tmp_resolve`/`tmp_run`. Enforce "one or the other" (the env-flag guards above do this only if you don't set both — add an explicit `assert!`/early-return if both are set).
3. **Schemas must exist.** If `tmp_resolve` always errors `NoMatch`, the schemas dir is empty. Fix: run `tmp init` (Section 2) to populate `~/.config/tmp/schemas/`. If you ran `tmp init` with a custom `TMP_CONFIG_DIR`, the `agent_server` process must export the same `TMP_CONFIG_DIR` so native resolution reads the same dir.
4. **Builder type-state ordering.** `.tool()`, `.tools()`, `.mcp_server()` are on `AgentBuilder<NoPolicies>` and return `Self`; `.allow_all()` consumes into `AgentBuilder<HasPolicies>`. All TMP registration MUST come **before** `.allow_all()`. After `.allow_all()` only `.build()` is available.
5. **WASM boundary.** Never import `tmp-core` from `leptos_ssr_axum`. If a future need arises to resolve from the browser, add a `POST /tmp/resolve` route to `agent_server` and call it over HTTP — keep execution native.
6. **Workspace cwd.** Phase B captures `workspace` per session (correct). Phase A (MCP subprocess) does not — it uses the harness cwd. Don't expect Phase A to resolve against the session workspace.
7. **Confirm gate.** `tmp_run` must be in `WRITE_TOOLS` (4.4) so it can't execute commands without the existing user-confirmation flow.

---

## 8. Deliverables / acceptance checklist

- [ ] `agent_server/Cargo.toml` has `tmp-core` path dep `../../../tool-mapping-protocol/tmp-core`.
- [ ] `agent_server/src/tmp_tools.rs` added with `TmpResolveTool` + `TmpRunTool`.
- [ ] `build_session` registers native tools under `TMP_NATIVE=1`, MCP under `TMP_MCP=1`, never both.
- [ ] `tmp_run` added to `WRITE_TOOLS`.
- [ ] `agent_server` builds; smoke test resolves + runs; bad intent fails closed.
- [ ] `leptos_ssr_axum` `app.rs` renders `tmp_resolve`/`tmp_run` icons + subtitles; its `Cargo.toml` unchanged; wasm build still green.
- [ ] `tmp init` was run; `~/.config/tmp/schemas/` is non-empty (or `TMP_CONFIG_DIR` is set consistently for init + `agent_server`).
- [ ] Example README updated with the env flags (`TMP_MCP`, `TMP_NATIVE`, `TMP_BIN`, optional `TMP_CONFIG_DIR`) and the `tmp init` prerequisite.
```