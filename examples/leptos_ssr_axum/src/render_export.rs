//! Client-side renderer for `Vec<MessageBlock>` (the Leptos chat history
//! format) into the same plain-text/markdown/JSON output that the agent
//! sidecar's `GET /export` endpoint produces.
//!
//! This is the fallback used by the Export button when the sidecar
//! returns `404` for the active session — typically because the
//! sidecar was restarted (in-memory `HashMap` cleared) and the
//! persistence file for the session doesn't exist on disk, or because
//! the session was created in a build that did not yet persist
//! `ConversationState` to `<base_sessions_dir>/<id>/session.json`.
//! In those cases the only source of truth is the UI's `blocks` signal
//! (populated by the `get_session_blocks` server function reading from
//! the Spin KV store).
//!
//! The output format intentionally mirrors the SDK's
//! [`antigravity_sdk::export::render_conversation`] so exports look the
//! same whether rendered client-side or server-side.

use crate::types::MessageBlock;
use serde_json::Value as JsonValue;
use std::fmt::Write as _;

/// Selects the output encoding for [`render_blocks`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    /// Simple labeled lines, one event per line where possible.
    /// Mirrors the SDK's `ExportFormat::PlainText`.
    PlainText,
    /// Markdown-flavored variant. Section headers, `inline code` for
    /// tool names, and **bold** labels. Mirrors the SDK's
    /// `ExportFormat::Markdown`.
    Markdown,
    /// Structured JSON dump of the source blocks. Best for
    /// programmatic consumption. Mirrors the SDK's `ExportFormat::Json`.
    Json,
}

/// Tunable knobs for [`render_blocks`]. Mirrors the SDK's
/// `ExportOptions` but elides token-usage / cumulative-metadata fields
/// (the UI's `MessageBlock` does not carry them on the client).
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone)]
pub struct ExportOptions {
    /// Output encoding. Defaults to [`ExportFormat::PlainText`].
    pub format: ExportFormat,
    /// Include `[Thinking]: ...` blocks from model reasoning deltas.
    /// Defaults to `true`.
    pub include_thinking: bool,
    /// Include the JSON `args` payload of every tool call.
    /// Defaults to `true`.
    pub include_tool_args: bool,
    /// Optional caller-supplied banner prepended to the document, e.g.
    /// the session title.
    pub header_text: Option<String>,
    /// When `true` (default), JSON values are pretty-printed with
    /// 2-space indentation. When `false`, the raw compact JSON is used.
    pub pretty_json: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::PlainText,
            include_thinking: true,
            include_tool_args: true,
            header_text: None,
            pretty_json: true,
        }
    }
}

/// One user-initiated turn in the chat history. A turn starts at a
/// `MessageBlock::UserMessage` and includes every subsequent block
/// until (but not including) the next `UserMessage`.
#[derive(Debug, Clone)]
struct TurnView<'a> {
    /// `UserMessage` content for this turn, or `None` if the turn has
    /// no user prompt (should not normally happen, but defended).
    user_prompt: Option<&'a str>,
    /// All blocks after the `UserMessage` (and before the next
    /// `UserMessage` or end-of-history), excluding the `UserMessage`
    /// itself.
    events: &'a [MessageBlock],
}

/// Group `blocks` into turns anchored by `MessageBlock::UserMessage`.
fn build_turns(blocks: &[MessageBlock]) -> Vec<TurnView<'_>> {
    let mut turns: Vec<TurnView<'_>> = Vec::new();
    let mut current_user: Option<&str> = None;
    let mut current_events_start: usize = 0;

    for (idx, block) in blocks.iter().enumerate() {
        if let MessageBlock::UserMessage { content, .. } = block {
            if current_user.is_some() {
                let events_slice = &blocks[current_events_start..idx];
                turns.push(TurnView {
                    user_prompt: current_user,
                    events: events_slice,
                });
            }
            current_user = Some(content.as_str());
            current_events_start = idx + 1;
        }
    }
    if current_user.is_some() {
        let events_slice = &blocks[current_events_start..];
        turns.push(TurnView {
            user_prompt: current_user,
            events: events_slice,
        });
    }
    turns
}

