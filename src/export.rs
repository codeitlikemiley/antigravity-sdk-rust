//! Plain-text, Markdown, and JSON export of an entire chat session.
//!
//! [`render_conversation`] takes a borrowed [`ConversationView`] of an
//! [`crate::conversation::Conversation`] and produces a `String` that captures
//! every user prompt, assistant text, reasoning/thinking block, tool call,
//! tool result, and error in the order they were observed.
//!
//! Output is intended to be useful for two audiences:
//! 1. **Humans** who want a quick, skimmable summary of a session.
//! 2. **AI agents** that need the full session as a single document to debug
//!    or continue a conversation.

use crate::types::{Step, StepStatus, StepType, UsageMetadata};
use serde::Serialize;
use serde_json::Value as JsonValue;
use std::collections::HashMap;
use std::fmt::Write as _;

/// Selects the output encoding for [`render_conversation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    /// Default. Simple labeled lines, one event per line where possible.
    /// Example:
    /// ```text
    /// === Turn 1 ===
    ///
    /// [User]: What files are here?
    /// [Thinking]: The user wants a directory listing.
    /// [Tool Call: LIST_DIR]
    ///   Args: {"path":"."}
    /// [Tool Result]: file1.txt
    /// file2.txt
    /// [Assistant]: I found 2 files.
    /// ```
    PlainText,
    /// Markdown-flavored variant. Section headers, `inline code` for tool
    /// names, and **bold** labels. Renders well in any markdown viewer.
    Markdown,
    /// Structured JSON dump. Best for programmatic consumption.
    Json,
}

/// Tunable knobs for [`render_conversation`]. All flags default to the
/// human-friendly, debugging-friendly behavior.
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
    /// Append a session-metadata footer (conversation id, turn count,
    /// cumulative token usage). Defaults to `true`.
    pub include_token_usage: bool,
    /// Optional caller-supplied banner prepended to the document, e.g. a
    /// short description of the run.
    pub header_text: Option<String>,
    /// When `true` (default), JSON values are pretty-printed with 2-space
    /// indentation. When `false`, the raw compact JSON is used.
    pub pretty_json: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::PlainText,
            include_thinking: true,
            include_tool_args: true,
            include_token_usage: true,
            header_text: None,
            pretty_json: true,
        }
    }
}

/// Borrowed snapshot of the conversation data needed to render an export.
///
/// All fields are read-only references; cloning is the caller's choice.
#[derive(Debug, Clone, Copy)]
pub struct ConversationView<'a> {
    /// Conversation identifier (e.g. as returned by
    /// [`crate::conversation::Conversation::conversation_id`]).
    pub conversation_id: &'a str,
    /// Full step history in chronological order.
    pub steps: &'a [Step],
    /// Step indices in `steps` where each user turn began. One per turn.
    pub turn_start_indices: &'a [usize],
    /// User prompt text in turn order, parallel to `turn_start_indices`.
    pub user_prompts: &'a [String],
    /// Cumulative token usage across the entire session.
    pub cumulative_usage: &'a UsageMetadata,
}

/// Intermediate, format-agnostic representation of a single turn.
///
/// Each turn holds the user's prompt (if any) plus the sequence of
/// "events" produced by the model or the harness. This is the shape that
/// gets serialized for [`ExportFormat::Json`] and walked for the
/// plain-text / markdown renderers.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct TurnExport {
    /// 1-based turn number.
    pub turn: usize,
    /// Original user prompt text. `None` if this turn was reconstructed
    /// from steps alone (e.g. a synthetic continuation after history trim).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Ordered sequence of model/harness events for this turn.
    pub events: Vec<TurnEvent>,
    /// Whether the harness performed a history-compaction step during this
    /// turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compaction: bool,
}

/// One event inside a turn: a thinking block, an assistant text block, a
/// tool call + result, an error, or a system/compaction marker.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnEvent {
    /// Model reasoning / thinking text.
    Thinking {
        /// Concatenated thinking text.
        text: String,
    },
    /// Model final response text addressed to the user.
    Assistant {
        /// Concatenated assistant text.
        text: String,
    },
    /// A tool call request emitted by the model.
    ToolCall {
        /// Tool name.
        name: String,
        /// Optional unique call id.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// Arguments payload as JSON. Rendered as the JSON value, not a
        /// string, so downstream tooling can introspect.
        #[serde(skip_serializing_if = "Option::is_none")]
        args: Option<JsonValue>,
    },
    /// The result of a tool call.
    ToolResult {
        /// Tool name.
        name: String,
        /// Optional unique call id.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// Successful result payload, if any.
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<JsonValue>,
    },
    /// A tool call that failed.
    ToolError {
        /// Tool name.
        name: String,
        /// Optional unique call id.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// Human-readable error message.
        message: String,
    },
    /// A raw `Step` that did not fit the other categories (e.g. a
    /// `SystemMessage` or an `Unknown` step). Carried through verbatim.
    System {
        /// Step type as a string label (e.g. `"system_message"`).
        step_type: String,
        /// Optional content.
        #[serde(skip_serializing_if = "Option::is_none")]
        content: Option<String>,
    },
}

