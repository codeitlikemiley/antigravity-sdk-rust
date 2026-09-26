# Design #2 — Schema Extension (proposed)

> Built on the 5 decisions in `00-design-decisions.md`:
> structured resolver rows, TOML primary format, `Vec<String>` for
> multi-select, lazy-load filterable combobox, path picker in the
> same schema.

## 1. Top-level TokenDef (v2)

```toml
# Before (v1, JSON only)
{ "name": "branch", "token_type": "Enum", "values": [],
  "data_source": { "resolver": "git:branches" } }

# After (v2, TOML preferred, JSON still supported)
[[commands.tokens]]
name        = "branch"
description = "Branch to checkout"
required    = true
token_type  = "String"  # submit-side serialization
flag        = null

[data_source]
resolver = "git:branches"
returns  = "list<object>"

[data_source.row.name]
type  = "string"
label = "Branch"

[data_source.row.sha]
type  = "string"
label = "SHA"

[data_source.row.is_current]
type  = "bool"
label = "Current branch"

[ui]
kind        = "single_select"
filterable  = true
display     = "name"
value       = "name"
description = "sha"
badge       = "is_current"
```

## 2. The new `ui` block

A discriminated block on `TokenDef`. Drives the renderer.

```rust
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiSpec {
    /// Free-text input. Default when no `ui` is present.
    Text {
        #[serde(default)]
        filterable: bool,
    },
    /// Single-value picker from a resolver's rows.
    SingleSelect {
        #[serde(default = "default_true")]
        filterable: bool,
        display: String,         // dot-path into the row
        value: String,           // dot-path into the row
        #[serde(default)]
        description: Option<String>,  // secondary line
        #[serde(default)]
        badge: Option<String>,        // inline tag (e.g. "current")
    },
    /// 0..N-value picker from a resolver's rows.
    MultiSelect {
        #[serde(default = "default_true")]
        filterable: bool,
        display: String,
        value: String,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        badge: Option<String>,
        #[serde(default)]
        min: Option<usize>,
        #[serde(default)]
        max: Option<usize>,
    },
    /// Single boolean toggle.
    Checkbox {
        /// Label shown next to the box. Defaults to `token.name`.
        #[serde(default)]
        label: Option<String>,
    },
    /// Path / directory picker.
    PathPicker {
        mode: PathMode,          // "file" | "dir"
        #[serde(default)]
        extensions: Vec<String>, // e.g. [".toml"]
        #[serde(default = "default_true")]
        must_exist: bool,
    },
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug)]
#[serde(rename_all = "snake_case")]
pub enum PathMode { File, Dir }
```

## 3. The new `data_source` block

```rust
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DataSource {
    pub resolver: String,        // "git:branches", "cargo:packages", ...
    #[serde(default = "default_returns")]
    pub returns: ResolverReturns,
    #[serde(default = "default_parse")]
    pub parse: ParseMode,        // legacy: "lines" | "words"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row: Option<RowSchema>,  // only meaningful when returns = "list<object>"
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ResolverReturns {
    /// Resolver returns Vec<String> (legacy).
    ListString,
    /// Resolver returns Vec<serde_json::Value> (structured rows).
    ListObject,
}

fn default_returns() -> ResolverReturns { ResolverReturns::ListString }
```

## 4. RowSchema (new)

```rust
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RowSchema {
    /// Map of field name → column descriptor.
    /// Order in the BTreeMap (or the JSON object for JSON files)
    /// determines render order.
    pub fields: BTreeMap<String, ColumnSpec>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ColumnSpec {
    #[serde(rename = "type")]
    pub type_: ColumnType,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug)]
#[serde(rename_all = "snake_case")]
pub enum ColumnType { String, Bool, Number }
```

In TOML:

```toml
[data_source.row]
name        = { type = "string", label = "Branch" }
sha         = { type = "string", label = "SHA" }
is_current  = { type = "bool",   label = "Current" }
```

## 5. Full v2 TokenDef

```rust
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TokenDef {
    pub name: String,
    pub description: String,
    pub required: bool,
    pub token_type: TokenType,        // unchanged
    pub default: Option<String>,
    pub values: Option<Vec<String>>,  // static allow-list (legacy)
    pub flag: Option<String>,
    pub data_source: Option<DataSource>, // v2: with returns/row
    pub ui: Option<UiSpec>,            // v2: new field
    // v2 deferred:
    // pub depends_on: Option<DependsOn>,
}
```

