# TMP Integration Verification

This guide verifies four separate behaviors:

1. Interactive schema generation through `/tmp generate <tool>`.
2. Exhaustive subcommand help and short/long option alias capture.
3. Workspace-backed dynamic resolver clarification.
4. Direct resolve-to-run execution without a model round trip.

`git status` in an empty directory verifies none of the resolver behavior. It
has no dynamic parameter, and the command exits 128 outside a Git repository.

## 1. Run the complete example

From the `antigravity-sdk-rust` repository root:

```bash
just run
```

This single command:

1. Builds the sibling TMP workspace when needed.
2. Initializes an isolated config under `.tmp/tmp-config`.
3. Enables native TMP tools.
4. Starts sessions with zero workspace roots unless `WORKSPACE_ROOT` is explicitly set.
5. Starts `agent_server` and verifies its TMP capability health report.
6. Builds and starts the Leptos SSR Spin frontend.
7. Stops the sidecar when Spin exits.

Open the URL printed by Spin and type `/`. The command palette should list the
TMP commands. Arrow keys move through the list and Enter inserts a command.

To run the processes in separate terminals instead:

```bash
# Terminal 1
just tmp-agent-server

# Terminal 2
just tmp-web
```

## 2. Check the generated schema

In chat, run `/tmp generate rg`, choose a coverage mode, approve
`tmp_generate_schema`, and wait for `status: success`. Then run:

```bash
just tmp-schema-check rg
```

This fails if `.tmp/tmp-config/schemas/rg.json` is absent or invalid. On
success, it runs TMP's strict schema validation and prints coverage, operation,
parameter, alias, and dynamic resolver counts.

`verified: false` is provenance metadata for an agent-generated schema. It does
not mean parsing failed. `just tmp-schema-check rg` is the structural check;
the resolve/run steps below are the behavioral check.

## 3. Verify exhaustive Git help

In chat:

```text
/tmp generate git
```

Choose `Exhaustive`, approve generation, and wait for success. The generator
must inspect detailed help for each subcommand. For `git log`, detailed mode
uses `git help -m log`; on the reference macOS installation this source is
about 2,870 lines, rather than the abbreviated `git log -h` output.

Validate and inspect the result:

```bash
just tmp-schema-check git

jq '
  .operations[]
  | select(.id == "git.log")
  | {
      id,
      parameter_count: (.parameters | length),
      options: [.parameters[] | {name, flag, aliases}]
    }
' .tmp/tmp-config/schemas/git.json
```

For options with short and long spellings, one spelling is in `flag` and the
other is in `aliases`.

## 4. Manual setup and overrides

The `just` recipes derive the TMP checkout from the sibling
`../tool-mapping-protocol` path. Override any location without editing files:

```bash
TMP_WORKSPACE=../another-tmp-checkout \
TMP_CONFIG_DIR=/tmp/my-tmp-config \
just run
```

`WORKSPACE_ROOT` is an optional initial root. The normal workflow is to open
one or more folders in the UI or include an existing absolute directory in the
current user message.

Equivalent manual setup:

```bash
# Run from the antigravity-sdk-rust repository root.
cargo build --manifest-path ../tool-mapping-protocol/Cargo.toml -p tmp

export TMP_BIN=../tool-mapping-protocol/target/debug/tmp
export TMP_CONFIG_DIR=/tmp/antigravity-tmp-verification
rm -rf "$TMP_CONFIG_DIR"
"$TMP_BIN" init
ls "$TMP_CONFIG_DIR/schemas"
```

The isolated config prevents verification from overwriting normal user schemas.

The repository root is a virtual workspace. If you prefer a global install, the
correct command is:

```bash
# Run from the tool-mapping-protocol workspace root.
cargo install --path tmp
```

## 5. Run the focused tests

```bash
cargo test --manifest-path examples/agent_server/Cargo.toml
```

The tests create isolated Git repositories and schema fixtures. They verify
fuzzy branch clarification/resume, resolver traces, multi-root state, and
scratch collision suffixes.

## 6. Launch against a real workspace

```bash
TMP_NATIVE=1 \
TMP_CONFIG_DIR=/tmp/antigravity-tmp-verification \
WORKSPACE_ROOT="$(pwd)" \
cargo run --manifest-path examples/agent_server/Cargo.toml
```

Expected startup/session log:

```text
Initial workspace root (WORKSPACE_ROOT): <project>
TMP direct router enabled: binary=<tmp>, config=<config>, schemas=<count>
```