/// Top-level JSON export shape.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct ConversationExport {
    /// Conversation identifier.
    pub conversation_id: String,
    /// Ordered list of turns.
    pub turns: Vec<TurnExport>,
    /// Total number of turns.
    pub turn_count: usize,
    /// Cumulative token usage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<UsageMetadata>,
}

/// Walks the borrowed view and produces a fully-rendered string in the
/// format selected by `opts.format`.
pub fn render_conversation(view: ConversationView<'_>, opts: &ExportOptions) -> String {
    let turns = build_turns(view);

    match opts.format {
        ExportFormat::Json => render_json(view, &turns, opts),
        ExportFormat::Markdown => render_markdown(view, &turns, opts),
        ExportFormat::PlainText => render_plain(view, &turns, opts),
    }
}

/// Reconstructs the turn-by-turn event list from raw steps.
///
/// This is the canonical transformation: every other renderer consumes the
/// output of this function.
pub fn build_turns(view: ConversationView<'_>) -> Vec<TurnExport> {
    let mut turns: Vec<TurnExport> = Vec::new();

    // Build (start, end) step-index ranges for each turn. The end is
    // exclusive — it points one past the last step in the turn.
    let ranges: Vec<(usize, usize)> = if view.turn_start_indices.is_empty() {
        if view.steps.is_empty() {
            Vec::new()
        } else {
            // No recorded turns (e.g. nothing was sent) but there are steps
            // (e.g. a synthetic tool call from the harness). Lump them into
            // a single "turn 0" with no user prompt.
            vec![(0, view.steps.len())]
        }
    } else {
        view.turn_start_indices
            .iter()
            .enumerate()
            .map(|(i, &start)| {
                let end = view
                    .turn_start_indices
                    .get(i + 1)
                    .copied()
                    .unwrap_or(view.steps.len());
                (start, end)
            })
            .collect()
    };

    for (turn_idx, (start, end)) in ranges.iter().enumerate() {
        let prompt = view.user_prompts.get(turn_idx).cloned();
        let turn_steps = &view.steps[*start..*end];
        let (events, compaction) = steps_to_events(turn_steps);
        turns.push(TurnExport {
            turn: turn_idx + 1,
            user: prompt,
            events,
            compaction,
        });
    }

    turns
}