## 6. Backwards compatibility

A v1 schema is still loadable. The migration rules:

| v1 field | v2 behavior |
|---|---|
| `token_type: "Enum"` + `data_source.resolver` | `ui.kind` defaults to `SingleSelect` (filterable=true, `display = "name"`, `value = "name"`) |
| `token_type: "Enum"` + no resolver, just `values: [...]` | `ui.kind` defaults to `SingleSelect` (filterable=false, rows = the static `values`) |
| `token_type: "File"` | Mapped to `token_type: "Path"` with `ui.kind: "PathPicker { mode: File }` |
| `token_type: "Boolean"` | `ui.kind` defaults to `Checkbox` |
| `token_type: "String"` | `ui.kind` defaults to `Text` |
| `data_source` with no `returns` | Defaults to `ListString` (legacy behavior unchanged) |
| No `ui` block at all | Rendered with the `token_type`-driven default above |

## 7. The "display / value" rule

`ui.display` and `ui.value` are dot-paths into a row object.

- `name` → `row["name"]` (or `row.name`)
- `name` is also valid as `.name` and `$.name` for JSONPath users
- The first segment of a multi-segment path is currently not
  supported (D6 below)

```rust
fn resolve_path<'a>(row: &'a serde_json::Value, path: &str) -> Option<&'a serde_json::Value> {
    let path = path.trim_start_matches('$').trim_start_matches('.');
    row.get(path)
}
```

For `Vec<String>` rows (legacy), the row is `serde_json::Value::String(s)`,
and the path `"name"` looks up the synthetic `"name"` field which
equals the string itself.

## 8. JSON ↔ TOML round-trip

Both formats deserialize into the same `TokenDef` struct. There is no
information loss. A round-trip test:

```rust
#[test]
fn json_toml_roundtrip() {
    let json = r#"{
      "name": "branch",
      "token_type": "String",
      "data_source": { "resolver": "git:branches", "returns": "list<object>" },
      "ui": { "kind": "single_select", "display": "name", "value": "name" }
    }"#;
    let from_json: TokenDef = serde_json::from_str(json).unwrap();
    let toml = toml::to_string(&from_json).unwrap();
    let from_toml: TokenDef = toml::from_str(&toml).unwrap();
    assert_eq!(from_json.name, from_toml.name);
    assert_eq!(from_json.ui.is_some(), from_toml.ui.is_some());
}
```

## 9. Migration of existing schemas

`waz/schemas/curated/*.json` (12 files: `git`, `cargo`, `npm`, etc.)
need to be either:
- **(a) Untouched** — keep JSON, the loader applies the v1→v2
  defaults, no schema author work needed
- **(b) Re-written in TOML** — the `waz migrate-schema` command
  converts JSON to TOML for the human-authored schemas
- **(c) Auto-generated by `waz generate`** — leave JSON, the
  generator can keep emitting JSON for the v1 release

**Recommendation:** ship (a) for v1, ship (b) in v1.1, leave (c) as a
v2 conversation. The user can write new schemas in TOML today; the
loader accepts both.

## 10. Resolutions to the open items

The 5 open items from earlier drafts are resolved below. The
implementation in `waz` should follow these decisions verbatim.

### 10.1 Dot-path DSL — `name` (RFC 1: tiny DSL)

**Decision:** accept three equivalent forms, normalize to one internally.

| Form in schema | Resolves to |
|---|---|
| `name` | `row["name"]` |
| `.name` | `row["name"]` |
| `$.name` | `row["name"]` |

Multi-segment paths (`author.name`) are **not** supported in v1.
Rationale: row schemas in v1 are flat (BTreeMap of `ColumnSpec`).
When we add nested rows in v2, we can adopt RFC 9535 JSONPath proper.

```rust
/// Resolve a tiny dot-path against a JSON object row.
/// Accepted forms: "name", ".name", "$.name". Returns None on
/// any other shape (including multi-segment paths).
pub fn resolve_dot_path<'a>(
    row: &'a serde_json::Value,
    path: &str,
) -> Option<&'a serde_json::Value> {
    let p = path.trim();
    let p = p.strip_prefix('$').unwrap_or(p);
    let p = p.strip_prefix('.').unwrap_or(p);
    if p.is_empty() || p.contains('.') {
        return None;
    }
    row.get(p)
}
```

