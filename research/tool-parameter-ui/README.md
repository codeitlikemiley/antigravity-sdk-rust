# Tool Parameter UI — Research Findings

This folder holds the audit and design notes for fixing the broken
token-input UX in `waz` (and any sibling tool that uses the same TMP
schema).

## Problem statement (one paragraph)

The `waz` tool exposes a "natural language → CLI" flow where the user
types a query, the LLM picks a command and pre-fills its tokens, and
the user is shown a confirmation form. Tokens that need a value from a
resolver (e.g. `branch` from `git:branches`) currently render as a free
`String` text field. The resolver is called, returns ~7 candidates, but
its output is shown to the user only as a "trace" — never wired into
the input control. The user can only:
- accept whatever literal string the LLM pre-filled (e.g. "go"),
- or type into the same text field to override it.

The user has no way to pick from the 7 resolved candidates as a list.

## Documents in this folder

| File | Purpose |
|---|---|
| `00-design-decisions.md` | Round-1 decisions: structured resolver rows, TOML primary, `Vec<String>` multi-select, lazy filterable combobox, path picker in same schema. |
| `01-audit-current-schema.md` | Audit #1: what the schema can express today, what it cannot, how the current TUI renders tokens, and the root cause of the "Provided: go" / "Provided: did" bug. |
| `02-proposed-schema-extension.md` | Design #2: full v2 `TokenDef` (new `ui` block, `data_source.returns`/`row`, v1→v2 migration rules, JSON↔TOML round-trip, migration plan for existing schemas). Includes §10 resolutions to the 5 open items. |
| `03-proposed-renderer-changes.md` | Design #3: `TokenComponent` trait, the five component impls, lazy resolver lifecycle, per-file change list, tests. |
| `04-llm-driver-changes.md` | Design #4: Path A (`waz::resolve`) and Path B (agent host) changes, `Confidence` enum, `risk` meta field, new `waz candidates` endpoint, end-to-end flow. |
| `05-reference-git-toml.md` | The canonical v2 schema for `git` in TOML, exercising every `ui` variant. Source of truth for the new format. |
| `99-glossary.md` | Glossary of terms used across the docs (`token`, `resolver`, `data_source`, `candidate`, `provided`, etc.). |

## Source files referenced

| File | Role |
|---|---|
| `/Volumes/goldcoders/waz/schemas/curated/git.json` | Example v1 schema. The `git.checkout` command's `branch` token is the canonical example. |
| `/Volumes/goldcoders/waz/src/tui/app.rs` | `App` state, `TokenType` enum, `TokenDef` shape. |
| `/Volumes/goldcoders/waz/src/tui/ui.rs` | TUI renderer. Lines 273-307 are where `value_display` is built per token. |
| `/Volumes/goldcoders/waz/src/tui/mod.rs` | Keyboard input handling. `handle_tab` (line 586), `handle_token_char`, `KeyCode::Char` (line 222) are the relevant entry points. |
| `/Volumes/goldcoders/waz/src/resolve.rs` | LLM-driven resolver. `build_resolve_prompt` (line 277) embeds resolver output into the LLM prompt; `parse_resolve_response` (line 350) consumes the LLM's JSON. |
| `/Volumes/goldcoders/waz/src/generate.rs` | Schema loader and `resolve_data_sources_pub_ctx` (the function that runs each `data_source.resolver`). |

## Implementation status

| Phase | Status |
|---|---|
| Audit | Complete (`01-audit-current-schema.md`) |
| Decisions | Complete (`00-design-decisions.md`) |
| Schema design | Complete (`02-proposed-schema-extension.md`) |
| Renderer design | Complete (`03-proposed-renderer-changes.md`) |
| LLM-driver design | Complete (`04-llm-driver-changes.md`) |
| Reference schema | Complete (`05-reference-git-toml.md`) |
| Code: `TokenComponent` trait | Not started |
| Code: 5 component impls + tests | Not started |
| Code: lazy resolver runtime | Not started |
| Code: `waz::headless::list_candidates` | Not started |
| Code: v1→v2 migration helpers | Not started |
| Code: ship `examples/git.toml` | Not started |
| Migration of 12 curated JSON schemas | Not started (do these last, after the new code is stable) |

## Open items (carry-over)

These are the items intentionally deferred, listed for the
implementer:

1. **Per-token `risk` override** (doc 04 §3.2, doc 05 "Per-token
   `risk` override") — needed for `git push --force` and similar
   destructive flags. v2 schema extension.
2. **Explicit `depends_on`** (doc 05 "Cascades") — implicit cascades
   work for v1; explicit declaration is a v2 follow-up.
3. **TOML key parity audit** — every field in the v2 schema must
   have a TOML spelling tested. Run `waz schema validate
   examples/git.toml` against a partial implementation to find
   mismatches.
4. **JSON auto-generated schemas** — `waz generate <tool>` needs a
   `--v2` flag to emit the new fields. Until then, the v1→v2
   defaults cover them.

## Next step (when implementation begins)

1. Land the schema structs + v1→v2 defaulting in `waz/src/`. Test
   that `waz/schemas/curated/*.json` still loads.
2. Build `TokenComponent` trait + `TextComponent` (smallest piece).
   Wire it through `ui.rs` and `mod.rs`. Existing v1 behavior must
   be byte-identical.
3. Build the four other components one at a time, each with its
   tests. Each lands as a separate commit.
4. Split `resolve_data_sources_pub_ctx` into lazy + poll. Switch the
   `select_command` flow to lazy.
5. Land `waz::headless::list_candidates` + the `--candidates` flag.
6. Migrate one tool by hand as a pilot (`cargo` is a good first
   candidate — its `package` token maps cleanly to `single_select`).
7. Migrate the other 11 tools.
8. Ship `examples/git.toml` as the reference.
