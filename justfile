# List all available commands
default:
    @just --list

# List all available commands
help:
    @just --list

# Run formatting, clippy lint checks, and unit/integration tests
check:
    cargo fmt --all -- --check
    cargo clippy --all-targets --all-features -- -D warnings
    cargo test --all-targets --all-features

# Download and install the localharness binary
install:
    ./scripts/install_harness.sh

# Bump version and tag. By default, auto-bumps patch version. Override by passing version (e.g., just version 0.1.1).
version new_version="":
    @rustc scripts/bump-version.rs -o scripts/bump-version
    @scripts/bump-version "{{new_version}}"
    @rm scripts/bump-version

# Publish the SDK manually to crates.io (runs check first)
publish: check
    cargo publish

# Start localharness on the host
start-harness:
    cargo run --bin start-harness

# Build TMP and initialize the isolated config used by the TMP example recipes.
tmp-setup:
    #!/usr/bin/env bash
    set -euo pipefail
    repo_root="$(pwd)"
    tmp_workspace="${TMP_WORKSPACE:-"$repo_root/../tool-mapping-protocol"}"
    tmp_bin="${TMP_BIN:-"$tmp_workspace/target/debug/tmp"}"
    tmp_config_dir="${TMP_CONFIG_DIR:-"$repo_root/.tmp/tmp-config"}"

    if [[ ! -f "$tmp_workspace/Cargo.toml" ]]; then
        echo "TMP workspace not found: $tmp_workspace" >&2
        echo "Set TMP_WORKSPACE to the tool-mapping-protocol checkout." >&2
        exit 1
    fi

    # Cargo's incremental build is cheap when unchanged and prevents stale TMP
    # binaries after protocol or generator source edits.
    cargo build --manifest-path "$tmp_workspace/Cargo.toml" -p tmp

    if [[ ! -f "$tmp_config_dir/config.toml" ]]; then
        mkdir -p "$tmp_config_dir"
        TMP_CONFIG_DIR="$tmp_config_dir" "$tmp_bin" init
    fi

    echo "TMP binary: $tmp_bin"
    echo "TMP config:  $tmp_config_dir"

# Run the native sidecar with TMP tools and an isolated config.
tmp-agent-server: tmp-setup
    #!/usr/bin/env bash
    set -euo pipefail
    repo_root="$(pwd)"
    tmp_workspace="${TMP_WORKSPACE:-"$repo_root/../tool-mapping-protocol"}"
    tmp_bin="${TMP_BIN:-"$tmp_workspace/target/debug/tmp"}"
    tmp_config_dir="${TMP_CONFIG_DIR:-"$repo_root/.tmp/tmp-config"}"
    harness_path="${ANTIGRAVITY_HARNESS_PATH:-"$repo_root/bin/localharness"}"

    if [[ ! -x "$harness_path" ]]; then
        echo "localharness not found: $harness_path" >&2
        echo "Run 'just install' or set ANTIGRAVITY_HARNESS_PATH." >&2
        exit 1
    fi

    export TMP_NATIVE=1
    export TMP_BIN="$tmp_bin"
    export TMP_CONFIG_DIR="$tmp_config_dir"
    export AGENT_THINKING_LEVEL="${AGENT_THINKING_LEVEL:-low}"
    export ANTIGRAVITY_HARNESS_PATH="$harness_path"
    exec cargo run --manifest-path examples/agent_server/Cargo.toml

# Build and run the Leptos SSR Spin frontend. Extra args are forwarded to `spin build --up`,
# e.g. `just tmp-web --listen 127.0.0.1:3001`.
tmp-web +EXTRA_ARGS='':
    #!/usr/bin/env bash
    set -euo pipefail
    EXTRA_ARGS="${EXTRA_ARGS:-}"
    agent_port="${AGENT_SERVER_PORT:-8080}"
    cd examples/leptos_ssr_axum
    # shellcheck disable=SC2086
    exec spin build --up \
        --find-free-port \
        --variable "agent_server_url=http://127.0.0.1:$agent_port" \
        ${EXTRA_ARGS:-}

