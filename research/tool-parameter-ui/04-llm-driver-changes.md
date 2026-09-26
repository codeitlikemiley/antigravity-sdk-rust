# Design #4 — LLM Driver Changes

> What changes in the layer **above** the form — the LLM-driven
> auto-fill in `waz/src/resolve.rs` and the agent-host driver that
> calls `waz` with a query. These are the two paths that pre-fill
> the form with bad values ("go", "did", etc.) and the focus of
> the original bug report.
>
> Builds on `02-proposed-schema-extension.md` (schema) and
> `03-proposed-renderer-changes.md` (renderer).

## 1. The two paths (recap from doc 01 §7)

**Path A — AI auto-fill (`waz::resolve`)**

1. `resolve(query, cwd)` is called by the TUI when the user hits
   `?` or types a question into the AI prompt.
2. Resolvers run, populate `command.tokens[i].values`.
3. `build_resolve_prompt` embeds those values into the LLM prompt.
4. LLM returns JSON; the LLM may pick a wrong value (e.g. the
   literal word "go" from the user query).
5. Form is shown with `target = "go"` and "Provided: go".

**Path B — Direct UI form (agent host)**

1. The agent host decides to call a `git.checkout` tool.
2. The tool spec says `target: string` (no further structure).
3. The driver puts the user's literal word "go" in the box.
4. Resolver runs (7 candidates) but only as a trace.
5. Form is shown with `target = "go"` and "Provided: go".

Both paths share the same renderer (after doc 03 lands) but differ
in **what they pre-fill and when**.

## 2. Path A — `waz::resolve` changes

### 2.1 The current LLM prompt (resolve.rs:319-346)

```text
You are a CLI command resolver. Given TMP schemas with REAL resolved
data source values, pick the BEST matching command and fill its tokens.

Working directory: /Volumes/goldcoders/leptos_wasi

Available commands with their tokens:
1. `git checkout` — Switch branches or restore files
   - branch: (positional) (REQUIRED) — Branch to checkout
     valid values: ["main", "tmp", "feat-export", ...]
   - create: -b — Create new branch (default: false)

User query: "go and git checkout attempt"

CRITICAL RULES:
- Pick the SINGLE best matching command from the schemas above
- Fill tokens using ONLY the valid values shown (if values are listed)
...
```

