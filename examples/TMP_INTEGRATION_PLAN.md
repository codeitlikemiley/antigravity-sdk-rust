# TMP Integration Plan for the Examples

This plan covers the native `agent_server` integration and the
`leptos_ssr_axum` presentation layer.

## Goals

The example must prove all of these behaviors:

1. Generate a TMP schema from chat with `/tmp generate <tool>`.
2. Let the user choose core, selected, or exhaustive schema coverage.
3. Resolve an intent using schemas from the configured TMP directory.
4. Ask for missing or ambiguous resolver-backed values before execution.
5. Show when a dynamic data source or resolver supplied a parameter value.
6. Execute the resolved command in the selected session workspace.
7. Treat nonzero command exits as failed tool calls.

A `git status` call in an empty temporary directory is not sufficient. It has no
dynamic parameter and fails because the directory is not a Git repository.

## Architecture

| Component | Target | TMP responsibility |
|---|---|---|
| `examples/agent_server` | Native Rust binary | Registers TMP tools, owns multi-root workspace state, routes mapped commands before Gemini, and runs schema generation, resolution, and execution |
| `examples/leptos_ssr_axum` | `wasm32-wasip2` | Renders TMP tool calls and sends chat input |

Do not add `tmp-core` to `leptos_ssr_axum`. All TMP filesystem and process work
stays in `agent_server`.

## TMP surfaces

### Phase A: MCP

`TMP_MCP=1` starts:

```text
tmp agent mcp
```

Enable the complete MCP surface:

- `tmp_list_schemas`
- `tmp_resolve`
- `tmp_run`
- `tmp_generate_schema`
- `tmp_get_generate_job`
- `tmp_answer_generate_question`

Phase A is useful for MCP compatibility and the stateful generation flow. Its
subprocess does not capture the selected session workspace, so it is not the
primary resolver/execution verification path.

### Phase B: native

`TMP_NATIVE=1` registers four tools:

- `tmp_list_schemas`
- `tmp_resolve`
- `tmp_run`
- `tmp_generate_schema`

`tmp_resolve` and `tmp_run` use the selected session workspace. Generation
invokes the configured `TMP_BIN` as:

```text
tmp agent generate <tool> \
  --coverage <core|selected|exhaustive> \
  --schema-format tmp-native \
  --output tmp-config \
  --json-events
```

The native generation result must parse the emitted schema file and return:

- schema path
- tool and version
- coverage mode
- operation count
- parameter and option-alias counts
- dynamic parameter count
- resolver names
- operation/parameter resolver details

## Configuration

`examples/agent_server/Cargo.toml` depends on:

```toml
tmp-core = { path = "../../../tool-mapping-protocol/tmp-core" }
```

Runtime variables:

| Variable | Purpose |
|---|---|
| `TMP_NATIVE=1` | Enable workspace-correct native tools |
| `TMP_MCP=1` | Enable TMP MCP tools |
| `TMP_BIN` | Optional explicit TMP CLI path used for MCP startup and native generation |
| `TMP_CONFIG_DIR` | Directory containing `config.toml` and `schemas/` |
| `WORKSPACE_ROOT` | Optional initial workspace root; sessions otherwise start with zero roots |
| `AGENT_THINKING_LEVEL` | Main agent thinking profile; defaults to `low` |
| `TMP_AGENT_THINKING_LEVEL` | Schema generation thinking profile; defaults to `medium` |

Reject sessions that enable both `TMP_NATIVE` and `TMP_MCP`.

For isolated verification:

```bash
export TMP_BIN=../tool-mapping-protocol/target/debug/tmp
export TMP_CONFIG_DIR=/tmp/antigravity-tmp-verification
TMP_CONFIG_DIR="$TMP_CONFIG_DIR" "$TMP_BIN" init
```

Without `TMP_BIN`, the example prefers the sibling TMP workspace's
`target/debug/tmp` or `target/release/tmp`, then checks `PATH`. The TMP repository root is a virtual
workspace; global installation uses `cargo install --path
tmp` from the `tool-mapping-protocol` workspace root, not `--path .`.

