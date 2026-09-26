# Design #3 — Renderer & Input Changes

> What changes in `waz/src/tui/ui.rs` (rendering) and
> `waz/src/tui/mod.rs` (input) to support the v2 schema's `ui` block.
>
> Builds on `02-proposed-schema-extension.md`. The schema is the
> contract; this doc is the implementation plan for the client.

## 1. Current state (recap)

`ui.rs:273-307` is one `match` on `TokenType` that picks a string
display. `mod.rs:222-246` is one `match` on `KeyCode` that pushes
characters into `token_values[active_token]`. Both are too thin.

The new architecture splits per-token rendering into a **component
trait** so each `UiSpec` variant owns its own draw + input code.

## 2. Component trait

```rust
// New file: waz/src/tui/component.rs
pub trait TokenComponent {
    /// Render the current state of the component into a list of
    /// ratatui `Line`s. `area_width` is the width of the form pane
    /// in cells, used for truncating long values.
    fn render(
        &self,
        f: &mut Frame,
        area: Rect,
        token: &TokenDef,
        state: &TokenState,
        is_active: bool,
    );

    /// Handle a key event. Returns `true` if the event was consumed
    /// (caller should not propagate it).
    fn handle_key(
        &mut self,
        key: KeyEvent,
        state: &mut TokenState,
        ctx: &mut App,
    ) -> bool;

    /// Current value(s) for submit. Single = `&[String]` of length 1.
    fn value(&self, state: &TokenState) -> Vec<String>;

    /// Whether the token has a valid value (used to gate submit).
    fn is_valid(&self, token: &TokenDef, state: &TokenState) -> bool;
}
```

`TokenState` is a new struct holding per-token runtime state:

```rust
pub struct TokenState {
    pub picked: Vec<usize>,           // row indices (for select-like)
    pub typed: String,                // free-text buffer
    pub resolver: ResolverRuntime,    // see §3
    pub cursor: usize,                // typed-buffer cursor
    pub filter: String,               // current combobox filter
}

pub enum ResolverRuntime {
    Idle,
    Loading,
    Loaded(Vec<serde_json::Value>),
    Error(String),
}
```

## 3. The five components

### 3.1 `TextComponent` — free-text input

- Renders: `<name>: <typed>` (with `▸` cursor) or `[___]` if empty.
- Keys: `Char` → push, `Backspace` → pop, `Left`/`Right` → move
  cursor, `Enter` → commit (closes any open dropdown), `Down` →
  open suggestions dropdown (if `filterable`).
- Suggestions: when the user types, the component queries
  `TextFilter.history` and `TextFilter.completions` and shows a
  dropdown below the field. `Up`/`Down` navigates, `Enter` picks.
- Submit-side: `value() = vec![typed]`.

### 3.2 `SingleSelectComponent` — combobox

- Renders: when closed, `<name>: <display-of-picked-row>` or
  `[Select…]`. When open, a dropdown list under the field with the
  current filter applied.
- Keys (closed): `Enter` or `Down` → open dropdown, start typing →
  open with filter, `Backspace` (on empty) → clear picked.
- Keys (open): `Up`/`Down` → move highlight, type → update filter,
  `Enter` → pick highlighted row, `Esc` → close.
- Resolver lifecycle: opening the dropdown triggers
  `state.resolver = Loading` and fires the resolver
  asynchronously (see §4). Until `Loaded`, the dropdown shows
  "Loading…" and ignores `Up`/`Down`.
- Submit-side: `value() = vec![row[ui.value]]`.

### 3.3 `MultiSelectComponent` — checkbox list

- Renders: each row as `[x] <display>` or `[ ] <display>`. The
  active row is highlighted. `min`/`max` enforced (see doc 02 §10.4).
- Keys: `Space` → toggle, `Up`/`Down` → move, `Enter` → commit
  (closes the list and returns to form), `Esc` → cancel and revert.
- Filter (if `filterable`): typing into the field narrows the list.
- Resolver lifecycle: same as `SingleSelectComponent`.
- Submit-side: `value() = rows[ui.value]` for each picked row, in
  pick order.

### 3.4 `CheckboxComponent` — single toggle

- Renders: `[x] <label>` or `[ ] <label>`.
- Keys: `Space` or `Enter` → toggle.
- Submit-side: `value() = vec!["true"]` or `vec!["false"]`.