**Bug source:** the LLM is told the valid values, but the user's
query ("go and git checkout attempt") contains "go" as a word. The
LLM may interpret "go" as a literal command intent ("go" = "perform
the action") and pick any branch at random, or worse, hallucinate
"go" as a branch name.

### 2.2 The fix: tighter rules + confidence threshold

Add three rules to the prompt:

```text
CRITICAL RULES (v2):
- Pick the SINGLE best matching command from the schemas above
- Fill tokens using ONLY the valid values shown (if values are listed)
- If the user query contains a word that is NOT a valid value and
  NOT a command intent verb (go, run, do, try, attempt, please, etc.),
  set confidence to "low" and leave that token UNFILLED in the
  JSON. The user will be asked to pick.
- If no token value can be confidently determined, set
  confidence to "low" and return tokens_filled as an empty array.
- The form will let the user pick from the resolved values
  directly, so it is ALWAYS acceptable to leave tokens_filled
  empty for a low-confidence match.
```

And update the response schema:

```json
{
  "command": "git checkout",      // no token values embedded
  "tool": "git",
  "explanation": "...",
  "confidence": "high" | "medium" | "low" | "none",
  "tokens_filled": [
    // Empty or only contains tokens the LLM is CERTAIN about.
  ]
}
```

The `waz::resolve` consumer then:
- applies the LLM-filled tokens as **suggestions** (not as the
  final value),
- shows the form with the LLM suggestion visible but the dropdown
  closed,
- waits for the user to confirm or override.

### 2.3 Confidence → UX mapping

| Confidence | UX |
|---|---|
| `high` | Run the command directly (skip the form). |
| `medium` | Show the form, pre-fill with the LLM's choices, dropdowns closed. |
| `low` | Show the form, pre-fill **only** with high-certainty choices, others empty. Dropdowns **closed**. |
| `none` | Show the form with no pre-fill. The user has to fill every token. |

For `git checkout <branch>`, the LLM should never be `high` or even
`medium` — the branch is the whole point of the command. The
renderer is responsible for letting the user pick.

### 2.4 Code changes in `resolve.rs`

```rust
// New struct, replaces the LLM-only "tokens_filled" interpretation
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolveResult {
    pub command: String,        // canonical command, no token values
    pub tool: String,
    pub explanation: String,
    pub confidence: Confidence,
    pub tokens_filled: Vec<TokenFill>,  // suggestions only
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Confidence { High, Medium, Low, None }
```

The TUI's caller (the form-population code) reads
`ResolveResult.tokens_filled` and applies each as a **suggestion**:

```rust
fn apply_suggestions(result: &ResolveResult, app: &mut App) {
    for fill in &result.tokens_filled {
        if let Some(idx) = app.token_states.iter().position(|s| s.token_name == fill.name) {
            // Mark as suggested, do not commit.
            app.token_states[idx].suggested = Some(fill.value.clone());
            app.token_states[idx].suggested_source = Some(fill.source.clone());
        }
    }
}
```

The renderer's "Provided:" line (see doc 03 §3.1) shows
`suggested` until the user has typed or picked something.

## 3. Path B — agent-host driver changes

The agent host is *not* part of the `waz` repo. It's the layer that
calls `waz` (or the future MCP-tool surface) with a `target`
parameter. Two changes are needed:

### 3.1 Don't pre-fill from query words

The driver should not put the user's literal words into a `target`
parameter. Instead, when a parameter has a `ui.kind:
"single_select"` and a `data_source.resolver`, the driver should:

1. Call the resolver itself (or ask `waz` to expose a "list
   candidates" endpoint — see §5).
2. Pass the **list of candidates** to the form, not a single value.
3. Let the form render the combobox; the user picks.

If the driver must pre-fill (e.g. for batch/automated use), it
should pre-fill with a value that's in the resolver's output. If
it can't find one, leave it empty.

### 3.2 Ask-before-fill for high-impact tools

For destructive tools (`git push --force`, `rm -rf`, etc.), the
driver should never pre-fill from the LLM. It should always show
the form, even with high confidence, so the user sees the
command that will run.

This is enforced by a new schema field:

```toml
[meta]
tool = "git"
risk = "medium"   # low | medium | high
```

`risk = "high"` means: never skip the form, even on
`confidence = "high"`. The driver should refuse to auto-run.

### 3.3 Spec the parameter type, not just the name

The agent-host tool spec should mirror the v2 schema, not the v1
"all strings" spec. The driver receives:

```json
{
  "name": "branch",
  "type": "string",
  "ui": { "kind": "single_select" },
  "data_source": { "resolver": "git:branches" }
}
```

…and renders a combobox. The user picks. No more "Provided: go".

## 4. The "Provided" line in the renderer

Doc 03 §3.1 mentions "Provided: <value>" as a trace. Here is the
exact behavior:

| State | What the user sees |
|---|---|
| `suggested.is_none()` | No "Provided" line. |
| `suggested.is_some()` and `picked.is_empty()` and `typed.is_empty()` | `↳ Provided: <value>  (Tab to accept, type to override)` |
| `suggested.is_some()` and (`picked` or `typed` differ) | The "Provided" line stays but is dimmed. (User can still revert with `Ctrl+Z`.) |
| `suggested.is_some()` and (`picked` or `typed` equals `suggested`) | The "Provided" line disappears (it's been accepted). |

The "Provided" line is **never** an input — it's a hint. The user
can always type to override; if the typed string is in the resolver
list, it becomes a pick. If not, it becomes a free-text value
(marked with a `(literal)` suffix in the form preview).

## 5. New endpoint: `waz candidates`

For Path B to work without re-running the resolver inside the
agent host, `waz` should expose a thin "list candidates" endpoint:

```rust
// waz/src/headless.rs
pub fn list_candidates(
    tool: &str,
    command: &str,
    token: &str,
    cwd: &str,
) -> Result<Vec<serde_json::Value>, String> {
    // 1. Load the schema for `tool`.
    // 2. Find the command, find the token, find its data_source.
    // 3. Run the resolver.
    // 4. Return the structured rows (or strings, for legacy).
}
```

The driver calls this, gets a list, and passes it through to the
form. The form renders a combobox from the list, no resolver call
needed on the form side.

**`waz` as a library:** the `list_candidates` function is the entry
point for any non-TUI consumer (the agent host, an IDE plugin, a
script). Today `waz` is mostly a TUI binary; this is the first
step toward `waz` as a library that other tools embed.

## 6. The flow, end-to-end (v2)

```
user: "checkout the dev branch"
   │
   ▼
agent host (Path B)
   │
   │ 1. query: "checkout the dev branch"
   │ 2. detect tool = "git" (project file or keyword)
   │ 3. detect command = "git checkout" (most relevant)
   │ 4. for each token with data_source:
   │      a. call waz::list_candidates("git", "checkout", "branch", cwd)
   │      b. filter candidates by user query ("dev" matches)
   │      c. attach candidates to the form payload
   │ 5. open the form with pre-attached candidates
   │
   ▼
form renderer
   │
   │ - branch token: combobox with 7 branches, "dev" pre-highlighted
   │ - user types nothing, hits Enter on the highlighted row
   │ - value = "dev"
   │
   ▼
submit
   │
   │ - build_command() → "git checkout dev"
   │ - run via waz subprocess
   │
   ▼
done
```

For Path A (the user types a question into the AI prompt), the
flow is the same but the driver is `waz::resolve` and the LLM
suggests tokens. The form still renders, the user still picks.

## 7. Backwards compatibility

- v1 schemas continue to work (doc 02 §6).
- v1 callers (which pre-fill `target` with literal words) get a
  **deprecation warning** at first run. After one release cycle, the
  driver should refuse to pre-fill from query words for any token
  with a `data_source.resolver`.
- v1 `waz::resolve` consumers that read `tokens_filled[i].value` and
  treat it as the final value will get **stale suggestions**: the
  value is no longer committed at resolve time. Document the
  migration in the v2 changelog.

## 8. Tests

In `waz/src/resolve.rs` (Path A) and `waz/src/headless.rs` (Path B):

| Test | Asserts |
|---|---|
| `resolve::llm_does_not_pick_query_word` | Query "go and checkout" → no token value "go" in `tokens_filled` |
| `resolve::low_confidence_skips_prefill` | `confidence = "low"` → `tokens_filled` empty |
| `resolve::high_confidence_can_skip_form` | `confidence = "high"` and `risk = "low"` → no form shown |
| `resolve::high_risk_blocks_skip_form` | `confidence = "high"` and `risk = "high"` → form shown |
| `candidates::git_branches_returns_structured_rows` | Returns `Vec<{name, sha, is_current}>` |
| `candidates::legacy_string_resolver_returns_strings` | Returns `Vec<String>` for v1 schemas |
| `candidates::missing_resolver_returns_empty` | No data_source → empty list (not error) |
| `apply_suggestions::does_not_overwrite_picks` | If user already picked, suggestion is ignored |
| `apply_suggestions::marks_uncertain_as_suggested` | LLM's `low` confidence value is stored as `suggested` |

## 9. File-by-file change list

| File | Change |
|---|---|
| `waz/src/resolve.rs` | Tighter prompt rules. `Confidence` enum. `apply_suggestions` helper. |
| `waz/src/headless.rs` | New. `list_candidates`, `detect_command`, `resolve_query`. |
| `waz/src/main.rs` | Expose `headless` for the `waz` binary's `--candidates` flag. |
| `waz/src/tui/app.rs` | `token_states[i].suggested`, `token_states[i].suggested_source`. |
| `waz/src/tui/ui.rs` | Render the "Provided" line per doc 04 §4. |
| `waz/Cargo.toml` | No new deps (uses `serde_json` and existing async). |
| `waz/README.md` | Document the v2 flow, the `risk` meta field, the "Provided" UX. |

**Net LOC:** ~+300, ~-50. Most of the new code is in `headless.rs`
and the prompt-update tests.

## 10. Open items

None. This doc closes the design phase. The next step is
implementation. The reference TOML in `05-reference-git-toml.md` is
the source of truth for the new schema syntax.