#[allow(clippy::too_many_lines)]
fn steps_to_events(steps: &[Step]) -> (Vec<TurnEvent>, bool) {
    let mut events: Vec<TurnEvent> = Vec::new();
    let mut compaction = false;

    // Coalesce adjacent deltas into a single block per (kind, step_index).
    let mut pending_thinking: Option<String> = None;
    let mut pending_assistant: Option<String> = None;
    let mut pending_thinking_step: Option<u32> = None;
    let mut pending_assistant_step: Option<u32> = None;
    let mut tool_calls = HashMap::<String, usize>::new();
    let mut tool_terminals = HashMap::<String, usize>::new();

    let flush_thinking = |buf: &mut Option<String>, events: &mut Vec<TurnEvent>| {
        if let Some(text) = buf.take()
            && !text.is_empty()
        {
            events.push(TurnEvent::Thinking { text });
        }
    };
    let flush_assistant = |buf: &mut Option<String>, events: &mut Vec<TurnEvent>| {
        if let Some(text) = buf.take()
            && !text.is_empty()
        {
            events.push(TurnEvent::Assistant { text });
        }
    };

    for step in steps {
        // Skip the IDLE sentinel that the connection uses to signal end-of-stream.
        if step.id == "IDLE_SENTINEL" {
            continue;
        }

        // Track compaction markers at the turn level.
        if step.r#type == StepType::Compaction {
            compaction = true;
            continue;
        }

        // SystemMessage / Unknown / Finish: flush any open delta buffers
        // first, then append a `System` event.
        if matches!(
            step.r#type,
            StepType::SystemMessage | StepType::Unknown | StepType::Finish
        ) {
            if !step.content.is_empty() || !step.error.is_empty() {
                flush_thinking(&mut pending_thinking, &mut events);
                flush_assistant(&mut pending_assistant, &mut events);
                let combined = match (step.content.is_empty(), step.error.is_empty()) {
                    (true, false) => step.error.clone(),
                    (false, true) => step.content.clone(),
                    (false, false) => format!("{}\n{}", step.content, step.error),
                    (true, true) => String::new(),
                };
                events.push(TurnEvent::System {
                    step_type: step_type_label(step.r#type).to_string(),
                    content: if combined.is_empty() {
                        None
                    } else {
                        Some(combined)
                    },
                });
            }
            continue;
        }

        // Tool-call steps: handled separately to coalesce the active/done
        // pair into a single logical event with a result attached.
        if step.r#type == StepType::ToolCall {
            // Flush any open model-delta buffers so tool events interleave
            // chronologically with text/thinking.
            flush_thinking(&mut pending_thinking, &mut events);
            flush_assistant(&mut pending_assistant, &mut events);

            // Each step may carry one or more tool calls. For export we
            // emit one event per call.
            for call in &step.tool_calls {
                let call_id = (!call.id.is_empty()).then(|| call.id.clone());
                let name = call.name.clone();
                let args = (!call.args.is_null()).then(|| call.args.clone());
                let identity = call_id
                    .clone()
                    .unwrap_or_else(|| format!("step:{}:{name}", step.step_index));

                // Discriminator between built-in (harness-driven) tool
                // results and client-side (synthetic) tool results:
                //   * Built-in Done steps place the result text in
                //     `step.content` and the *call* args in
                //     `tool_calls[0].args`.
                //   * Client-side Done steps (synthesized in
                //     `local.rs:1177-1194` and `wasm.rs`) place the
                //     *result* in `tool_calls[0].args` and a placeholder
                //     `tc.name` string in `step.content`.
                // A reliable signal for the client-side shape is therefore
                // `step.content == tool_calls[0].name`.
                let is_client_side_result = step.status == StepStatus::Done
                    && !step.content.is_empty()
                    && step.content == name;

                match step.status {
                    StepStatus::Active => {
                        if let Some(index) = tool_calls.get(&identity).copied() {
                            if let TurnEvent::ToolCall {
                                args: existing_args,
                                ..
                            } = &mut events[index]
                            {
                                *existing_args = args;
                            }
                        } else {
                            tool_calls.insert(identity, events.len());
                            events.push(TurnEvent::ToolCall {
                                name,
                                id: call_id,
                                args,
                            });
                        }
                    }
                    StepStatus::Done if is_client_side_result => {
                        if !tool_calls.contains_key(&identity) {
                            tool_calls.insert(identity.clone(), events.len());
                            events.push(TurnEvent::ToolCall {
                                name: name.clone(),
                                id: call_id.clone(),
                                args: None,
                            });
                        }
                        upsert_tool_terminal(
                            &mut events,
                            &mut tool_terminals,
                            identity,
                            TurnEvent::ToolResult {
                                name,
                                id: call_id,
                                result: args,
                            },
                        );
                    }
                    StepStatus::Done => {
                        if !tool_calls.contains_key(&identity) {
                            tool_calls.insert(identity.clone(), events.len());
                            events.push(TurnEvent::ToolCall {
                                name: name.clone(),
                                id: call_id.clone(),
                                args: args.clone(),
                            });
                        }
                        if !step.content.is_empty() {
                            upsert_tool_terminal(
                                &mut events,
                                &mut tool_terminals,
                                identity,
                                TurnEvent::ToolResult {
                                    name,
                                    id: call_id,
                                    result: Some(JsonValue::String(step.content.clone())),
                                },
                            );
                        }
                    }
                    StepStatus::Error => {
                        if !tool_calls.contains_key(&identity) {
                            tool_calls.insert(identity.clone(), events.len());
                            events.push(TurnEvent::ToolCall {
                                name: name.clone(),
                                id: call_id.clone(),
                                args,
                            });
                        }
                        upsert_tool_terminal(
                            &mut events,
                            &mut tool_terminals,
                            identity,
                            TurnEvent::ToolError {
                                name,
                                id: call_id,
                                message: if step.error.is_empty() {
                                    "Tool execution failed".to_string()
                                } else {
                                    step.error.clone()
                                },
                            },
                        );
                    }
                    _ => {
                        if let std::collections::hash_map::Entry::Vacant(entry) =
                            tool_calls.entry(identity)
                        {
                            entry.insert(events.len());
                            events.push(TurnEvent::ToolCall {
                                name,
                                id: call_id,
                                args,
                            });
                        }
                    }
                }
            }
            continue;
        }

        // Model step: extract thinking and text deltas, coalescing
        // adjacent deltas of the same kind.
        if pending_thinking_step.is_some_and(|index| index != step.step_index) {
            flush_thinking(&mut pending_thinking, &mut events);
        }
        pending_thinking_step = Some(step.step_index);
        if !step.thinking_delta.is_empty() {
            merge_stream_snapshot(
                pending_thinking.get_or_insert_with(String::new),
                &step.thinking_delta,
            );
        }
        if !step.thinking.is_empty() && step.thinking_delta.is_empty() {
            pending_thinking
                .get_or_insert_with(String::new)
                .clone_from(&step.thinking);
        }
        if pending_assistant_step.is_some_and(|index| index != step.step_index) {
            flush_assistant(&mut pending_assistant, &mut events);
        }
        pending_assistant_step = Some(step.step_index);
        if !step.content_delta.is_empty() {
            merge_stream_snapshot(
                pending_assistant.get_or_insert_with(String::new),
                &step.content_delta,
            );
        }
        if !step.content.is_empty() && step.content_delta.is_empty() {
            pending_assistant
                .get_or_insert_with(String::new)
                .clone_from(&step.content);
        }
    }

    flush_thinking(&mut pending_thinking, &mut events);
    flush_assistant(&mut pending_assistant, &mut events);

    (events, compaction)
}

