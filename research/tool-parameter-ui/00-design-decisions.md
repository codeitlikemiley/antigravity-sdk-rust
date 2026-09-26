# Design Decisions (round 1)

Captured 2026-06-07 from the user, in response to the 5 open questions
in `01-audit-current-schema.md` §9.

## D1. Structured resolver rows (not `Vec<String>`)

Resolvers return `Vec<serde_json::Value>` (an ordered list of JSON
objects). Each row is keyed by the tool author.

**Implication:** The `data_source` block needs a new `returns` field
and a `row` schema describing the fields the renderer can use.

```json
{
  "data_source": {
    "resolver": "git:branches",
    "returns": "list<object>",
    "row": {
      "name":     { "type": "string", "label": "Branch" },
      "sha":      { "type": "string", "label": "SHA" },
      "is_current": { "type": "bool", "label": "Current" },
      "last_commit": { "type": "string", "label": "Last commit" }
    }
  }
}
```

Backwards compat: resolvers that don't declare `returns` default to
`"list<string>"` (the old behavior). The renderer treats the whole
row as a single string column with `value` = the string.

**Build-time cost:** Each `git:branches`-style resolver in
`waz/src/generate.rs` needs to learn to emit JSON rows, not just
plain text. See TODO in §"Resolver migration" below.

## D2. Move schema to TOML (out of JSON)

Tool authors can write `<tool>.toml` instead of `<tool>.json`. Both
will be loaded for the v0 release; JSON is the legacy fallback.

**Why TOML wins for tool authors:**
- comments (for documenting non-obvious resolver behavior)
- multi-line strings (descriptions with examples)
- refs/aliases (define a `path = { flag = "--path", token_type =
  "String" }` once, reuse across commands)
- less quoting pain (`"branch to checkout"` vs `"branch to checkout"`)

**Why not Rust:** TOML is still a plain data file you can review in a
PR, but it's far more readable than nested JSON for humans writing
schemas by hand.

