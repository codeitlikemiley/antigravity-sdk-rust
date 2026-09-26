# Glossary

Terms used across the `tool-parameter-ui` research docs.

## Resolver
A built-in or external function that returns a list of candidate
values for a token. Identified by name (e.g. `git:branches`,
`cargo:packages`, `waz:models:gemini`). Currently returns
`Vec<String>` (one per line of CLI output, parsed per
`data_source.parse`).

## Data source
The `data_source` block on a `TokenDef`. Declares which resolver to
run for a given token. Today: `{ resolver, parse }`. Proposal:
extend with `returns: "list<string>" | "list<object>"` and a row
schema for the object variant.

## Token
A named parameter of a command (e.g. `branch` in `git checkout
<branch>`). The user must provide a value (or accept the default /
LLM-filled value) before the command can run.

## TokenDef
The schema-level definition of a token. Lives in the tool's JSON
file at `waz/schemas/curated/<tool>.json`. Today has 8 fields
(`name`, `description`, `required`, `token_type`, `default`,
`values`, `flag`, `data_source`).

## TokenType
The Rust enum that controls the renderer arm. Today:
`String | Boolean | Enum | File | Number`. Drives the `match` in
`ui.rs:273-291`. Independent of the new `ui.kind` (a `String`
token_type can have `ui.kind: "single_select"` if a resolver is
attached).

## Token value
The string (or `Vec<String>`) the user picked. Stored in
`App.token_values[i]`. This is what gets passed to the CLI.

## "Provided" value
A pre-filled value that came from somewhere other than the user
(e.g. LLM upstream, default, resolver). The UI shows
"Provided: <value>" as a hint. User can accept or override.

## ui.kind
A new schema field (proposed) that drives the *component* used to
edit the token value. Today the component is determined by
`token_type` alone. Proposal: `text | single_select | multi_select
| checkbox | path_picker`.

## Candidate
A single option in a resolver's output. For `git:branches` today, a
candidate is just the branch name (e.g. `"main"`). With structured
resolvers, a candidate is a row with multiple fields
(`{name, sha, last_commit, is_current, ...}`).

## Trace
A debug/log record of a resolver call. The user shared a trace like:

```json
{
  "parameter": "target",
  "source": "git:branches",
  "candidate_count": 7,
  "status": "success"
}
```

Currently displayed in the UI as a debug line — *not* as a list of
selectable options.

## Path A vs Path B
The two flows that lead to the user being asked for a `target` value:
- **Path A**: AI auto-fill. `waz::resolve` runs, calls the LLM with
  the resolver output embedded in the prompt, parses the LLM's JSON
  back, and shows a form pre-filled with the LLM's choice. The LLM
  may pick a wrong value.
- **Path B**: Direct UI form. The user is shown a `target` field
  with no LLM involvement. The driver (or pre-form script) puts
  literal query words into the field.

Both paths share the same rendering bug.

## Combobox
A UI affordance that combines a text input with a dropdown list.
User can type to filter, or use arrow keys to navigate the list.
Goal: a single component that handles both "free text" and
"constrained choice" gracefully.

## Multi-select
A UI affordance for picking 0..N values from a list. In TUI terms:
a list of `[x]` / `[ ]` checkboxes, with Space to toggle and Enter
to confirm. Useful for `git add <paths...>` and similar tokens.

## Cascade
A relation between two tokens where changing one re-resolves the
other. Today: `provider → model` (changing the LLM provider re-
fetches the list of available models). Hand-wired in
`mod.rs:611-641`. Proposal: generalize via a `depends_on` field on
`TokenDef`.