/// Render `blocks` in the format selected by `opts.format`.
#[must_use]
pub fn render_blocks(blocks: &[MessageBlock], opts: &ExportOptions) -> String {
    match opts.format {
        ExportFormat::PlainText => render_plain(blocks, opts),
        ExportFormat::Markdown => render_markdown(blocks, opts),
        ExportFormat::Json => render_json(blocks, opts),
    }
}

/// Render the optional `header_text` and a trailing blank line.
fn write_header(out: &mut String, opts: &ExportOptions) {
    if let Some(header) = &opts.header_text {
        let _ = writeln!(out, "{header}");
        let _ = writeln!(out);
    }
}

/// Pretty-print a `serde_json::Value` either compact or indented.
fn write_json_value(out: &mut String, value: &JsonValue, pretty: bool) {
    if pretty {
        let serialized = serde_json::to_string_pretty(value)
            .unwrap_or_else(|_| "<unserializable json>".to_string());
        out.push_str(&serialized);
    } else {
        let serialized = serde_json::to_string(value)
            .unwrap_or_else(|_| "\"<unserializable json>\"".to_string());
        out.push_str(&serialized);
    }
}

/// Render a single `MessageBlock` into plain-text form, writing the
/// result into `out`. Honors `include_thinking` and `include_tool_args`.
#[allow(clippy::too_many_lines)]
fn write_block_plain(out: &mut String, block: &MessageBlock, opts: &ExportOptions, indent: &str) {
    match block {
        MessageBlock::UserMessage { content, .. } => {
            let _ = writeln!(out, "[User]: {content}");
        }
        MessageBlock::Thinking {
            content,
            is_streaming,
            ..
        } => {
            if !opts.include_thinking {
                return;
            }
            let suffix = if *is_streaming { " (streaming)" } else { "" };
            let _ = writeln!(out, "[Thinking{suffix}]: {content}");
        }
        MessageBlock::ToolCall {
            name,
            args,
            label,
            status,
            subagent_blocks,
            ..
        } => {
            let display_name = label.as_deref().unwrap_or(name.as_str());
            let _ = writeln!(out, "{indent}[Tool Call: {display_name}]");
            if opts.include_tool_args {
                let _ = writeln!(out, "{indent}  Args:");
                let mut json_buf = String::new();
                write_json_value(&mut json_buf, args, opts.pretty_json);
                for line in json_buf.lines() {
                    let _ = writeln!(out, "{indent}    {line}");
                }
            }
            let status_str = match status {
                crate::types::ToolCallStatus::Running => "running",
                crate::types::ToolCallStatus::Done => "done",
                crate::types::ToolCallStatus::Error => "error",
            };
            let _ = writeln!(out, "{indent}  Status: {status_str}");
            if !subagent_blocks.is_empty() {
                let _ = writeln!(out, "{indent}  Subagent trajectory:");
                for child in subagent_blocks {
                    let child_indent = format!("{indent}    ");
                    write_block_plain(out, child, opts, &child_indent);
                }
            }
        }
        MessageBlock::ToolResult {
            name,
            result,
            error,
            ..
        } => {
            if let Some(err) = error {
                let _ = writeln!(out, "{indent}[Tool Result ({name}) ERROR]: {err}");
            } else if let Some(value) = result {
                let _ = writeln!(out, "{indent}[Tool Result ({name})]:");
                let mut json_buf = String::new();
                write_json_value(&mut json_buf, value, opts.pretty_json);
                for line in json_buf.lines() {
                    let _ = writeln!(out, "{indent}  {line}");
                }
            } else {
                let _ = writeln!(out, "{indent}[Tool Result ({name})]: (no result)");
            }
        }
        MessageBlock::AssistantMessage { content, .. } => {
            let _ = writeln!(out, "[Assistant]: {content}");
        }
        MessageBlock::Question { questions, .. } => {
            for (i, q) in questions.iter().enumerate() {
                let _ = writeln!(out, "[Question {i}]: {}", q.question);
                for opt in &q.options {
                    let _ = writeln!(out, "  - {}: {}", opt.id, opt.text);
                }
            }
        }
        MessageBlock::Confirmation {
            tool_call,
            decision,
            ..
        } => {
            let decision_str = match decision {
                Some(true) => "accepted",
                Some(false) => "rejected",
                None => "pending",
            };
            let _ = writeln!(out, "[Confirmation: {} ({decision_str})]", tool_call.name);
        }
        MessageBlock::Compaction { step_index, .. } => {
            let _ = writeln!(out, "[Compaction at step {step_index}]");
        }
        MessageBlock::UsageSummary {
            prompt_tokens,
            output_tokens,
            thinking_tokens,
            ..
        } => {
            let _ = writeln!(
                out,
                "[Usage: {prompt_tokens} prompt, {output_tokens} output, {thinking_tokens} thinking]"
            );
        }
        MessageBlock::Finish {
            structured_output, ..
        } => {
            if let Some(value) = structured_output {
                let _ = writeln!(out, "[Finish]:");
                let mut json_buf = String::new();
                write_json_value(&mut json_buf, value, opts.pretty_json);
                for line in json_buf.lines() {
                    let _ = writeln!(out, "  {line}");
                }
            } else {
                let _ = writeln!(out, "[Finish]");
            }
        }
        MessageBlock::Error {
            message, http_code, ..
        } => {
            let code = http_code.map_or_else(String::new, |c| format!(" (HTTP {c})"));
            let _ = writeln!(out, "[Error{code}]: {message}");
        }
    }
}