fn merge_stream_snapshot(current: &mut String, incoming: &str) {
    if incoming == current || current.ends_with(incoming) {
        return;
    }
    if incoming.starts_with(current.as_str()) {
        current.clear();
    }
    current.push_str(incoming);
}

fn upsert_tool_terminal(
    events: &mut Vec<TurnEvent>,
    terminals: &mut HashMap<String, usize>,
    identity: String,
    event: TurnEvent,
) {
    if let Some(index) = terminals.get(&identity).copied() {
        events[index] = event;
    } else {
        terminals.insert(identity, events.len());
        events.push(event);
    }
}

const fn step_type_label(t: StepType) -> &'static str {
    match t {
        StepType::TextResponse => "text_response",
        StepType::ToolCall => "tool_call",
        StepType::SystemMessage => "system_message",
        StepType::Compaction => "compaction",
        StepType::Finish => "finish",
        StepType::Unknown => "unknown",
    }
}

fn render_plain(view: ConversationView<'_>, turns: &[TurnExport], opts: &ExportOptions) -> String {
    let mut out = String::new();
    if let Some(header) = &opts.header_text {
        out.push_str(header.trim());
        out.push_str("\n\n");
    }

    for turn in turns {
        let _ = writeln!(out, "=== Turn {} ===\n", turn.turn);

        if let Some(prompt) = &turn.user {
            let _ = writeln!(out, "[User]: {}", prompt.trim_end());
        }

        for event in &turn.events {
            match event {
                TurnEvent::Thinking { text } if opts.include_thinking => {
                    let _ = writeln!(out, "\n[Thinking]: {}", text.trim_end());
                }
                TurnEvent::Thinking { .. } => {}
                TurnEvent::Assistant { text } => {
                    let _ = writeln!(out, "\n[Assistant]: {}", text.trim_end());
                }
                TurnEvent::ToolCall { name, args, .. } => {
                    let _ = writeln!(out, "\n[Tool Call: {name}]");
                    if opts.include_tool_args
                        && let Some(args) = args
                    {
                        let _ = writeln!(out, "  Args: {}", json_to_string(args, opts.pretty_json));
                    }
                }
                TurnEvent::ToolResult { name, result, .. } => {
                    let _ = writeln!(out, "\n[Tool Result: {name}]");
                    if let Some(result) = result {
                        let _ = writeln!(out, "{}", json_to_string(result, opts.pretty_json));
                    }
                }
                TurnEvent::ToolError { name, message, .. } => {
                    let _ = writeln!(out, "\n[Tool Error: {name}]\n  Message: {message}");
                }
                TurnEvent::System { step_type, content } => {
                    if let Some(content) = content {
                        let _ = writeln!(out, "\n[System: {step_type}]\n{}", content.trim_end());
                    }
                }
            }
        }

        if turn.compaction {
            out.push_str("\n[Compaction: history was summarized]\n");
        }

        out.push('\n');
    }

    if opts.include_token_usage {
        let _ = writeln!(
            out,
            "\n---\nConversation: {}\nTurns: {}\nTokens: {} prompt, {} response, {} total, {} thinking, {} cached",
            view.conversation_id,
            turns.len(),
            view.cumulative_usage.prompt_token_count,
            view.cumulative_usage.candidates_token_count,
            view.cumulative_usage.total_token_count,
            view.cumulative_usage.thoughts_token_count,
            view.cumulative_usage.cached_content_token_count,
        );
    }

    out
}

