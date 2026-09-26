# Agent Server (Sidecar Proxy)

This directory contains `agent_server`, a lightweight, native HTTP sidecar server that wraps the `antigravity-sdk-rust` Agent. It exposes a REST/SSE (Server-Sent Events) API to bridge runtime limitations for environments like WebAssembly/WASI (e.g., [Spin](https://github.com/spinframework/spin) or [SpinKube](https://spinkube.dev/)).

## Why is a Sidecar Needed?

WebAssembly guest components targeting `wasi:http` are constrained by sandboxing capabilities. Most standard WASI runtimes do not currently support raw outbound TCP/WebSocket sockets directly from the guest. Since the Antigravity SDK communicates with the host-side `localharness` server via WebSockets, a WebAssembly guest cannot interact with it directly.

To work around this limitation:
1. **Sidecar Process**: The `agent_server` runs as a native host-side process alongside the WASI guest.
2. **Lifecycle Management**: It spins up the `localharness` subprocess, executes tool calls, monitors policies, and drives the agent conversation loop.
3. **HTTP/SSE API**: The WASI guest communicates with the sidecar using standard HTTP/SSE requests.

---

## Prerequisites

- **Localharness**: Ensure you have the `localharness` binary installed at the path specified by `ANTIGRAVITY_HARNESS_PATH` (defaults to `bin/localharness` in the workspace root).
- **Gemini API Key**: A valid Gemini API key set in your environment.

---

## Environment Variables

Configure the server using the following environment variables (or by placing them in a `.env` file inside this directory):

| Variable | Default | Description |
|----------|---------|-------------|
| `GEMINI_API_KEY` | *(Required)* | Your Google Gemini API Key |
| `AGENT_SERVER_PORT` | `8080` | The port the sidecar listens on |
| `GEMINI_MODEL` | `gemini-3.5-flash` | The Gemini model used by the agent (supports Thinking) |
| `ANTIGRAVITY_HARNESS_PATH` | `bin/localharness` | Path to the localharness binary relative to workspace |
| `WORKSPACE_ROOT` | *(unset)* | Optional initial workspace root. Sessions otherwise start with zero roots. |
| `AGENT_THINKING_LEVEL` | `low` | Main agent thinking profile. Direct TMP resolve/run uses no model. |
| `RUST_LOG` | `info` | Logging verbosity level (`debug`, `info`, `warn`, `error`) |
| `TMP_MCP` | *(unset)* | Set to `1` to expose TMP's MCP tools. Mutually exclusive with `TMP_NATIVE`. |
| `TMP_NATIVE` | *(unset)* | Set to `1` to register and enable deterministic routing for `tmp_list_schemas`, `tmp_resolve`, `tmp_run`, and `tmp_generate_schema`. |
| `TMP_BIN` | Auto-detected | Optional path to the TMP CLI. Resolution prefers the sibling `tool-mapping-protocol/target/debug/tmp` or `target/release/tmp`, then checks `PATH`. |
| `TMP_CONFIG_DIR` | `~/.config/tmp` | Override TMP's config dir. If set, point it at a directory containing `config.toml` and `schemas/*.json`. If you ran `tmp init` against a custom dir, the sidecar must see the same value so native resolution finds the schemas. |

*Note: Google Search grounding (`enable_google_search`) and URL context resolution (`enable_url_context`) are configured as enabled on the agent setup.*

---

## Tool Mapping Protocol (TMP) Integration

TMP maps natural-language intent to schema-defined CLI operations. The example
supports command resolution/execution and agentic schema generation.

### Phase A - MCP wiring
Spawns the `tmp` binary as an MCP stdio server. This exposes the complete MCP
surface, including the three stateful schema-generation job tools.

```sh
# From the antigravity-sdk-rust repository root:
cargo build --manifest-path ../tool-mapping-protocol/Cargo.toml -p tmp
../tool-mapping-protocol/target/debug/tmp init

GEMINI_API_KEY=... \
TMP_MCP=1 \
cargo run --manifest-path examples/agent_server/Cargo.toml
```

The TMP repository root is a virtual Cargo workspace, so
`cargo install --path .` is invalid there. For a global install, use:

```sh
# From the tool-mapping-protocol workspace root:
cargo install --path tmp
```

> The MCP subprocess does not capture the selected session workspace. Use Phase
> B for resolver and execution verification.

### Phase B - native tools (recommended)
Resolution and execution call `tmp-core` in the selected active root.
Schema generation calls `tmp agent generate` through `TMP_BIN`, then parses the
generated schema and returns its operation count and dynamic resolver details.
Mapped commands are routed before Gemini and render as one TMP transaction with
nested resolver traces, clarification, approval, execution, and result phases.

Run the complete sidecar and Leptos SSR frontend from the repository root:

```sh
just run
```

For separate terminals, use `just tmp-agent-server` and `just tmp-web`. After
generating with `/tmp rg`, validate the written schema with:

```sh
just tmp-schema-check rg
```

The equivalent manual invocation is:

```sh
TMP_CONFIG_DIR=/tmp/antigravity-tmp-config \
../tool-mapping-protocol/target/debug/tmp init

GEMINI_API_KEY=... \
TMP_NATIVE=1 \
TMP_CONFIG_DIR=/tmp/antigravity-tmp-config \
cargo run --manifest-path examples/agent_server/Cargo.toml
```

In chat, generate a schema with:

```text
/tmp generate rg
```

Choose core, selected, or exhaustive coverage in the question card. The legacy
`/tmp rg` form remains supported. Bare `/tmp` enables direct mode, where normal
messages resolve and run through TMP without a model round trip. Use
`/tmp resolve <intent>` for resolve-only behavior and `/tmp off` to leave direct
mode.

Generation and command execution require confirmation because both can write or
execute code. Listing and resolving are read-only.

> Never set both `TMP_MCP=1` and `TMP_NATIVE=1`. They register overlapping tool
> names and the sidecar rejects the session.

### Verify a real data resolver

Choose a Git repository in the browser or include its existing absolute path in
the current message, then ask:

```text
use tmp to resolve "checkout branch <an-existing-branch>" with the git schema
```

The TMP card includes a `git:branches` resolver trace with the selected cwd and
candidate count. Fuzzy values are confirmed through `/answer` and resume the
stored operation directly.


---

## Running the Server

To start the sidecar server locally:

```sh
# From the workspace root
cd examples/agent_server
export GEMINI_API_KEY="your-api-key"
cargo run
```

---

## Endpoint Reference

### 1. `GET /chat/stream`
Starts a Server-Sent Events (SSE) chat stream for a session.

- **Query Parameters**:
  - `session_id` (String): A unique identifier for the conversation session.
  - `message` (String): The prompt to send to the agent.
- **Example curl**:
  ```sh
  curl -N "http://127.0.0.1:8080/chat/stream?session_id=sess_123&message=hello"
  ```

#### Streamed Events
The stream emits various types of SSE events depending on the agent's progress. All primary execution events now include a `trajectory_id` to allow the client to map events to their respective execution context (e.g. for nesting subagents):

| Event Name | Fields | Description |
|------------|--------|-------------|
| `thought` | `step_index`, `text`, `trajectory_id` | Contains deltas of the model's thinking/reasoning process. |
| `token` | `step_index`, `text`, `trajectory_id` | Contains text tokens of the model's final response content. |
| `tool_start` | `id`, `name`, `args`, `canonical_path`, `label`, `trajectory_id` | Emitted when a client-side or server-side tool begins execution. Includes `label` which is the human-readable description of the step. |
| `tool_result`| `id`, `name`, `result`, `error`, `trajectory_id` | Emitted when a tool execution completes, carrying the result payload or error description. |
| `confirm` | `session_id`, `trajectory_id`, `step_index`, `tool_name` | Raised when a security policy halts a tool execution and requires explicit client confirmation. |
| `question` | `session_id`, `trajectory_id`, `step_index`, `question` | Raised when the agent prompts the user with an interactive question. |
| `usage` | `input_tokens`, `output_tokens`, `total_tokens` | Emitted at the end of execution to summarize the token usage. |
| `compaction`| `compacted_steps_count` | Emitted when a trajectory exceeds context limits and undergoes history compaction. |
| `finish` | (empty) | Signals the model finished generating text. |
| `error` | `message` | Emitted when a stream/execution error occurs. |
| `done` | (empty) | Signals final clean stream shutdown. |


### 2. `POST /halt`
Terminates a running agent execution stream for a given session.

- **Request Body**:
  ```json
  {
    "session_id": "sess_123"
  }
  ```
- **Example curl**:
  ```sh
  curl -X POST -H "Content-Type: application/json" \
    -d '{"session_id": "sess_123"}' \
    http://127.0.0.1:8080/halt
  ```

### 3. `POST /answer`
Sends answers/replies to an interactive question hook raised by the agent (e.g., when the user needs to provide clarification).

- **Request Body**:
  ```json
  {
    "session_id": "sess_123",
    "trajectory_id": "traj_xyz",
    "step_index": 2,
    "responses": [
      {
        "selected_option_ids": ["opt_1"],
        "freeform_response": "My clarification answer",
        "skipped": false
      }
    ],
    "cancelled": false
  }
  ```
- **Example curl**:
  ```sh
  curl -X POST -H "Content-Type: application/json" \
    -d '{"session_id": "sess_123", "trajectory_id": "traj_xyz", "step_index": 2, "responses": [{"freeform_response": "Use python"}], "cancelled": false}' \
    http://127.0.0.1:8080/answer
  ```

### 4. `POST /confirm`
Approves or denies a pending tool execution confirmation request (e.g., confirming a command execution policy).

- **Request Body**:
  ```json
  {
    "session_id": "sess_123",
    "trajectory_id": "traj_xyz",
    "step_index": 3,
    "accepted": true,
    "allow_for_session": false,
    "tool_name": "RUN_COMMAND"
  }
  ```
- **Example curl**:
  ```sh
  curl -X POST -H "Content-Type: application/json" \
    -d '{"session_id": "sess_123", "trajectory_id": "traj_xyz", "step_index": 3, "accepted": true}' \
    http://127.0.0.1:8080/confirm
  ```

### 5. `GET /workspace`
Gets the workspace roots, active cwd, and optional scratch root for a session.

- **Query Parameters**:
  - `session_id` (String)
- **Example curl**:
  ```sh
  curl "http://127.0.0.1:8080/workspace?session_id=sess_123"
  ```

### 6. `POST /workspace`
Adds, activates, or removes a workspace root without rebuilding the agent.

- **Request Body**:
  ```json
  {
    "session_id": "sess_123",
    "path": "/absolute/path/to/workspace"
  }
  ```

### 7. `GET /resolve/folder`
Resolves details (e.g., metadata, file contents) for a workspace folder.

- **Query Parameters**:
  - `session_id` (String)
- **Example curl**:
  ```sh
  curl "http://127.0.0.1:8080/resolve/folder?session_id=sess_123"
  ```

### 8. `GET /health`
Verifies that the server is online.

- **Example curl**:
  ```sh
  curl http://127.0.0.1:8080/health
  ```