The renderer **must not** crash on a malformed path. A bad path
silently falls back to the row's JSON debug print (or the
synthetic `value` column — see 10.2). A debug log line is emitted.

### 10.2 Auto-generated schema fallback when `row` is missing

**Decision:** the loader synthesizes a single-column row schema for
`list<object>` resolvers that have no `row` declaration.

Synthetic rules:
- If the row has exactly one field, that field is named `value`.
- If the row has multiple fields, the first **string** field is
  named `value` and the others are dropped (with a warning).
- If no string field exists, the row is `serde_json::Value::to_string()`
  in a synthetic `value` field.

This means `waz generate <tool>` (which doesn't know the row
shape) can emit `returns: "list<object>"` with no `row` block, and
the renderer falls back to the legacy single-column behavior
without losing any data.

```rust
fn synthesize_row_schema(sample: &serde_json::Value) -> RowSchema {
    let mut fields = BTreeMap::new();
    if let Some(obj) = sample.as_object() {
        if obj.len() == 1 {
            if let Some((k, _)) = obj.iter().next() {
                fields.insert(k.clone(), ColumnSpec {
                    type_: ColumnType::String,
                    label: None,
                });
            }
        } else if let Some((k, _)) = obj.iter()
            .find(|(_, v)| v.is_string())
        {
            fields.insert(k.clone(), ColumnSpec {
                type_: ColumnType::String,
                label: None,
            });
            // Drop the others (caller logs the count of dropped fields).
        }
    } else {
        // Primitive row (number, bool, etc.) — wrap in "value".
        fields.insert("value".to_string(), ColumnSpec {
            type_: ColumnType::String,
            label: None,
        });
    }
    RowSchema { fields }
}
```

### 10.3 `UiSpec::Text.filterable` semantics

**Decision:** the filter combines **two** resolvers, configured
explicitly. `filterable: true` alone is not enough.

```rust
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TextFilter {
    /// Resolver for command history (the user's past inputs for this token).
    /// Example: "waz:history:<token_name>".
    pub history: String,
    /// Resolver for completions (filesystem paths, branch names, etc.).
    /// Example: "fs:paths", "git:branches".
    pub completions: Option<String>,
    /// Max number of suggestions shown.
    #[serde(default = "default_max_suggestions")]
    pub max_suggestions: usize,
}

fn default_max_suggestions() -> usize { 20 }
```

`UiSpec::Text { filterable: true }` is shorthand for "filter against
history only". The renderer constructs a default `TextFilter` with
`history = "waz:history:<name>"` and `completions = None`.

A token with both filter sources (`history` and `completions`) shows
two sections in the dropdown:
- "Recent" — from `history`
- "Suggestions" — from `completions`

The two lists are merged by the resolver at the TUI layer
(`resolve_data_sources_pub_ctx` already supports running multiple
resolvers; we just add a merge policy).

### 10.4 `MultiSelect.max` enforcement

**Decision:** disable the picker when `max` is reached. Do not
reject picks with a toast (toasts are visual noise in a TUI).

```rust
fn toggle_pick(&mut self, row_index: usize) {
    if self.picked.contains(&row_index) {
        self.picked.remove(&row_index);
        return;
    }
    if let Some(max) = self.ui.max {
        if self.picked.len() >= max {
            // Disabled: beep the terminal, no state change.
            return;
        }
    }
    self.picked.insert(row_index);
}
```

For the **keyboard** path, the same check runs in `handle_key`.
For the **mouse** path, the row's `Span` is rendered with a
dimmed style when `picked.len() == max`.

`min` is enforced at submit time, not pick time. If the user
submits with fewer than `min` picks, the form shows an error
"requires at least N selections" on the token (same as `required: true`
for a single value).

### 10.5 `examples/git.toml` reference

**Decision:** ship a reference TOML schema in
`waz/schemas/examples/git.toml`. See `05-reference-git-toml.md` for
the full file. The reference is also the source of truth for the
JSON→TOML migration in §9 — the auto-generated JSON keeps working,
the reference TOML is what new schemas look like.

## 11. Resolved open items (round 2)

Nothing new in this round. The next doc picks up from here.

## Next doc

See `03-proposed-renderer-changes.md` for the renderer side.