fn render_markdown(
    view: ConversationView<'_>,
    turns: &[TurnExport],
    opts: &ExportOptions,
) -> String {
    let mut out = String::new();
    if let Some(header) = &opts.header_text {
        out.push_str(header.trim());
        out.push_str("\n\n");
    }

    for turn in turns {
        let _ = writeln!(out, "## Turn {}\n", turn.turn);

        if let Some(prompt) = &turn.user {
            let _ = writeln!(out, "**User:** {}\n", prompt.trim_end());
        }

        for event in &turn.events {
            match event {
                TurnEvent::Thinking { text } if opts.include_thinking => {
                    let _ = writeln!(
                        out,
                        "<details><summary>Thinking</summary>\n\n{}\n\n</details>\n",
                        text.trim_end()
                    );
                }
                TurnEvent::Thinking { .. } => {}
                TurnEvent::Assistant { text } => {
                    let _ = writeln!(out, "**Assistant:** {}\n", text.trim_end());
                }
                TurnEvent::ToolCall { name, args, .. } => {
                    let _ = writeln!(out, "**Tool Call:** `{name}`\n");
                    if opts.include_tool_args
                        && let Some(args) = args
                    {
                        out.push_str("Args:\n\n```json\n");
                        out.push_str(&json_to_string(args, opts.pretty_json));
                        out.push_str("\n```\n\n");
                    }
                }
                TurnEvent::ToolResult { name, result, .. } => {
                    let _ = writeln!(out, "**Tool Result:** `{name}`\n");
                    if let Some(result) = result {
                        out.push_str("```\n");
                        out.push_str(&json_to_string(result, opts.pretty_json));
                        out.push_str("\n```\n\n");
                    }
                }
                TurnEvent::ToolError { name, message, .. } => {
                    let _ = writeln!(out, "**Tool Error:** `{name}` — {message}\n");
                }
                TurnEvent::System { step_type, content } => {
                    if let Some(content) = content {
                        let _ = writeln!(out, "_System ({step_type}):_ {}\n", content.trim_end());
                    }
                }
            }
        }

        if turn.compaction {
            out.push_str("> ⚠ History was compacted during this turn.\n\n");
        }
    }

    if opts.include_token_usage {
        out.push_str("---\n\n");
        let _ = write!(
            out,
            "**Conversation:** `{}`  \n\
             **Turns:** {}  \n\
             **Tokens:** {} prompt · {} response · {} total · {} thinking · {} cached\n",
            view.conversation_id,
            turns.len(),
            view.cumulative_usage.prompt_token_count,
            view.cumulative_usage.candidates_token_count,
            view.cumulative_usage.total_token_count,
            view.cumulative_usage.thoughts_token_count,
            view.cumulative_usage.cached_content_token_count,
        );
    }

    out
}

fn render_json(view: ConversationView<'_>, turns: &[TurnExport], opts: &ExportOptions) -> String {
    let payload = ConversationExport {
        conversation_id: view.conversation_id.to_string(),
        turns: turns.to_vec(),
        turn_count: turns.len(),
        token_usage: opts
            .include_token_usage
            .then(|| view.cumulative_usage.clone()),
    };
    if opts.pretty_json {
        serde_json::to_string_pretty(&payload)
            .unwrap_or_else(|e| format!("{{\"error\": \"failed to serialize: {e}\"}}"))
    } else {
        serde_json::to_string(&payload)
            .unwrap_or_else(|e| format!("{{\"error\": \"failed to serialize: {e}\"}}"))
    }
}