### 3.5 `PathPickerComponent` — file/dir browser

- Two-pane layout when open: directory tree on the left, file list
  on the right. The form's token row shows the current path.
- Keys (closed): `Enter` or `Tab` → open browser.
- Keys (browser): arrow keys navigate, `Tab` switches panes, `Enter`
  selects (file → close + set; dir → cd into it), `Esc` closes
  without changing.
- Tilde expansion on the typed path. Relative paths resolve against
  `$CWD`.
- `extensions` filter: when non-empty, only files matching one of
  the listed extensions are shown.
- `must_exist`: when `true`, typed paths that don't exist show in
  red. Submit still allowed (the CLI will error).
- Submit-side: `value() = vec![typed]`.

## 4. Resolver lifecycle (lazy loading)

The combobox and multi-select components drive this state machine:

```
   ┌──────────┐   open dropdown    ┌─────────┐
   │   Idle   │ ─────────────────► │ Loading │
   └──────────┘                    └────┬────┘
        ▲                              │
        │ close                        │ rows arrive
        │                              ▼
        │                        ┌──────────┐
        └────────────────────────│  Loaded  │
             close              └────┬─────┘
                                   │ resolver fails
                                   ▼
                              ┌──────────┐
                              │  Error   │
                              └──────────┘
```

**Where the resolver runs:** in `waz/src/generate.rs`, the existing
`resolve_data_sources_pub_ctx` is split into two:

- `resolve_data_source_lazy(cmd, cwd, ctx) -> ResolverHandle` —
  spawns a `tokio::task` (or a thread, depending on the TUI
  runtime) and returns a handle.
- `poll_resolver(handle) -> Option<Result<Vec<Value>, String>>` —
  non-blocking check.

The TUI main loop (in `tui/mod.rs`) calls `poll_resolver` for every
`Loading` token at every tick. When it returns `Some`, the
component's `ResolverRuntime` transitions to `Loaded` (or `Error`).

**Cancellation:** when the user closes the dropdown, the handle is
**not** cancelled. The rows are kept in `Loaded` state. Next open is
instant. (Future: add a TTL so stale rows evict after 5 minutes.)

**Eager mode (legacy):** the v1 behavior of running all resolvers
at command-select time is preserved behind a feature flag. Default
in v2 is lazy.

## 5. Renderer dispatch in `ui.rs`

Replace the current `match &token.token_type { ... }` block with:

```rust
fn render_token(f: &mut Frame, area: Rect, token: &TokenDef, state: &TokenState, is_active: bool) {
    let component: Box<dyn TokenComponent> = match token.ui.as_ref()
        .map(|u| u.component_kind())
        .unwrap_or(UiKind::Text)  // safe default
    {
        UiKind::Text        => Box::new(TextComponent::new()),
        UiKind::SingleSelect => Box::new(SingleSelectComponent::new()),
        UiKind::MultiSelect => Box::new(MultiSelectComponent::new()),
        UiKind::Checkbox    => Box::new(CheckboxComponent::new()),
        UiKind::PathPicker  => Box::new(PathPickerComponent::new()),
    };
    component.render(f, area, token, state, is_active);
}
```

`UiKind` is a `Copy` enum derived from `UiSpec` (the
`component_kind()` method on `UiSpec` maps each variant to a
`UiKind`). The trait-object dispatch is one indirection per token
per frame — fine for the typical 3-5 tokens per command.

The form's preview line at the bottom (`build_command()` in
`app.rs:322-352`) is unchanged. The submit path reads
`token_values` via the component's `value()` method, not directly.

## 6. Input dispatch in `mod.rs`

Replace the current `KeyCode::Char(c)` arm:

```rust
} else if app.editing_tokens {
    let active = app.active_token;
    let token = &app.command_list[app.selected_command.unwrap()].tokens[active];
    let component = make_component(token);  // same factory as renderer
    let consumed = component.handle_key(key, &mut app.token_states[active], app);
    if !consumed {
        // Fall through to global keys (Tab to next token, etc.)
    }
}
```

The component decides whether to consume the key. `Tab` is *not*
consumed by components — it stays a global "next token" key. The
component only handles the keys listed in §3.

## 7. State machine integration

`App` gains two new fields:

```rust
pub struct App {
    // ... existing ...
    pub token_states: Vec<TokenState>,    // one per token of the active command
    pub resolver_handles: Vec<Option<ResolverHandle>>,  // in-flight resolvers
}
```

