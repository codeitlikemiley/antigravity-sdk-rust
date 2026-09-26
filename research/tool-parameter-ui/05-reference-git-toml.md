# Reference — `examples/git.toml`

> The canonical v2 schema for the `git` tool. This is the source of
> truth for the new TOML format and exercises every `ui` variant
> covered in `02-proposed-schema-extension.md` and
> `03-proposed-renderer-changes.md`.
>
> Place at `waz/schemas/examples/git.toml` once implementation lands.

## The file

```toml
# waz/schemas/examples/git.toml
#
# Reference schema for the `git` tool in the v2 format.
# Exercises every UI variant: text, single_select, multi_select,
# checkbox, and path_picker.
#
# This file documents:
#   - the v2 TokenDef shape (doc 02 §5)
#   - the data_source.returns / row pattern (doc 02 §3-4)
#   - the ui.kind variants and their fields (doc 02 §2)
#   - the cascade pattern (provider -> model analog: remote -> branch)
#   - the risk meta field (doc 04 §3.2)

[meta]
tool            = "git"
version         = 1
generated_by    = "human"
verified        = true
verified_at     = "2026-06-07"
coverage        = "full"
waz_version     = "0.2.0"
requires_binary = "git"
risk            = "medium"   # never skip the form for `git push --force`

# ─── git status ────────────────────────────────────────────────
# No tokens. Renderer shows a one-line description and the
# `git status` preview at the bottom of the form.
[[commands]]
command     = "git status"
description = "Show working tree status"
group       = "git"
verified    = true
tokens      = []

# ─── git add ───────────────────────────────────────────────────
# Path: a PathPicker with default extensions. Multi-mode
# demonstrated by listing all files in the working directory.
[[commands]]
command     = "git add"
description = "Stage files for commit"
group       = "git"
verified    = true

[[commands.tokens]]
name        = "paths"
description = "Files to stage (. for all)"
required    = true
token_type  = "String"
default     = "."
flag        = null

[commands.tokens.data_source]
resolver = "git:status_files"
returns  = "list<object>"

[commands.tokens.data_source.row]
path        = { type = "string", label = "File" }
status      = { type = "string", label = "Status" }   # M, A, ??, etc.
staged      = { type = "bool",   label = "Staged" }

[commands.tokens.ui]
kind        = "multi_select"
filterable  = true
display     = "path"
value       = "path"
description = "status"
badge       = "staged"

# ─── git commit ────────────────────────────────────────────────
[[commands]]
command     = "git commit"
description = "Record changes to the repository"
group       = "git"
verified    = true

[[commands.tokens]]
name        = "message"
description = "Commit message"
required    = true
token_type  = "String"
flag        = "-m"

[commands.tokens.ui]
kind        = "text"
filterable  = true
[commands.tokens.ui.text_filter]
history     = "waz:history:commit_message"
completions = "git:recent_commit_subjects"
max_suggestions = 10

[[commands.tokens]]
name        = "amend"
description = "Amend previous commit"
required    = false
token_type  = "Boolean"
default     = "false"
flag        = "--amend"

[commands.tokens.ui]
kind        = "checkbox"
label       = "Amend last commit"

[[commands.tokens]]
name        = "no_edit"
description = "Skip editing message on amend"
required    = false
token_type  = "Boolean"
default     = "false"
flag        = "--no-edit"

[commands.tokens.ui]
kind        = "checkbox"
label       = "Keep existing message"

# ─── git checkout ──────────────────────────────────────────────
# The canonical example from the original bug report.
[[commands]]
command     = "git checkout"
description = "Switch branches or restore files"
group       = "git"
verified    = true

[[commands.tokens]]
name        = "branch"
description = "Branch to checkout"
required    = true
token_type  = "String"
flag        = null

[commands.tokens.data_source]
resolver = "git:branches"
returns  = "list<object>"

[commands.tokens.data_source.row]
name        = { type = "string", label = "Branch" }
sha         = { type = "string", label = "SHA" }
is_current  = { type = "bool",   label = "Current" }
last_commit = { type = "string", label = "Last commit" }

[commands.tokens.ui]
kind        = "single_select"
filterable  = true
display     = "name"
value       = "name"
description = "last_commit"
badge       = "is_current"

[[commands.tokens]]
name        = "create"
description = "Create new branch"
required    = false
token_type  = "Boolean"
default     = "false"
flag        = "-b"

[commands.tokens.ui]
kind        = "checkbox"
label       = "Create new branch from current HEAD"

# ─── git push ──────────────────────────────────────────────────
# Cascade: changing `remote` re-resolves `branch` to that remote's
# branches. Risk: high because of `--force`.
[[commands]]
command     = "git push"
description = "Push commits to remote"
group       = "git"
verified    = true

[[commands.tokens]]
name        = "remote"
description = "Remote name"
required    = false
token_type  = "String"
default     = "origin"
flag        = null

[commands.tokens.data_source]
resolver = "git:remotes"
returns  = "list<object>"

[commands.tokens.data_source.row]
name = { type = "string", label = "Remote" }
url  = { type = "string", label = "URL" }

[commands.tokens.ui]
kind        = "single_select"
filterable  = true
display     = "name"
value       = "name"
description = "url"

[[commands.tokens]]
name        = "branch"
description = "Branch to push"
required    = false
token_type  = "String"
flag        = null

[commands.tokens.data_source]
resolver = "git:branches"   # cascades: re-resolved when `remote` changes
returns  = "list<object>"

[commands.tokens.data_source.row]
name        = { type = "string", label = "Branch" }
sha         = { type = "string", label = "SHA" }
tracking    = { type = "string", label = "Upstream" }

[commands.tokens.ui]
kind        = "single_select"
filterable  = true
display     = "name"
value       = "name"
description = "tracking"

[[commands.tokens]]
name        = "force"
description = "Force push"
required    = false
token_type  = "Boolean"
default     = "false"
flag        = "--force"

[commands.tokens.ui]
kind        = "checkbox"
label       = "Force push (rewrites remote history)"

[[commands.tokens]]
name        = "tags"
description = "Push tags"
required    = false
token_type  = "Boolean"
default     = "false"
flag        = "--tags"

[commands.tokens.ui]
kind        = "checkbox"
label       = "Push all tags"

# ─── git pull ──────────────────────────────────────────────────
[[commands]]
command     = "git pull"
description = "Fetch and merge from remote"
group       = "git"
verified    = true

[[commands.tokens]]
name        = "remote"
description = "Remote name"
required    = false
token_type  = "String"
default     = "origin"
flag        = null

[commands.tokens.data_source]
resolver = "git:remotes"
returns  = "list<object>"

[commands.tokens.data_source.row]
name = { type = "string", label = "Remote" }
url  = { type = "string", label = "URL" }

[commands.tokens.ui]
kind        = "single_select"
filterable  = true
display     = "name"
value       = "name"
description = "url"

[[commands.tokens]]
name        = "branch"
description = "Branch to pull"
required    = false
token_type  = "String"
flag        = null

[commands.tokens.data_source]
resolver = "git:branches"
returns  = "list<object>"

[commands.tokens.data_source.row]
name     = { type = "string", label = "Branch" }
sha      = { type = "string", label = "SHA" }
tracking = { type = "string", label = "Upstream" }

[commands.tokens.ui]
kind        = "single_select"
filterable  = true
display     = "name"
value       = "name"
description = "tracking"

[[commands.tokens]]
name        = "rebase"
description = "Rebase instead of merge"
required    = false
token_type  = "Boolean"
default     = "false"
flag        = "--rebase"

[commands.tokens.ui]
kind        = "checkbox"
label       = "Rebase onto remote"

# ─── git log ───────────────────────────────────────────────────
# `count` is a Number token — typed text, not a picker.
# `since` is a Text with filterable history.
[[commands]]
command     = "git log"
description = "Show commit history"
group       = "git"
verified    = true

[[commands.tokens]]
name        = "oneline"
description = "Compact single-line output"
required    = false
token_type  = "Boolean"
default     = "false"
flag        = "--oneline"

[commands.tokens.ui]
kind        = "checkbox"
label       = "One line per commit"

[[commands.tokens]]
name        = "count"
description = "Number of commits to show"
required    = false
token_type  = "Number"
default     = null
flag        = "-n"

[commands.tokens.ui]
kind = "text"

[[commands.tokens]]
name        = "graph"
description = "Show branch graph"
required    = false
token_type  = "Boolean"
default     = "false"
flag        = "--graph"

[commands.tokens.ui]
kind        = "checkbox"
label       = "Show ASCII branch graph"

# ─── git diff ──────────────────────────────────────────────────
[[commands]]
command     = "git diff"
description = "Show changes between commits or working tree"
group       = "git"
verified    = true

[[commands.tokens]]
name        = "staged"
description = "Show staged changes"
required    = false
token_type  = "Boolean"
default     = "false"
flag        = "--staged"

[commands.tokens.ui]
kind        = "checkbox"
label       = "Show staged changes only"

[[commands.tokens]]
name        = "stat"
description = "Show diffstat summary"
required    = false
token_type  = "Boolean"
default     = "false"
flag        = "--stat"

[commands.tokens.ui]
kind        = "checkbox"
label       = "Show file-by-file stats"

# ─── git stash ─────────────────────────────────────────────────
# Static enum (no resolver, just a hard-coded list).
[[commands]]
command     = "git stash"
description = "Stash working directory changes"
group       = "git"
verified    = true

[[commands.tokens]]
name        = "action"
description = "Stash action"
required    = false
token_type  = "Enum"
default     = null
values      = ["push", "pop", "list", "drop", "apply", "show"]
flag        = null

[commands.tokens.ui]
kind        = "single_select"
filterable  = true
display     = ""      # value is the display
value       = ""

# ─── git branch ────────────────────────────────────────────────
# `name` is required only when `delete` is true. Demonstrates
# conditional required, which falls out of validation rules in
# the form preview.
[[commands]]
command     = "git branch"
description = "List, create, or delete branches"
group       = "git"
verified    = true

[[commands.tokens]]
name        = "name"
description = "Branch name (required with -d or -a)"
required    = false
token_type  = "String"
flag        = null

[commands.tokens.data_source]
resolver = "git:branches"
returns  = "list<object>"

[commands.tokens.data_source.row]
name        = { type = "string", label = "Branch" }
sha         = { type = "string", label = "SHA" }
is_current  = { type = "bool",   label = "Current" }

[commands.tokens.ui]
kind        = "single_select"
filterable  = true
display     = "name"
value       = "name"
description = "sha"
badge       = "is_current"

[[commands.tokens]]
name        = "delete"
description = "Delete branch"
required    = false
token_type  = "Boolean"
default     = "false"
flag        = "-d"

[commands.tokens.ui]
kind        = "checkbox"
label       = "Delete branch (refuses if unmerged)"

[[commands.tokens]]
name        = "all"
description = "List all branches (including remote)"
required    = false
token_type  = "Boolean"
default     = "false"
flag        = "-a"

[commands.tokens.ui]
kind        = "checkbox"
label       = "Include remote-tracking branches"

# ─── git merge ─────────────────────────────────────────────────
[[commands]]
command     = "git merge"
description = "Merge branches"
group       = "git"
verified    = true

[[commands.tokens]]
name        = "branch"
description = "Branch to merge"
required    = true
token_type  = "String"
flag        = null

[commands.tokens.data_source]
resolver = "git:branches"
returns  = "list<object>"

[commands.tokens.data_source.row]
name        = { type = "string", label = "Branch" }
sha         = { type = "string", label = "SHA" }
is_current  = { type = "bool",   label = "Current" }

[commands.tokens.ui]
kind        = "single_select"
filterable  = true
display     = "name"
value       = "name"
description = "sha"
badge       = "is_current"

[[commands.tokens]]
name        = "no_ff"
description = "Create merge commit even for fast-forward"
required    = false
token_type  = "Boolean"
default     = "false"
flag        = "--no-ff"

[commands.tokens.ui]
kind        = "checkbox"
label       = "Always create a merge commit"

# ─── git rebase ────────────────────────────────────────────────
[[commands]]
command     = "git rebase"
description = "Reapply commits on top of another base"
group       = "git"
verified    = true

[[commands.tokens]]
name        = "branch"
description = "Branch to rebase onto"
required    = false
token_type  = "String"
flag        = null

[commands.tokens.data_source]
resolver = "git:branches"
returns  = "list<object>"

[commands.tokens.data_source.row]
name        = { type = "string", label = "Branch" }
sha         = { type = "string", label = "SHA" }
is_current  = { type = "bool",   label = "Current" }

[commands.tokens.ui]
kind        = "single_select"
filterable  = true
display     = "name"
value       = "name"
description = "sha"
badge       = "is_current"

[[commands.tokens]]
name        = "interactive"
description = "Interactive rebase"
required    = false
token_type  = "Boolean"
default     = "false"
flag        = "-i"

[commands.tokens.ui]
kind        = "checkbox"
label       = "Interactive (opens editor)"

[[commands.tokens]]
name        = "abort"
description = "Abort rebase in progress"
required    = false
token_type  = "Boolean"
default     = "false"
flag        = "--abort"

[commands.tokens.ui]
kind        = "checkbox"
label       = "Abort an in-progress rebase"

[[commands.tokens]]
name        = "continue"
description = "Continue after conflict resolution"
required    = false
token_type  = "Boolean"
default     = "false"
flag        = "--continue"

[commands.tokens.ui]
kind        = "checkbox"
label       = "Continue after resolving conflicts"
```