# Run the complete TMP demo: native sidecar plus Leptos SSR Spin frontend. Extra args are
# forwarded to `spin build --up`, e.g. `just tmp-run --listen 127.0.0.1:3001`.
tmp-run +EXTRA_ARGS='': tmp-setup
    #!/usr/bin/env bash
    set -euo pipefail
    EXTRA_ARGS="${EXTRA_ARGS:-}"
    repo_root="$(pwd)"
    tmp_workspace="${TMP_WORKSPACE:-"$repo_root/../tool-mapping-protocol"}"
    tmp_bin="${TMP_BIN:-"$tmp_workspace/target/debug/tmp"}"
    tmp_config_dir="${TMP_CONFIG_DIR:-"$repo_root/.tmp/tmp-config"}"
    agent_port="${AGENT_SERVER_PORT:-8080}"
    thinking_level="${AGENT_THINKING_LEVEL:-low}"
    harness_path="${ANTIGRAVITY_HARNESS_PATH:-"$repo_root/bin/localharness"}"

    if [[ ! -x "$harness_path" ]]; then
        echo "localharness not found: $harness_path" >&2
        echo "Run 'just install' or set ANTIGRAVITY_HARNESS_PATH." >&2
        exit 1
    fi

    cleanup() {
        if [[ -n "${agent_pid:-}" ]] && kill -0 "$agent_pid" 2>/dev/null; then
            kill "$agent_pid" 2>/dev/null || true
            wait "$agent_pid" 2>/dev/null || true
        fi
    }
    trap cleanup EXIT INT TERM

    if curl --silent --fail "http://127.0.0.1:$agent_port/health" >/dev/null 2>&1; then
        echo "Port $agent_port already has a healthy agent_server." >&2
        echo "Stop it first or choose another port with AGENT_SERVER_PORT=<port> just run." >&2
        exit 1
    fi

    (
        export TMP_NATIVE=1
        export TMP_BIN="$tmp_bin"
        export TMP_CONFIG_DIR="$tmp_config_dir"
        export AGENT_THINKING_LEVEL="$thinking_level"
        export AGENT_SERVER_PORT="$agent_port"
        export ANTIGRAVITY_HARNESS_PATH="$harness_path"
        cargo run --manifest-path examples/agent_server/Cargo.toml
    ) &
    agent_pid=$!

    echo "Waiting for agent_server on http://127.0.0.1:$agent_port..."
    for _ in $(seq 1 120); do
        if health_json="$(curl --silent --fail "http://127.0.0.1:$agent_port/health" 2>/dev/null)"; then
            if jq -e --arg expected_thinking "$thinking_level" '
                .status == "ok"
                and .thinking_level == $expected_thinking
                and .tmp.enabled == true
                and (
                    [.tmp.registered_tools[]]
                    | contains(["tmp_list_schemas", "tmp_resolve", "tmp_run", "tmp_generate_schema"])
                )
            ' <<<"$health_json" >/dev/null; then
                echo "agent_server is ready with TMP direct routing."
                break
            fi
            echo "agent_server health response is missing expected TMP capabilities:" >&2
            jq . <<<"$health_json" >&2
            exit 1
        fi
        if ! kill -0 "$agent_pid" 2>/dev/null; then
            wait "$agent_pid"
            exit 1
        fi
        sleep 1
    done

    if ! health_json="$(curl --silent --fail "http://127.0.0.1:$agent_port/health" 2>/dev/null)" \
        || ! jq -e '.status == "ok" and .tmp.enabled == true' <<<"$health_json" >/dev/null; then
        echo "agent_server did not become ready within 120 seconds." >&2
        exit 1
    fi

    cd examples/leptos_ssr_axum
    # shellcheck disable=SC2086
    spin build --up \
        --find-free-port \
        --variable "agent_server_url=http://127.0.0.1:$agent_port" \
        ${EXTRA_ARGS:-}

# Short alias for the complete TMP-enabled sidecar and web example.
run: tmp-run

# Strictly parse and validate a schema generated by `/tmp <tool>`.
tmp-schema-check tool:
    #!/usr/bin/env bash
    set -euo pipefail
    repo_root="$(pwd)"
    tmp_workspace="${TMP_WORKSPACE:-"$repo_root/../tool-mapping-protocol"}"
    tmp_bin="${TMP_BIN:-"$tmp_workspace/target/debug/tmp"}"
    tmp_config_dir="${TMP_CONFIG_DIR:-"$repo_root/.tmp/tmp-config"}"
    config_path="$tmp_config_dir/config.toml"
    schema_path="$tmp_config_dir/schemas/{{tool}}.json"

    if [[ ! -f "$schema_path" ]]; then
        echo "Schema was not generated: $schema_path" >&2
        echo "Run 'just run', enter '/tmp generate {{tool}}', choose coverage, approve it, and wait for success." >&2
        exit 1
    fi

    "$tmp_bin" --config "$config_path" verify "{{tool}}"
    echo
    jq '{
      tool: .meta.tool,
      version: .meta.version,
      verified: .meta.verified,
      coverage: .meta.coverage,
      operation_count: (.operations | length),
      parameter_count: ([.operations[].parameters[]?] | length),
      alias_count: ([.operations[].parameters[]?.aliases[]?] | length),
      dynamic_parameters: [
        .operations[] as $operation
        | ($operation.parameters // [])[]
        | select(
            ((.data_sources // []) | length) > 0
            or .data_source != null
            or .resolver != null
          )
        | {
            operation: $operation.id,
            parameter: .name,
            sources: (
              .data_sources
              // (if .data_source != null then [.data_source]
                  elif .resolver != null then [{resolver: .resolver}]
                  else [] end)
            )
          }
      ]
    }' "$schema_path"

# Run a specific SDK example (e.g. `just example hello_world`, `just example agent_server`)
example name:
    #!/usr/bin/env bash
    set -euo pipefail
    # Normalize dashes to underscores
    name_clean=$(echo "{{name}}" | tr '-' '_')
    case "$name_clean" in
        "agent_server")
            echo "Starting agent_server sidecar..."
            cargo run --manifest-path examples/agent_server/Cargo.toml
            ;;
        "leptos_axum")
            echo "Starting leptos_axum example..."
            cd examples/leptos_axum && cargo leptos serve
            ;;
        "leptos_ssr_axum")
            echo "Starting leptos_ssr_axum example..."
            cd examples/leptos_ssr_axum && spin build --up
            ;;
        *)
            if [ -f "examples/${name_clean}.rs" ]; then
                cargo run --example "${name_clean}"
            else
                echo "Error: Example '${name_clean}' not found."
                echo "Available directory examples: agent_server, leptos_axum, leptos_ssr_axum"
                echo "Available file examples: hello_world, custom_tools, export_session, persistence, policies, streaming, structured_output, subagents"
                exit 1
            fi
            ;;
    esac