/// Render a single `MessageBlock` into markdown form, writing the
/// result into `out`. Honors `include_thinking` and `include_tool_args`.
#[allow(clippy::too_many_lines)]
fn write_block_markdown(
    out: &mut String,
    block: &MessageBlock,
    opts: &ExportOptions,
    indent: &str,
) {
    match block {
        MessageBlock::UserMessage { content, .. } => {
            let _ = writeln!(out, "**User**: {content}");
            let _ = writeln!(out);
        }
        MessageBlock::Thinking {
            content,
            is_streaming,
            ..
        } => {
            if !opts.include_thinking {
                return;
            }
            let suffix = if *is_streaming { " *(streaming)*" } else { "" };
            let _ = writeln!(out, "{indent}### Thinking{suffix}");
            let _ = writeln!(out, "{indent}{content}");
            let _ = writeln!(out);
        }
        MessageBlock::ToolCall {
            name,
            args,
            label,
            status,
            subagent_blocks,
            ..
        } => {
            let display_name = label.as_deref().unwrap_or(name.as_str());
            let status_str = match status {
                crate::types::ToolCallStatus::Running => "running",
                crate::types::ToolCallStatus::Done => "done",
                crate::types::ToolCallStatus::Error => "error",
            };
            let _ = writeln!(
                out,
                "{indent}- **Tool Call**: `{display_name}` *({status_str})*"
            );
            if opts.include_tool_args {
                let _ = writeln!(out, "{indent}  - Args:");
                let mut json_buf = String::new();
                write_json_value(&mut json_buf, args, opts.pretty_json);
                for line in json_buf.lines() {
                    let _ = writeln!(out, "{indent}    ```");
                    let _ = writeln!(out, "{indent}    {line}");
                }
                let _ = writeln!(out, "{indent}    ```");
            }
            if !subagent_blocks.is_empty() {
                let _ = writeln!(out, "{indent}  - **Subagent trajectory**:");
                let child_indent = format!("{indent}    ");
                for child in subagent_blocks {
                    write_block_markdown(out, child, opts, &child_indent);
                }
            }
        }
        MessageBlock::ToolResult {
            name,
            result,
            error,
            ..
        } => {
            if let Some(err) = error {
                let _ = writeln!(out, "{indent}- **Tool Result** (`{name}`) — error: {err}");
            } else if let Some(value) = result {
                let _ = writeln!(out, "{indent}- **Tool Result** (`{name}`):");
                let _ = writeln!(out, "{indent}  ```json");
                let mut json_buf = String::new();
                write_json_value(&mut json_buf, value, opts.pretty_json);
                for line in json_buf.lines() {
                    let _ = writeln!(out, "{indent}  {line}");
                }
                let _ = writeln!(out, "{indent}  ```");
            } else {
                let _ = writeln!(out, "{indent}- **Tool Result** (`{name}`): *(no result)*");
            }
        }
        MessageBlock::AssistantMessage { content, .. } => {
            let _ = writeln!(out, "**Assistant**: {content}");
            let _ = writeln!(out);
        }
        MessageBlock::Question { questions, .. } => {
            for (i, q) in questions.iter().enumerate() {
                let _ = writeln!(out, "**Question {i}**: {}", q.question);
                for opt in &q.options {
                    let _ = writeln!(out, "- `{}`: {}", opt.id, opt.text);
                }
            }
            let _ = writeln!(out);
        }
        MessageBlock::Confirmation {
            tool_call,
            decision,
            ..
        } => {
            let decision_str = match decision {
                Some(true) => "accepted",
                Some(false) => "rejected",
                None => "pending",
            };
            let _ = writeln!(
                out,
                "- **Confirmation**: `{}` *({decision_str})*",
                tool_call.name
            );
        }
        MessageBlock::Compaction { step_index, .. } => {
            let _ = writeln!(out, "*[Compaction at step {step_index}]*");
        }
        MessageBlock::UsageSummary {
            prompt_tokens,
            output_tokens,
            thinking_tokens,
            ..
        } => {
            let _ = writeln!(
                out,
                "*[Usage: {prompt_tokens} prompt / {output_tokens} output / {thinking_tokens} thinking tokens]*"
            );
        }
        MessageBlock::Finish {
            structured_output, ..
        } => {
            if let Some(value) = structured_output {
                let _ = writeln!(out, "**Finish** (structured output):");
                let _ = writeln!(out, "```json");
                let mut json_buf = String::new();
                write_json_value(&mut json_buf, value, opts.pretty_json);
                for line in json_buf.lines() {
                    let _ = writeln!(out, "{line}");
                }
                let _ = writeln!(out, "```");
            } else {
                let _ = writeln!(out, "**Finish**");
            }
        }
        MessageBlock::Error {
            message, http_code, ..
        } => {
            let code = http_code.map_or_else(String::new, |c| format!(" (HTTP {c})"));
            let _ = writeln!(out, "> **Error{code}**: {message}");
        }
    }
}