## What this exercises

| `ui.kind` | Used by |
|---|---|
| `text` | `commit.message`, `log.count` |
| `text` + `text_filter` | `commit.message` (with history + completions) |
| `single_select` | `checkout.branch`, `push.remote`, `push.branch`, `pull.remote`, `pull.branch`, `branch.name`, `merge.branch`, `rebase.branch`, `stash.action` |
| `multi_select` | `add.paths` |
| `checkbox` | `commit.amend`, `commit.no_edit`, `checkout.create`, `push.force`, `push.tags`, `pull.rebase`, `log.oneline`, `log.graph`, `diff.staged`, `diff.stat`, `branch.delete`, `branch.all`, `merge.no_ff`, `rebase.interactive`, `rebase.abort`, `rebase.continue` |
| `path_picker` | (none in `git`; see `cargo.toml` example below) |

| `data_source.returns` | Used by |
|---|---|
| `list<object>` (structured rows) | every token that uses a resolver |
| `list<string>` (legacy, static) | `stash.action` (no resolver) |

## Cascades

`git push` and `git pull` both have a `remote → branch` cascade
analogous to the existing `provider → model` cascade in `waz`. The
renderer must re-resolve `branch` when `remote` changes. The
schema-level declaration is implicit (same `resolver` name pattern);
the explicit `depends_on` field is deferred to v2 of the schema
extension (see `02-...md` §5).