Using the browser's folder picker instead of `WORKSPACE_ROOT` is also valid.

## 7. Verify direct TMP mode

In chat:

```text
/tmp
```

This enables direct TMP mode for the session. Subsequent non-slash messages are
resolved by TMP without sending the task through Gemini. Use `/tmp off` to
disable it.

The explicit forms work without enabling persistent mode:

```text
/tmp resolve checkout attempt
/tmp run checkout attempt
/tmp schemas
```

`/tmp run` should render one `tmp_transaction`, nested resolver traces,
clarification when needed, one execution approval when required, and one
terminal result. It must not list directories or call generic command tools to
rediscover the workspace.

## 8. Verify a real data resolver

Choose an existing local branch:

```bash
git branch --format='%(refname:short)'
```

First test a missing required value:

```text
/tmp resolve git checkout
```

The UI must show searchable numbered branch choices populated by
`git:branches`. Manual input is hidden because the schema does not allow
freeform branch values.

Then test a fuzzy value. If the repository contains `attempt1`, enter:

```text
/tmp resolve git checkout attempt
```

TMP must not silently use `attempt`. It should ask whether `attempt1` is the
intended branch. Choosing it should produce a resolver trace shaped like:

```json
{
  "parameter": "target",
  "source": "git:branches",
  "cwd": "<selected-root>",
  "status": "success",
  "candidate_count": 2,
  "error": null
}
```

The candidate count varies with the repository. The required proof is that the
trace source is `git:branches`, the cwd is the selected root, and the chosen
value resumes the stored operation without another model turn.

## 9. Verify the generated `rg` schema

After changing TMP or the integration, stop the running demo with `Ctrl-C` and
restart it so the sidecar links the current `tmp-core`:

```bash
just run
```

Generate `/tmp rg` again, approve it, and wait for `tmp_generate_schema` to
finish. Then run:

```bash
just tmp-schema-check rg
```

In chat, force a resolve-only call using an intent present in the generated
schema:

```text
/tmp resolve list files searched
```

The result command must be `rg --files` or `rg --files <valid-path>`. It must
not contain `{`, `}`, or another unresolved placeholder.

Then execute the handoff:

```text
/tmp run list files searched
```

Approve `tmp_run`. Its result must include:

- `success: true`
- `exit_code: 0`
- `output.summary.text` containing the shaped ripgrep file-list result
- `output.raw_output.location` pointing under `.tmp/runs/`

## 10. Verify resolve-to-run

Ask:

```text
/tmp run show git status
```

Expected sequence:

1. one `tmp_transaction`
2. zero model calls
3. no confirmation because status is read-only
4. one successful terminal result in the selected Git root

The handoff files are written under the selected repository:

```bash
jq . .tmp/last_command.json
jq . .tmp/last_operation.json
```

If a resolved command exits nonzero, `tmp_run` now returns a failed tool result.
It must not report `Done` with `"success": false`.

## 11. Phase A MCP smoke test

Phase A exposes TMP's complete MCP surface, including generation job polling and
question-answer tools:

```bash
TMP_MCP=1 \
TMP_CONFIG_DIR=/tmp/antigravity-tmp-verification \
cargo run --manifest-path examples/agent_server/Cargo.toml
```

Use `/tmp rg` and look for `tmp_generate_schema`. Phase A is not the
workspace resolver test because its MCP subprocess does not capture the selected
session workspace. Use Phase B for Sections 5 and 6.

## Failure checklist

| Symptom | Cause | Fix |
|---|---|---|
| `git status` exits 128 | Session workspace is not a Git repository | Set `WORKSPACE_ROOT` or select a project folder |
| `tmp_resolve` always returns `NoMatch` | Config has no schemas | Run `TMP_CONFIG_DIR=... tmp init` |
| `/tmp rg` uses `RUN_COMMAND` | Native TMP tools are disabled or the old server is running | Restart with `TMP_NATIVE=1` |
| Generation cannot spawn TMP | TMP was not built and is not on `PATH` | Run `cargo build -p tmp` in `tool-mapping-protocol`, or set `TMP_BIN` explicitly |
| Schema validation reports double-brace placeholders | Schema was generated by an older TMP binary | Restart with `just run`, regenerate `/tmp <tool>`, then rerun `just tmp-schema-check <tool>` |
| Resolver evidence is empty | Selected operation has no dynamic parameter | Resolve `git checkout <existing-branch>`, not `git status` |
| `tmp_run` says `Done` after a nonzero exit | Stale binary | Rebuild and restart `agent_server` |