fn json_to_string(v: &JsonValue, pretty: bool) -> String {
    if pretty {
        serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
    } else {
        serde_json::to_string(v).unwrap_or_else(|_| v.to_string())
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::field_reassign_with_default
    )]
    use super::*;
    use crate::types::{
        Step, StepSource, StepStatus, StepTarget, StepType, ToolCall, UsageMetadata,
    };
    use serde_json::json;

    fn empty_view<'a>(steps: &'a [Step], usage: &'a UsageMetadata) -> ConversationView<'a> {
        ConversationView {
            conversation_id: "test-conv",
            steps,
            turn_start_indices: &[],
            user_prompts: &[],
            cumulative_usage: usage,
        }
    }

    fn step_text(idx: u32, content: &str, is_complete: bool) -> Step {
        Step {
            id: format!("s{idx}"),
            step_index: idx,
            r#type: StepType::TextResponse,
            source: StepSource::Model,
            target: StepTarget::User,
            status: StepStatus::Done,
            content: content.to_string(),
            is_complete_response: Some(is_complete),
            ..Default::default()
        }
    }

    fn step_thinking(idx: u32, delta: &str) -> Step {
        Step {
            id: format!("s{idx}"),
            step_index: idx,
            r#type: StepType::TextResponse,
            source: StepSource::Model,
            target: StepTarget::User,
            status: StepStatus::Done,
            thinking_delta: delta.to_string(),
            ..Default::default()
        }
    }

    fn step_tool_call(
        idx: u32,
        id: &str,
        name: &str,
        args: JsonValue,
        status: StepStatus,
        content: &str,
        error: &str,
    ) -> Step {
        Step {
            id: format!("s{idx}"),
            step_index: idx,
            r#type: StepType::ToolCall,
            source: StepSource::Model,
            target: StepTarget::Environment,
            status,
            content: content.to_string(),
            error: error.to_string(),
            tool_calls: vec![ToolCall {
                id: id.to_string(),
                name: name.to_string(),
                args,
                canonical_path: None,
            }],
            ..Default::default()
        }
    }

    fn step_sentinel() -> Step {
        Step {
            id: "IDLE_SENTINEL".to_string(),
            ..Default::default()
        }
    }

    fn step_compaction(idx: u32) -> Step {
        Step {
            id: format!("s{idx}"),
            step_index: idx,
            r#type: StepType::Compaction,
            ..Default::default()
        }
    }

    fn turns_1<'a>(
        turn_starts: &'a [usize],
        prompts: &'a [String],
        steps: &'a [Step],
    ) -> ConversationView<'a> {
        static EMPTY: UsageMetadata = UsageMetadata {
            prompt_token_count: 0,
            candidates_token_count: 0,
            total_token_count: 0,
            cached_content_token_count: 0,
            thoughts_token_count: 0,
        };
        ConversationView {
            conversation_id: "test-conv",
            steps,
            turn_start_indices: turn_starts,
            user_prompts: prompts,
            cumulative_usage: &EMPTY,
        }
    }

    #[test]
    fn empty_conversation_renders_empty_body() {
        let usage = UsageMetadata::default();
        let view = empty_view(&[], &usage);
        let opts = ExportOptions::default();
        let out = render_conversation(view, &opts);
        assert!(!out.contains("[User]"));
        // Footer is included by default but with zero turns.
        assert!(out.contains("Turns: 0"));
    }

    #[test]
    fn single_turn_with_user_prompt_and_assistant_text() {
        let prompts = vec!["hello".to_string()];
        let steps = vec![step_text(1, "Hi there!", true)];
        let view = turns_1(&[0], &prompts, &steps);
        let out = render_conversation(view, &ExportOptions::default());
        assert!(out.contains("=== Turn 1 ==="));
        assert!(out.contains("[User]: hello"));
        assert!(out.contains("[Assistant]: Hi there!"));
    }

    #[test]
    fn thinking_block_is_included_by_default() {
        let prompts = vec!["q".to_string()];
        let steps = vec![
            step_thinking(1, "reasoning..."),
            step_text(2, "answer", true),
        ];
        let view = turns_1(&[0], &prompts, &steps);
        let out = render_conversation(view, &ExportOptions::default());
        assert!(out.contains("[Thinking]: reasoning..."));
    }

    #[test]
    fn thinking_block_can_be_disabled() {
        let prompts = vec!["q".to_string()];
        let steps = vec![step_thinking(1, "secret")];
        let view = turns_1(&[0], &prompts, &steps);
        let opts = ExportOptions {
            include_thinking: false,
            ..ExportOptions::default()
        };
        let out = render_conversation(view, &opts);
        assert!(!out.contains("secret"));
    }

    #[test]
    fn builtin_tool_result_uses_content_field() {
        let prompts = vec!["list".to_string()];
        let steps = vec![step_tool_call(
            1,
            "call_a",
            "LIST_DIR",
            json!({"path": "."}),
            StepStatus::Done,
            "file1.txt\nfile2.txt",
            "",
        )];
        let view = turns_1(&[0], &prompts, &steps);
        let out = render_conversation(view, &ExportOptions::default());
        assert!(out.contains("[Tool Result: LIST_DIR]"));
        assert!(out.contains("file1.txt"));
        assert!(out.contains("file2.txt"));
        assert!(out.contains("\"path\""));
    }

    #[test]
    fn client_side_tool_result_uses_args_field() {
        // Mirrors the synthetic-step quirk in local.rs:1177-1194 where the
        // tool result is stuffed into `tool_calls[0].args`.
        let prompts = vec!["weather?".to_string()];
        let steps = vec![step_tool_call(
            1,
            "call_b",
            "get_weather",
            json!({"weather": "sunny"}),
            StepStatus::Done,
            "get_weather",
            "",
        )];
        let view = turns_1(&[0], &prompts, &steps);
        let out = render_conversation(view, &ExportOptions::default());
        assert!(out.contains("[Tool Result: get_weather]"));
        assert!(out.contains("sunny"));
    }

    #[test]
    fn tool_error_renders_message() {
        let prompts = vec!["run".to_string()];
        let steps = vec![step_tool_call(
            1,
            "call_c",
            "RUN_COMMAND",
            json!({"command": "rm -rf /"}),
            StepStatus::Error,
            "",
            "Permission denied",
        )];
        let view = turns_1(&[0], &prompts, &steps);
        let out = render_conversation(view, &ExportOptions::default());
        assert!(out.contains("[Tool Error: RUN_COMMAND]"));
        assert!(out.contains("Permission denied"));
    }

    #[test]
    fn multi_turn_ordering_preserved() {
        let prompts = vec!["first".to_string(), "second".to_string()];
        let steps = vec![step_text(1, "ans1", true), step_text(2, "ans2", true)];
        let view = turns_1(&[0, 1], &prompts, &steps);
        let out = render_conversation(view, &ExportOptions::default());
        let pos1 = out.find("=== Turn 1 ===").expect("turn 1 header");
        let pos_first = out.find("[User]: first").expect("user 1");
        let pos_ans1 = out.find("[Assistant]: ans1").expect("ans 1");
        let pos2 = out.find("=== Turn 2 ===").expect("turn 2 header");
        let pos_second = out.find("[User]: second").expect("user 2");
        let pos_ans2 = out.find("[Assistant]: ans2").expect("ans 2");
        assert!(pos1 < pos_first && pos_first < pos_ans1);
        assert!(pos_ans1 < pos2);
        assert!(pos2 < pos_second && pos_second < pos_ans2);
    }

    #[test]
    fn idle_sentinel_is_skipped() {
        let prompts = vec!["q".to_string()];
        let steps = vec![step_text(1, "ok", true), step_sentinel()];
        let view = turns_1(&[0], &prompts, &steps);
        let out = render_conversation(view, &ExportOptions::default());
        assert!(!out.contains("IDLE_SENTINEL"));
        assert!(out.contains("[Assistant]: ok"));
    }

    #[test]
    fn compaction_step_is_marked() {
        let prompts = vec!["q".to_string()];
        let steps = vec![step_text(1, "ans", true), step_compaction(2)];
        let view = turns_1(&[0], &prompts, &steps);
        let out = render_conversation(view, &ExportOptions::default());
        assert!(out.contains("[Compaction: history was summarized]"));
    }

    #[test]
    fn json_format_round_trips_through_turns() {
        let prompts = vec!["q".to_string()];
        let steps = vec![step_thinking(1, "thinking"), step_text(2, "answer", true)];
        let view = turns_1(&[0], &prompts, &steps);
        let opts = ExportOptions {
            format: ExportFormat::Json,
            ..ExportOptions::default()
        };
        let out = render_conversation(view, &opts);
        let parsed: ConversationExport = serde_json::from_str(&out).expect("valid json");
        assert_eq!(parsed.turn_count, 1);
        assert_eq!(parsed.turns.len(), 1);
        assert_eq!(parsed.turns[0].user.as_deref(), Some("q"));
        assert!(
            parsed.turns[0]
                .events
                .iter()
                .any(|e| matches!(e, TurnEvent::Thinking { text } if text == "thinking"))
        );
        assert!(
            parsed.turns[0]
                .events
                .iter()
                .any(|e| matches!(e, TurnEvent::Assistant { text } if text == "answer"))
        );
    }

    #[test]
    fn markdown_format_uses_markup() {
        let prompts = vec!["q".to_string()];
        let steps = vec![step_text(1, "ans", true)];
        let view = turns_1(&[0], &prompts, &steps);
        let opts = ExportOptions {
            format: ExportFormat::Markdown,
            ..ExportOptions::default()
        };
        let out = render_conversation(view, &opts);
        assert!(out.contains("## Turn 1"));
        assert!(out.contains("**User:** q"));
        assert!(out.contains("**Assistant:** ans"));
    }

    #[test]
    fn token_footer_can_be_disabled() {
        let prompts = vec!["q".to_string()];
        let steps = vec![step_text(1, "a", true)];
        let view = turns_1(&[0], &prompts, &steps);
        let opts = ExportOptions {
            include_token_usage: false,
            ..ExportOptions::default()
        };
        let out = render_conversation(view, &opts);
        assert!(!out.contains("Tokens:"));
    }

    #[test]
    fn tool_args_can_be_hidden() {
        let prompts = vec!["q".to_string()];
        let steps = vec![step_tool_call(
            1,
            "call_d",
            "RUN_COMMAND",
            json!({"command": "secret"}),
            StepStatus::Done,
            "ok",
            "",
        )];
        let view = turns_1(&[0], &prompts, &steps);
        let opts = ExportOptions {
            include_tool_args: false,
            ..ExportOptions::default()
        };
        let out = render_conversation(view, &opts);
        assert!(!out.contains("secret"));
        assert!(out.contains("[Tool Result: RUN_COMMAND]"));
        assert!(out.contains("ok"));
    }

    #[test]
    fn client_side_active_step_emits_call() {
        // The harness-driven shape for client-side tools: an Active step
        // first (call args in tool_calls[0].args, content == name), then a
        // Done step (result in tool_calls[0].args, content == name).
        let prompts = vec!["hi".to_string()];
        let steps = vec![
            step_tool_call(
                1,
                "call_e",
                "get_weather",
                json!({"city": "Tokyo"}),
                StepStatus::Active,
                "get_weather",
                "",
            ),
            step_tool_call(
                2,
                "call_e",
                "get_weather",
                json!("sunny"),
                StepStatus::Done,
                "get_weather",
                "",
            ),
        ];
        let view = turns_1(&[0], &prompts, &steps);
        let out = render_conversation(view, &ExportOptions::default());
        assert!(out.contains("[Tool Call: get_weather]"));
        assert!(out.contains("Tokyo"));
        assert!(out.contains("[Tool Result: get_weather]"));
        assert!(out.contains("sunny"));
    }

    #[test]
    fn repeated_tool_snapshots_emit_one_call_and_one_terminal_result() {
        let prompts = vec!["run it".to_string()];
        let active = step_tool_call(
            1,
            "call_repeat",
            "RUN_COMMAND",
            json!({"command_line": "echo ok"}),
            StepStatus::Active,
            "RUN_COMMAND",
            "",
        );
        let done = step_tool_call(
            1,
            "call_repeat",
            "RUN_COMMAND",
            json!({"command_line": "echo ok"}),
            StepStatus::Done,
            "ok",
            "",
        );
        let steps = vec![active.clone(), active, done.clone(), done];
        let view = turns_1(&[0], &prompts, &steps);
        let out = render_conversation(view, &ExportOptions::default());
        assert_eq!(out.matches("[Tool Call: RUN_COMMAND]").count(), 1);
        assert_eq!(out.matches("[Tool Result: RUN_COMMAND]").count(), 1);
    }

    #[test]
    fn accumulated_model_snapshots_replace_previous_text() {
        let prompts = vec!["hello".to_string()];
        let steps = vec![step_text(1, "Hel", false), step_text(1, "Hello", true)];
        let view = turns_1(&[0], &prompts, &steps);
        let out = render_conversation(view, &ExportOptions::default());
        assert!(out.contains("[Assistant]: Hello"));
        assert!(!out.contains("HelHello"));
    }

    #[test]
    fn pretty_json_can_be_disabled() {
        let prompts = vec!["q".to_string()];
        let steps = vec![step_text(1, "a", true)];
        let view = turns_1(&[0], &prompts, &steps);
        let opts = ExportOptions {
            format: ExportFormat::Json,
            pretty_json: false,
            ..ExportOptions::default()
        };
        let out = render_conversation(view, &opts);
        assert!(!out.contains('\n'));
    }

    #[test]
    fn header_text_is_prepended() {
        let prompts = vec!["q".to_string()];
        let steps = vec![step_text(1, "a", true)];
        let view = turns_1(&[0], &prompts, &steps);
        let opts = ExportOptions {
            header_text: Some("Run 42 — debugging session".to_string()),
            ..ExportOptions::default()
        };
        let out = render_conversation(view, &opts);
        let header_pos = out.find("Run 42").expect("header present");
        let turn_pos = out.find("=== Turn 1 ===").expect("turn present");
        assert!(header_pos < turn_pos);
    }

    #[test]
    fn build_turns_handles_orphan_steps() {
        // No turn starts but there are steps (e.g. harness-initiated events).
        let steps = vec![step_text(1, "orphan", true)];
        let usage = UsageMetadata::default();
        let view = empty_view(&steps, &usage);
        let turns = build_turns(view);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].turn, 1);
        assert!(turns[0].user.is_none());
    }

    #[test]
    fn steps_with_no_user_prompts_dont_render_user_label() {
        // When the caller provides steps but no recorded prompts, the user
        // block is omitted rather than rendered as "[User]: ".
        let steps = vec![step_text(1, "a", true)];
        let usage = UsageMetadata::default();
        let view = empty_view(&steps, &usage);
        let out = render_conversation(view, &ExportOptions::default());
        assert!(!out.contains("[User]:"));
    }
}