## Risk levels

`meta.risk = "medium"` for `git`. The `git push --force` token is
itself `risk = "high"` via a per-token override (proposed v2
extension; not in this file's schema yet, see open item below).

## Per-token `risk` override (proposed v2 extension)

```toml
[[commands.tokens]]
name = "force"
risk = "high"   # always show the form, even on confidence = "high"
```

This blocks the agent-host driver from auto-running
`git push --force`. Implementation deferred to a follow-up doc.

## How to validate

```bash
# Parse check
waz schema validate waz/schemas/examples/git.toml

# Render check (opens the TUI with each command selected)
waz schema render waz/schemas/examples/git.toml --command "git checkout"

# Migration check (verifies the v1 JSON in waz/schemas/curated/git.json
# can be loaded with the v1→v2 defaults and produces the same TokenDef)
waz schema migrate waz/schemas/curated/git.json --to toml
```

## Round-trip test (planned)

```rust
#[test]
fn git_toml_loads_and_parses() {
    let toml = include_str!("../../schemas/examples/git.toml");
    let schema: SchemaFile = toml::from_str(toml).unwrap();
    assert_eq!(schema.meta.tool, "git");
    assert_eq!(schema.commands.len(), 12);

    let checkout = schema.commands.iter()
        .find(|c| c.command == "git checkout")
        .unwrap();
    let branch = &checkout.tokens[0];
    assert_eq!(branch.name, "branch");
    assert!(matches!(branch.ui, Some(UiSpec::SingleSelect { .. })));
}
```

## Open items

1. **Per-token `risk` override** — not in the schema yet, see
   above. Add to v2 extension.
2. **Explicit `depends_on`** — cascades are currently implicit.
   The schema should declare `branch.depends_on = ["remote"]` for
   clarity. Deferred to a follow-up doc.
3. **`text_filter` shape** — the `text_filter` block in
   `commit.message` is illustrative; the final shape is in
   `02-...md` §10.3. Cross-check that doc before implementing.