## Native tool requirements

### `tmp_list_schemas`

Load schemas with `tmp_core::resolve::load_all_schemas`. Return operation counts,
dynamic parameter counts, and resolver names. This makes schema content
inspectable without reading raw files through generic filesystem tools.

### `tmp_resolve`

1. Build a lazy `tmp_core::context::Context` from the request cwd.
2. Resolve with the configured TMP config path.
3. Resolve each parameter source only when that parameter is needed.
4. Return structured candidates and resolver traces.
5. Store the resolved invocation behind an opaque, expiring server ID.
6. Resume directly from parameter answers without another model turn.

For a Git checkout operation, the result should prove:

```json
{
  "resolver": "git:branches",
  "candidates": ["feature/example", "main"],
  "matched_value": "feature/example"
}
```

### `tmp_run`

Call `tmp_core::run::run_resolved` with the server-held invocation. No shared
`.tmp/last_command.json` or `.tmp/last_operation.json` handoff is used. Return
success only when the process exit status is successful.

### `tmp_generate_schema`

Run TMP asynchronously with `tokio::process::Command`. Parse JSON-lines events:

- `schema_written`: capture the schema path
- `needs_input`: return clarification questions
- `done` with error: return a tool error

On success, parse the schema with `tmp_core::schema::Schema::from_json` and
return the summary described above.

## Slash command

`agent_server` handles these commands without a Gemini round trip:

```text
/tmp
/tmp generate <tool>
/tmp <tool>
/tmp resolve <intent>
/tmp run <intent>
/tmp schemas
/tmp off
```

Bare `/tmp` enables direct TMP mode. In that mode, non-slash messages resolve
and run through TMP. Generation asks for core, selected, or exhaustive coverage
through the normal question hook before invoking the TMP binary.

The original slash command remains visible in the browser history.

## Confirmation policy

Require confirmation for:

- `tmp_run`
- `tmp_generate_schema`
- `tmp_answer_generate_question`

Listing, resolving, and polling are read-only.

## UI

`leptos_ssr_axum` provides:

- a filterable slash-command palette
- arrow-key and Enter command selection
- numbered resolver choices
- a manual-value field only when the schema explicitly allows freeform input
- candidate search, suggested matches, qualifiers, and source provenance
- multi-root activate/remove controls
- one expandable TMP transaction card with nested resolver traces
- existing confirmation and tool-result cards for TMP operations

## Tests

Tests must not use `~/.config/tmp`.

Create an isolated fixture containing:

1. A temporary Git repository.
2. At least two local branches.
3. A temporary Git schema whose checkout parameter uses `git:branches`.
4. A temporary config path passed directly to `TmpResolveTool`.

Required tests:

- branch resolution reports `git:branches` candidates and matched value
- deterministic clarification resumes by operation ID and explicit bindings
- partial and total resolver failures remain visible
- Cargo package/bin resolution is package-aware and deduplicated
- nonzero command exit returns a tool error
- unknown schema fails closed
- generation event parsing finds schema path/errors
- `/tmp <tool>` expands to `tmp_generate_schema`

## Verification

Run:

```bash
cargo test --manifest-path examples/agent_server/Cargo.toml
cargo clippy --manifest-path examples/agent_server/Cargo.toml --all-targets -- -D warnings
```

Then launch Phase B against a real repository:

```bash
TMP_NATIVE=1 \
TMP_CONFIG_DIR=/tmp/antigravity-tmp-verification \
WORKSPACE_ROOT="$(pwd)" \
cargo run --manifest-path examples/agent_server/Cargo.toml
```

Manual acceptance:

1. `/tmp rg` calls `tmp_generate_schema` and returns a parsed schema summary.
2. Resolving `checkout branch <existing-branch>` reports `git:branches`.
3. Resolving and running `show git status` succeeds in the real repository.
4. Running a resolved command that exits nonzero produces a failed tool card.

See `examples/TMP_VERIFICATION_GUIDE.md` for exact commands and expected output.