**JSON stays supported** for the verified/curated schemas in
`waz/schemas/curated/` and any tool that has an auto-generated
schema (e.g. `waz generate <tool>` from a binary's `--help`).

**Format detection:** file extension. `*.toml` → `toml::from_str`.
`*.json` → `serde_json::from_str`. Same in-memory `SchemaFile` struct.

**Implication:** the schema extension in D3 must be expressible in
both TOML and JSON. That means no TOML-specific magic like anchors
or tables-in-tables for the v1 design — keep it to plain keys.

## D3. Multi-select storage: `Vec<String>`

`token_values: Vec<Vec<String>>` (one `Vec<String>` per token, empty
`Vec` = no selection).

**Why not comma-joined:** it would force escaping for any value
containing a comma, and it conflates "value contains a comma" with
"value is a list".

**Why not `Vec<TokenInstance>`:** over-engineering for v1. A
`Vec<String>` per token is enough; cascades and structured
multi-select are a v2 problem.

**Submit-side:** in `build_command()` (`ui/app.rs:335-344`),
multi-select tokens emit their values as repeated positional args
or repeated flags. Order preserved from the user's pick order.

```rust
TokenType::MultiSelect => {
    let vals = &token_values[i];
    if let Some(ref f) = token.flag {
        for v in vals {
            parts.push(f.clone());
            parts.push(v.clone());
        }
    } else {
        for v in vals {
            positional_args.push(v.clone());
        }
    }
}
```

## D4. Lazy-load, filterable combobox

Resolver data is fetched on-demand when the user activates the
combobox (focuses the field), not eagerly when the command is
selected.

**Today:** `resolve_data_sources_pub_ctx` is called in
`resolve()` for every command *before* the LLM call. For
`git log -n <count>` over a large repo, the resolver might shell
out to `git for-each-ref` and return 1000+ branches — slow.

**Proposal:** Two-phase fetch:
1. **Schema-load phase:** when a command is selected, only the
   schema-level `TokenDef` is loaded. The `data_source` is *not*
   resolved yet.
2. **Activation phase:** when the user tabs to / focuses a token
   with a `data_source`, the renderer fires the resolver
   asynchronously. The token shows a spinner (or "Loading…")
   while the resolver runs.
3. **Filter phase:** once the rows arrive, the combobox shows them
   and applies a substring/prefix filter as the user types.

**Renderer state per token:**
```rust
enum ResolverState {
    Idle,                    // never resolved
    Loading,                 // in flight
    Loaded(Vec<Row>),        // ready, full list in memory
    Error(String),           // resolver failed
}
```

For very large result sets (D4 follow-up, v2): resolver streams rows
in pages, filter happens server-side. **v1 keeps the in-memory model
but caps resolver results at e.g. 1000 rows with a warning.**

**Type-to-filter behavior:** the combobox's text input is *also* the
filter input. If the typed string matches an exact row's primary
field, that row is selected on Enter. If not, the literal typed
string is used as a free-text override (with a "use literal"
hint shown).

## D5. Path picker in same schema

`token_type: "Path"` (new) gets a built-in path-picker component
in the renderer. Same `ui.kind: "path_picker"` driving logic.

**Component behavior:**
- Shows a text field with the current path and a `[Browse…]` button.
- `Enter` on the field opens a directory tree (left pane) and a
  file list (right pane). `Tab` switches panes. `Enter` selects
  and returns to the form. `Esc` cancels.
- `~` expands to `$HOME`. Relative paths resolve against `$CWD`.
- If the path doesn't exist, the field shows in red but doesn't
  block submit (CLI will fail with a clear error if needed).

**Cascade use case:** `cargo run --manifest-path <PATH>` — once the
manifest path is picked, the `package` token's resolver can be
scoped to that Cargo workspace.

**Schema:**
```json
{
  "name": "manifest_path",
  "token_type": "Path",
  "flag": "--manifest-path",
  "ui": {
    "kind": "path_picker",
    "mode": "file" | "dir",
    "extensions": [".toml"],
    "must_exist": true
  }
}
```

**Implication:** the `File` token type (existing) is **subsumed** by
`Path`. Old schemas with `token_type: "File"` get a one-time
migration to `token_type: "Path"`.

## Summary of new fields per TokenDef

| Field | Type | When |
|---|---|---|
| `data_source.returns` | `"list<string>" \| "list<object>"` | v1 |
| `data_source.row` | object map (only if `returns: "list<object>"`) | v1 |
| `ui.kind` | `text \| single_select \| multi_select \| checkbox \| path_picker` | v1 |
| `ui.multiple` | bool (alias for `kind: "multi_select"` for compactness) | v1 |
| `ui.filterable` | bool | v1 |
| `ui.display` | JSONPath-like string into the row | v1 |
| `ui.value` | JSONPath-like string into the row | v1 |
| `ui.description` | JSONPath-like string (secondary line) | v1 |
| `ui.badge` | JSONPath-like string (inline tag) | v1 |
| `ui.mode` | `file` \| `dir` (only for `path_picker`) | v1 |
| `ui.extensions` | string[] (only for `path_picker`) | v1 |
| `ui.must_exist` | bool (only for `path_picker`) | v1 |
| `depends_on` | object map (token name → resolver re-trigger rule) | v2 (deferred) |

## Open questions for the next round

1. **JSONPath or just dot-paths?** RFC 9535 JSONPath is overkill for
   one-level fields like `$.name`. Suggest a tiny DSL: `name` or
   `.name` or `$.name` all work; no recursion, no filters, no
   wildcards.
2. **Where does `data_source.row` live for the `waz generate` path?**
   Auto-generated schemas don't know the row shape ahead of time.
   Suggest: leave `row` empty, renderer falls back to a single
   `name` column from the first string field of the row.
3. **Should `ui.kind: "checkbox"` be required to also have
   `token_type: "Boolean"`?** Or is the schema author allowed to
   express it either way? Suggest: `ui.kind` wins for rendering,
   `token_type` wins for submit-side serialization. The two are
   orthogonal.