`token_states` is initialized in `select_command()` (currently
`app.rs` near the `select_command` method — exact line depends on
the post-audit diff) by pushing one `TokenState::default()` per
token. Cleared in `reset_to_empty()`.

## 8. Tests

Each component gets a unit test file under `waz/src/tui/components/`:

| Test | Asserts |
|---|---|
| `text::renders_empty_placeholder` | `value=[]` → line contains `[___]` |
| `text::typing_pushes_to_buffer` | Char 'a' → `typed == "a"` |
| `text::enter_with_no_picks_keeps_empty` | Submit gated by `is_valid` |
| `select::opens_dropdown_on_enter` | Resolver transitions Idle → Loading |
| `select::picks_highlighted_row` | Enter on row 3 → `value == row[ui.value]` |
| `select::filter_narrows_rows` | Type "ma" → only "main" visible |
| `multi::space_toggles_pick` | Space on row 0 → picked contains 0 |
| `multi::max_disables_pick` | Pick N rows, max=N, next Space is a no-op |
| `checkbox::space_toggles` | Space → value cycles "true"/"false" |
| `path::tilde_expands` | Typed "~/x" → value expands to `$HOME/x` |
| `path::extensions_filter_files` | List dir → only `.toml` rows visible |
| `resolver::idle_to_loading_to_loaded` | State machine walk |
| `resolver::error_state_renders_message` | `Error(s)` → red Span |
| `resolver::synthesizes_row_schema` | `row` missing → 1 column from first string field |

## 9. File-by-file change list

| File | Change |
|---|---|
| `waz/src/tui/component.rs` | New. `TokenComponent` trait, `TokenState`, `ResolverRuntime`. |
| `waz/src/tui/components/text.rs` | New. `TextComponent`. |
| `waz/src/tui/components/select.rs` | New. `SingleSelectComponent`. |
| `waz/src/tui/components/multi.rs` | New. `MultiSelectComponent`. |
| `waz/src/tui/components/checkbox.rs` | New. `CheckboxComponent`. |
| `waz/src/tui/components/path.rs` | New. `PathPickerComponent`. |
| `waz/src/tui/components/mod.rs` | New. `make_component(token) -> Box<dyn TokenComponent>`. |
| `waz/src/tui/ui.rs` | Replace `match token_type` with `make_component(token).render(...)`. ~80 LOC deleted, ~30 added. |
| `waz/src/tui/mod.rs` | Replace per-token Char handler with `make_component(token).handle_key(...)`. Add per-tick resolver poll. ~40 LOC added. |
| `waz/src/tui/app.rs` | Add `token_states`, `resolver_handles`. Wire `select_command` and `reset_to_empty`. ~25 LOC added. |
| `waz/src/generate.rs` | Split `resolve_data_sources_pub_ctx` into lazy + poll variants. `~resolve_data_source_lazy`, `poll_resolver`. |
| `waz/src/main.rs` | Initialize resolver runtime. |
| `waz/Cargo.toml` | Add `tokio` features (`rt`, `sync`) for the resolver task spawning. |

**Net LOC:** roughly +700, -120. Most of the new code is the five
component implementations and their tests.

## 10. Migration

The new components render v1 schemas correctly via the v1→v2
defaults in `02-...md` §6. The legacy `token_type: "Enum"` token
gets `UiSpec::SingleSelect` synthesized at load time. No schema
author needs to rewrite a v1 JSON.

The legacy Tab-cycling path in `mod.rs:586-642` is **removed**.
`Enum` tokens that want linear cycling should set
`ui.kind: "single_select"` with no resolver (synthesizes a
single-column row list from `values: []`).

## 11. Open items for doc 04

Doc 04 covers the LLM-driver side — the part of the system *before*
the form is shown. Things to resolve there:

1. When the LLM pre-fills a value, does the renderer highlight the
   row in the combobox or leave the dropdown closed? (Proposal:
   close it, but show "LLM suggested: <value>" above the field.)
2. When the user has typed a free-text override that *isn't* in the
   resolver output, does the form warn at submit? (Proposal: yes,
   soft warning, the user can dismiss with `Ctrl+S`.)
3. The "Provided: <value>" trace the user complained about — does
   it stay visible after the user picks something else? (Proposal:
   no, it disappears once `picked` or `typed` differs from the
   provided value.)