fn render_plain(blocks: &[MessageBlock], opts: &ExportOptions) -> String {
    let mut out = String::new();
    write_header(&mut out, opts);
    let turns = build_turns(blocks);
    if turns.is_empty() {
        out.push_str("(empty session)\n");
        return out;
    }
    for (i, turn) in turns.iter().enumerate() {
        let _ = writeln!(out, "=== Turn {} ===", i + 1);
        let _ = writeln!(out);
        if let Some(prompt) = turn.user_prompt {
            let _ = writeln!(out, "[User]: {prompt}");
            let _ = writeln!(out);
        }
        for block in turn.events {
            write_block_plain(&mut out, block, opts, "");
        }
        let _ = writeln!(out);
    }
    out
}

fn render_markdown(blocks: &[MessageBlock], opts: &ExportOptions) -> String {
    let mut out = String::new();
    write_header(&mut out, opts);
    let turns = build_turns(blocks);
    if turns.is_empty() {
        out.push_str("*(empty session)*\n");
        return out;
    }
    for (i, turn) in turns.iter().enumerate() {
        let _ = writeln!(out, "## Turn {}\n", i + 1);
        if let Some(prompt) = turn.user_prompt {
            let _ = writeln!(out, "**User**: {prompt}\n");
        }
        for block in turn.events {
            write_block_markdown(&mut out, block, opts, "");
        }
    }
    out
}

fn render_json(blocks: &[MessageBlock], opts: &ExportOptions) -> String {
    if opts.pretty_json {
        serde_json::to_string_pretty(blocks).unwrap_or_else(|_| "[]".to_string())
    } else {
        serde_json::to_string(blocks).unwrap_or_else(|_| "[]".to_string())
    }
}

