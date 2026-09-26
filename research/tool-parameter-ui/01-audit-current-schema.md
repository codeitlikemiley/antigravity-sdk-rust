# Audit #1 — Current Tool-Parameter Schema and Renderer

> Scope: figure out what the existing schema can express, what it
> cannot, and why the user is seeing "Provided: go" / "Provided: did"
> with no way to pick from the 7 resolver candidates.

## 1. Where the schema lives

Per-tool JSON files at `/Volumes/goldcoders/waz/schemas/curated/*.json`.

Example: `git.json` (excerpt — `git checkout` command, line 41-49):

```json
{
  "command": "git checkout",
  "description": "Switch branches or restore files",
  "group": "git",
  "verified": true,
  "tokens": [
    {
      "name": "branch",
      "description": "Branch to checkout",
      "required": true,
      "token_type": "Enum",
      "default": null,
      "values": [],
      "flag": null,
      "data_source": { "resolver": "git:branches" }
    },
    {
      "name": "create",
      "description": "Create new branch",
      "required": false,
      "token_type": "Boolean",
      "default": "false",
      "values": null,
      "flag": "-b"
    }
  ]
}
```

## 2. Top-level shape

```json
{
  "meta":     { "tool": "git", "version": 1, "verified": true, ... },
  "commands": [ CommandDef, ... ]
}

CommandDef = {
  "command":     "git checkout",
  "description": "...",
  "group":       "git",
  "verified":    true,
  "tokens":      [ TokenDef, ... ]
}

TokenDef = {
  "name":        "branch",
  "description": "...",
  "required":    true,
  "token_type":  "String" | "Boolean" | "Enum" | "File" | "Number",
  "default":     string | null,
  "values":      string[] | null,        // static allow-list
  "flag":        string | null,           // CLI flag prefix
  "data_source": {                        // dynamic resolver
    "resolver": "git:branches",          // built-in or external name
    "parse":    "lines"                  // "lines" or "words"
  } | null
}
```

## 3. What the schema CAN express

| Field | Drives |
|---|---|
| `name` | token id, used as the positional or flag argument name |
| `description` | help text under the active token |
| `required` | whether the form blocks submit when empty |
| `token_type` | which renderer arm runs in `ui.rs:273-291` |
| `default` | pre-fill value |
| `values` | static `string[]` allow-list (used by Tab-cycling in Enum) |
| `flag` | CLI flag prefix (`-m`, `--force`, etc.) |
| `data_source.resolver` | name of a built-in resolver that returns `Vec<String>` lines |
| `data_source.parse` | how to split the resolver's raw output (`"lines"` or `"words"`) |

## 4. What the schema CANNOT express (the gap)

1. **No UI component hint.** `token_type: "Enum"` is ambiguous. It
   could be a combobox, a radio list, a multi-select. The schema
   doesn't say which.
2. **No multi-select flag.** A token that should allow 0..N picks
   (e.g. `git add <paths...>`) is modeled as a single `String`.
3. **No filter hint.** Combobox filtering is a UI concern; the schema
   can't ask for it.
4. **No structured resolver output type.** `data_source.resolver`
   returns `Vec<String>` only — a flat list of strings, one per line
   of resolver output. There is no way to model
   `Vec<{name, sha, is_current, last_commit_summary, ...}>`.
5. **No relation between tokens.** The `provider → model` cascade
   is hand-wired in `mod.rs:611-641`. There is no general
   `depends_on`, `re_resolves`, or `cascades` field.
6. **No per-token validation message.** Error text is hard-coded.
7. **No display/value separation.** The string the user picks is the
   same string that gets passed to the CLI. No way to render
   "main (3 days old)" while passing `main`.

## 5. How the current TUI renders a token

`/Volumes/goldcoders/waz/src/tui/ui.rs:273-307`:

```rust
let value_display = match &token.token_type {
    TokenType::Boolean => {
        if value == "true" { "☑ yes".to_string() } else { "☐ no".to_string() }
    }
    TokenType::Enum => {
        if value.is_empty() {
            if let Some(vals) = &token.values {
                format!("[{}]", vals.join("|"))
            } else {
                "[___]".to_string()
            }
        } else {
            value.clone()
        }
    }
    _ => {
        if value.is_empty() { "[___]".to_string() } else { value.clone() }
    }
};

let cursor = if is_active { "▸" } else { " " };

lines.push(Line::from(vec![
    Span::styled(format!("  {} ", cursor), Style::default().fg(Color::Yellow)),
    req_marker,
    Span::styled(format!("{}: ", token.name), name_style),
    Span::styled(
        value_display,
        if is_active {
            Style::default().fg(Color::White).add_modifier(Modifier::UNDERLINED)
        } else {
            Style::default().fg(Color::Gray)
        },
    ),
]));
```

**It's a single `Span` of text.** No combobox. No checkbox. No
dropdown. No list.

## 6. How the user edits the value

`/Volumes/goldcoders/waz/src/tui/mod.rs:222-246` — `KeyCode::Char`:

```rust
} else if app.editing_tokens {
    handle_token_char(app, c);
}
```

`handle_token_char` (defined inline) calls
`app.token_values[app.active_token].push(c)`. That's it. **Free-text
typing into the token's `String` buffer.**

For `Enum`, the only way to pick from the resolved list is:

- **Tab** in `handle_tab` (`mod.rs:604-642`): cycles through
  `values[(idx+1) % values.len()]`. Linear cycle, no filter, no
  jump-to-letter.
- Type the value manually.

The resolved candidates from `data_source.resolver` are loaded into
`token.values` (a `Vec<String>`) but the user never sees them as a
list. They only see one value at a time, in the cycle.

## 7. The "Provided: go" / "Provided: did" trace — root cause

Two separate paths land in the same `target` text field:

### Path A — AI auto-fill

File: `/Volumes/goldcoders/waz/src/resolve.rs:226-274` (`resolve`)

1. `resolve(query="go and git checkout attempt", cwd)` is called.
2. `resolve_data_sources_pub_ctx` invokes the `git:branches` resolver
   and populates `command.tokens[i].values = vec!["main", "tmp", ...]`
   (~7 candidates).
3. `build_resolve_prompt` (line 277) embeds those values into the
   LLM prompt so it can pick the right one.
4. LLM returns JSON like:
   ```json
   { "command": "git checkout <branch>",
     "tokens_filled": [
       { "name": "branch", "value": "go", "source": "query keyword" }
     ] }
   ```
5. The LLM may interpret the user's literal word "go" as the branch
   name (it's a substring of "checkout attempt" / a word in the query)
   and pre-fill `target = "go"`.
6. The form is shown to the user with `target = "go"` and the label
   "Provided: go".

### Path B — Direct UI form

The trace the user shared has no `ai_messages`, no LLM call — it's a
direct form prompt:

```json
{
  "cwd": "/Volumes/goldcoders/leptos_wasi",
  "query": "go and git checkout attempt",
  "resolver_traces": [{
    "candidate_count": 7,
    "cwd": "...",
    "parameter": "target",
    "source": "git:branches",
    "status": "success"
  }],
  "tool": "git"
}
```

In this path, the LLM *driver* (the agent that talks to `waz`) is
given a `target` parameter with no schema hint. The driver decides
what to put in the box, taking the user's literal words ("go", "did")
as the value. The resolver runs (7 candidates) but its result is shown
to the user as a *trace* — not wired into the input control.

### Common cause

Either way, the value the user sees in the field is a raw `String`. They
have no way to pick from the 7 candidates the resolver found. The
component is fixed by `parameter: "string"` (in Path B) or
`token_type: "Enum"` (in Path A) — neither signal says "render as a
combobox".

## 8. Where to fix

### Schema layer (the most important)
Add a `ui` block to each `TokenDef` so the tool author can declare the
component kind, whether it's a multi-select, whether it's filterable,
and which field of the resolved row is the value vs the display.

### Resolver layer
Allow resolvers to return structured rows (not just `Vec<String>`), so
the renderer can show rich rows like "main (3 days old) ★ current".

### Renderer layer (`ui.rs`)
Branch on `ui.kind`, not just `token_type`:
- `text` → existing free-text `Span`
- `single_select` → combobox (list of options, ←/→/Enter to pick,
  type-to-filter)
- `multi_select` → checkboxes ([x] / [ ]) with cursor and Space to
  toggle
- `checkbox` → single toggle
- `path_picker` → file browser

### Input layer (`mod.rs`)
Wire new keybindings to the new components (←/→ for combobox, Space
for checkboxes, type-to-filter).

### LLM-driver layer
For Path B: when a parameter has a `ui.kind: "single_select"` and a
resolver, the driver should:
- **NOT** fill the parameter with literal query words
- Show the resolver's candidates to the user as a list
- Let the user pick before submit
- Only fall back to free text if the user types something not in the
  list (and even then, prefer to show a "use literal" option)

## 9. Next step

Design #2: full field-by-field `ui` block, `data_source.returns`
variants, validation rules, and migration plan for the 30+ existing
schema files in `waz/schemas/curated/`.

### Open questions to resolve before #2

1. **Where do structured resolver rows come from?** New resolver API
   returning `Vec<serde_json::Value>`? Or keep `Vec<String>` and
   accept that display == value? (Affects whether "main (current)" can
   ever show.)
2. **Does the schema have to remain JSON, or can it move to TOML/Rust?**
   JSON is more editor-friendly but doesn't allow comments or refs.
3. **Multi-select storage:** `Vec<String>` in `token_values`? Comma-
   joined string? `tokens: Vec<TokenInstance>` model?
4. **Filterable combobox: server-side or client-side filter?** For
   1k+ candidates (e.g. `git log -n <count>` over a big repo) the
   current "load all" resolver model is already slow. Type-to-filter
   in a combobox may need lazy loading.
5. **Path picker:** is this in scope for the same schema, or a
   separate UI affordance? `File` token type exists but has no
   browser today.