/// Map the UI's export-format string ("txt"/"md"/"json") into a
/// strongly-typed [`ExportFormat`]. Unknown values fall back to
/// [`ExportFormat::PlainText`].
#[must_use]
pub fn parse_format(s: &str) -> ExportFormat {
    match s {
        "md" | "markdown" => ExportFormat::Markdown,
        "json" => ExportFormat::Json,
        _ => ExportFormat::PlainText,
    }
}

/// MIME type for the chosen format, used when constructing the
/// browser `Blob` for the download.
#[must_use]
pub fn mime_for(format: ExportFormat) -> &'static str {
    match format {
        ExportFormat::PlainText => "text/plain",
        ExportFormat::Markdown => "text/markdown",
        ExportFormat::Json => "application/json",
    }
}

/// Filename extension (without leading dot) for the chosen format.
#[must_use]
pub fn extension_for(format: ExportFormat) -> &'static str {
    match format {
        ExportFormat::PlainText => "txt",
        ExportFormat::Markdown => "md",
        ExportFormat::Json => "json",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AskQuestionEntry, QuestionOption, ToolCallStatus};

    fn user(id: u64, content: &str) -> MessageBlock {
        MessageBlock::UserMessage {
            id,
            content: content.to_string(),
            timestamp: 0,
        }
    }
    fn assistant(id: u64, content: &str) -> MessageBlock {
        MessageBlock::AssistantMessage {
            id,
            content: content.to_string(),
            timestamp: 0,
        }
    }
    fn thinking(id: u64, content: &str) -> MessageBlock {
        MessageBlock::Thinking {
            id,
            content: content.to_string(),
            is_streaming: false,
        }
    }

    #[test]
    fn empty_blocks_renders_empty_session_marker() {
        let opts = ExportOptions::default();
        let out = render_blocks(&[], &opts);
        assert!(out.contains("(empty session)"));
    }

    #[test]
    fn single_turn_plain_text_layout() {
        let blocks = vec![user(1, "Hello"), assistant(2, "Hi there")];
        let opts = ExportOptions::default();
        let out = render_blocks(&blocks, &opts);
        assert!(out.contains("=== Turn 1 ==="));
        assert!(out.contains("[User]: Hello"));
        assert!(out.contains("[Assistant]: Hi there"));
    }

    #[test]
    fn multi_turn_splitting() {
        let blocks = vec![
            user(1, "First"),
            assistant(2, "One"),
            user(3, "Second"),
            assistant(4, "Two"),
        ];
        let opts = ExportOptions::default();
        let out = render_blocks(&blocks, &opts);
        assert!(out.contains("=== Turn 1 ==="));
        assert!(out.contains("=== Turn 2 ==="));
        assert!(out.contains("[User]: First"));
        assert!(out.contains("[User]: Second"));
    }

    #[test]
    fn include_thinking_false_omits_thinking_block() {
        let blocks = vec![user(1, "x"), thinking(2, "reasoning"), assistant(3, "done")];
        let opts = ExportOptions {
            include_thinking: false,
            ..ExportOptions::default()
        };
        let out = render_blocks(&blocks, &opts);
        assert!(!out.contains("[Thinking]"));
        assert!(out.contains("[Assistant]: done"));
    }

    #[test]
    fn tool_call_with_args_and_status() {
        let blocks = vec![
            user(1, "list"),
            MessageBlock::ToolCall {
                id: 2,
                call_id: "c1".to_string(),
                name: "list_files".to_string(),
                args: serde_json::json!({"path": "."}),
                canonical_path: None,
                label: Some("List Directory".to_string()),
                status: ToolCallStatus::Done,
                subagent_trajectory_id: None,
                subagent_blocks: vec![],
            },
        ];
        let opts = ExportOptions::default();
        let out = render_blocks(&blocks, &opts);
        assert!(out.contains("[Tool Call: List Directory]"));
        assert!(out.contains("\"path\""));
        assert!(out.contains("Status: done"));
    }

    #[test]
    fn markdown_uses_section_headers() {
        let blocks = vec![user(1, "Hi"), assistant(2, "Hello")];
        let opts = ExportOptions {
            format: ExportFormat::Markdown,
            ..ExportOptions::default()
        };
        let out = render_blocks(&blocks, &opts);
        assert!(out.contains("## Turn 1"));
        assert!(out.contains("**User**: Hi"));
        assert!(out.contains("**Assistant**: Hello"));
    }

    #[test]
    fn json_format_serializes_block_array() {
        let blocks = vec![user(1, "x"), assistant(2, "y")];
        let opts = ExportOptions {
            format: ExportFormat::Json,
            ..ExportOptions::default()
        };
        let out = render_blocks(&blocks, &opts);
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        let arr = parsed.as_array().expect("json export must be an array");
        assert_eq!(arr.len(), 2);
    }

    #[test]
    fn question_block_renders_questions() {
        let blocks = vec![
            user(1, "go"),
            MessageBlock::Question {
                id: 2,
                trajectory_id: "t1".to_string(),
                step_index: 0,
                questions: vec![AskQuestionEntry {
                    question: "Pick?".to_string(),
                    options: vec![QuestionOption {
                        id: "a".to_string(),
                        text: "Apple".to_string(),
                        number: None,
                        score: None,
                        qualifiers: serde_json::Map::new(),
                        sources: vec![],
                    }],
                    is_multi_select: false,
                    parameter: None,
                    provided: None,
                    suggested: None,
                    required: false,
                    allow_freeform: true,
                }],
                answered: false,
            },
        ];
        let opts = ExportOptions::default();
        let out = render_blocks(&blocks, &opts);
        assert!(out.contains("[Question 0]: Pick?"));
        assert!(out.contains("a: Apple"));
    }

    #[test]
    fn confirmation_renders_decision() {
        let blocks = vec![
            user(1, "delete"),
            MessageBlock::Confirmation {
                id: 2,
                trajectory_id: "t1".to_string(),
                step_index: 0,
                tool_call: crate::types::ClientToolCall {
                    call_id: "c1".to_string(),
                    name: "delete_file".to_string(),
                    args: serde_json::json!({}),
                    canonical_path: None,
                },
                decision: Some(true),
            },
        ];
        let opts = ExportOptions::default();
        let out = render_blocks(&blocks, &opts);
        assert!(out.contains("[Confirmation: delete_file (accepted)]"));
    }

    #[test]
    fn usage_summary_renders_token_counts() {
        let blocks = vec![
            user(1, "x"),
            MessageBlock::UsageSummary {
                id: 2,
                prompt_tokens: 100,
                output_tokens: 50,
                thinking_tokens: 25,
            },
        ];
        let opts = ExportOptions::default();
        let out = render_blocks(&blocks, &opts);
        assert!(out.contains("100 prompt"));
        assert!(out.contains("50 output"));
        assert!(out.contains("25 thinking"));
    }

    #[test]
    fn header_text_is_prepended() {
        let blocks = vec![user(1, "x")];
        let opts = ExportOptions {
            header_text: Some("My Session".to_string()),
            ..ExportOptions::default()
        };
        let out = render_blocks(&blocks, &opts);
        assert!(out.starts_with("My Session\n"));
    }

    #[test]
    fn parse_format_maps_strings() {
        assert_eq!(parse_format("txt"), ExportFormat::PlainText);
        assert_eq!(parse_format("md"), ExportFormat::Markdown);
        assert_eq!(parse_format("markdown"), ExportFormat::Markdown);
        assert_eq!(parse_format("json"), ExportFormat::Json);
        assert_eq!(parse_format("unknown"), ExportFormat::PlainText);
    }

    #[test]
    fn mime_and_extension_match_format() {
        assert_eq!(mime_for(ExportFormat::PlainText), "text/plain");
        assert_eq!(mime_for(ExportFormat::Markdown), "text/markdown");
        assert_eq!(mime_for(ExportFormat::Json), "application/json");
        assert_eq!(extension_for(ExportFormat::PlainText), "txt");
        assert_eq!(extension_for(ExportFormat::Markdown), "md");
        assert_eq!(extension_for(ExportFormat::Json), "json");
    }
}
