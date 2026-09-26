//! HTTP Sidecar Server for the Antigravity SDK.
//!
//! This binary wraps the full `antigravity-sdk-rust` Agent (including localharness,
//! tools, hooks, and policies) and exposes it via a simple HTTP REST API.
//!
//! Spin/WASI components cannot make outbound TCP/WebSocket connections — only `wasi::http`.
//! This sidecar bridges that gap: it runs natively, maintains the WebSocket connection
//! to localharness, and exposes streaming SSE for the Spin component to call.
//!
//! # Key Design
//!
//! Each chat session gets its own agent process and a multi-root workspace
//! state:
//!
//! - Default: zero workspace roots; greetings and general chat create no folder.
//! - Roots: added through `POST /workspace` or an explicit existing directory in
//!   the current user message.
//! - Scratch: provisioned under app data only after confirmation for a write or
//!   build task that has no roots.
//!
//! TMP mapped commands are routed before Gemini and execute as one deterministic
//! transaction with nested resolver traces.
//!
//! # Usage
//!
//! ```bash
//! # Terminal 1: Start the sidecar
//! cd examples/agent_server
//! GEMINI_API_KEY=your-key cargo run
//!
//! # Terminal 2: Start Spin
//! cd examples/leptos_ssr_axum
//! spin build --up
//! ```

use antigravity_sdk_rust::agent::{Agent, Started};
use antigravity_sdk_rust::connection::Connection;
use antigravity_sdk_rust::conversation::{Conversation, ConversationState};
use antigravity_sdk_rust::export::{
    render_conversation, ConversationView, ExportFormat, ExportOptions,
};
use antigravity_sdk_rust::hooks::Hook;
use antigravity_sdk_rust::types::{
    AskQuestionEntry, CapabilitiesConfig, CustomSystemInstructions, GeminiConfig, GenerationConfig,
    HookResult, ModelConfig, ModelEntry, QuestionHookResult, QuestionResponse, StepSource,
    StepStatus, StepType, SystemInstructions, ThinkingLevel, ToolCall,
};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, RwLock};
use tower_http::cors::{Any, CorsLayer};
use tracing_subscriber::EnvFilter;

mod tmp_tools;
mod workspace;

use tmp_tools::{GenerateRequest, ResolvedInvocation, TmpService};
use workspace::{extract_explicit_directories, remove_explicit_directories, WorkspaceState};

static RESOLUTION_SEQUENCE: AtomicU64 = AtomicU64::new(1);
const RESOLUTION_TTL: Duration = Duration::from_secs(15 * 60);

// ---------------------------------------------------------------------------
// Confirm hook — intercepts write tools and waits for user approval
// ---------------------------------------------------------------------------

/// Payload sent from ConfirmHook to the SSE stream handler when a tool needs user approval.
struct ConfirmHookRequest {
    /// Snapshot of the tool call requiring approval.
    tool_call: ToolCall,
    /// Send `true` to approve, `false` to deny.
    result_tx: tokio::sync::oneshot::Sender<bool>,
}

/// Write tools that require explicit user confirmation on each new session.
const WRITE_TOOLS: &[&str] = &["CREATE_FILE", "EDIT_FILE", "RUN_COMMAND", "FIND_FILE"];

/// Custom [`Hook`] that blocks write-tool execution until the user approves/denies
/// via the frontend's confirmation dialog.
struct ConfirmHook {
    /// Channel to send pending confirmation requests to the SSE stream handler.
    confirm_tx: tokio::sync::mpsc::Sender<ConfirmHookRequest>,
    /// Tools that are auto-approved for this session (populated by "Allow for Session").
    auto_allowed: Arc<RwLock<HashSet<String>>>,
}

impl Hook for ConfirmHook {
    async fn pre_tool_call<'a>(
        &'a self,
        tool_call: &'a ToolCall,
    ) -> Result<HookResult, anyhow::Error> {
        // Always approve non-write tools immediately.
        if !WRITE_TOOLS.contains(&tool_call.name.as_str()) {
            return Ok(HookResult {
                allow: true,
                message: String::new(),
            });
        }
        // Check if this tool has been auto-allowed for the session.
        {
            let allowed = self.auto_allowed.read().await;
            if allowed.contains(&tool_call.name) {
                tracing::debug!("ConfirmHook: auto-approving '{}'", tool_call.name);
                return Ok(HookResult {
                    allow: true,
                    message: String::new(),
                });
            }
        }
        // Send a confirmation request to the stream handler and await the user's decision.
        let (result_tx, result_rx) = tokio::sync::oneshot::channel::<bool>();
        let req = ConfirmHookRequest {
            tool_call: tool_call.clone(),
            result_tx,
        };
        if self.confirm_tx.send(req).await.is_err() {
            // Stream handler has gone away — deny for safety.
            tracing::warn!(
                "ConfirmHook: stream handler gone, denying '{}'",
                tool_call.name
            );
            return Ok(HookResult {
                allow: false,
                message: "Stream handler unavailable".to_string(),
            });
        }
        // Block until the user decides.
        match result_rx.await {
            Ok(true) => {
                tracing::info!("ConfirmHook: user approved '{}'", tool_call.name);
                Ok(HookResult {
                    allow: true,
                    message: String::new(),
                })
            }
            Ok(false) => {
                tracing::info!("ConfirmHook: user denied '{}'", tool_call.name);
                Ok(HookResult {
                    allow: false,
                    message: format!("User denied execution of '{}'", tool_call.name),
                })
            }
            Err(_) => {
                // Receiver dropped — stream handler died, deny for safety.
                Ok(HookResult {
                    allow: false,
                    message: "Confirmation channel closed".to_string(),
                })
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Per-session state
// ---------------------------------------------------------------------------

/// All mutable state belonging to a single chat session.
struct SessionEntry {
    conversation: Arc<Conversation>,
    pending_question: Arc<Mutex<Option<tokio::sync::oneshot::Sender<QuestionHookResult>>>>,
    /// Shared auto-allowed tools set (also held by ConfirmHook for real-time updates).
    auto_allowed: Arc<RwLock<HashSet<String>>>,
    workspace: Arc<RwLock<WorkspaceState>>,
    tmp_mode: bool,
    resolutions: Arc<Mutex<HashMap<String, StoredResolution>>>,
    /// Receiver for confirmation requests from ConfirmHook.
    /// Wrapped in Arc<Mutex> so it survives across multiple conversation turns
    /// without being moved — each turn's confirm-task locks it for that turn only.
    confirm_rx: Arc<tokio::sync::Mutex<tokio::sync::mpsc::Receiver<ConfirmHookRequest>>>,
    /// Holds the oneshot TX from ConfirmHookRequest so /confirm can fire it.
    confirm_result_tx: Arc<Mutex<Option<tokio::sync::oneshot::Sender<bool>>>>,
}

#[derive(Clone)]
struct StoredResolution {
    invocation: ResolvedInvocation,
    created_at: Instant,
}

#[derive(Clone)]
struct DirectSessionHandles {
    workspace: Arc<RwLock<WorkspaceState>>,
    pending_question: Arc<Mutex<Option<tokio::sync::oneshot::Sender<QuestionHookResult>>>>,
    confirm_result_tx: Arc<Mutex<Option<tokio::sync::oneshot::Sender<bool>>>>,
    resolutions: Arc<Mutex<HashMap<String, StoredResolution>>>,
}

// ---------------------------------------------------------------------------
// Immutable server config (read once at startup)
// ---------------------------------------------------------------------------

struct ServerConfig {
    harness_path: Option<String>,
    api_key: Option<String>,
    model: String,
    app_data_dir: String,
    /// Root under which per-session workspace subdirs are created.
    base_sessions_dir: PathBuf,
    /// Optional env-level workspace override (WORKSPACE_ROOT).
    initial_workspace: Option<String>,
    scratch_base: PathBuf,
    thinking_level: ThinkingLevel,
    tmp_service: Option<TmpService>,
    tmp_binary_version: Option<String>,
}

// ---------------------------------------------------------------------------
// Shared application state
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct AppState {
    sessions: Arc<Mutex<HashMap<String, Arc<Mutex<SessionEntry>>>>>,
    config: Arc<ServerConfig>,
}

// ---------------------------------------------------------------------------
// Request / response bodies
// ---------------------------------------------------------------------------

/// Query parameters for the streaming `GET /chat/stream` endpoint.
#[derive(Debug, Deserialize)]
struct ChatStreamParams {
    message: String,
    session_id: String,
}

/// Request body for `POST /answer`.
#[derive(Debug, Deserialize)]
struct AnswerRequest {
    session_id: String,
    trajectory_id: String,
    step_index: u32,
    responses: Vec<QuestionResponse>,
    #[serde(default)]
    cancelled: bool,
}

/// Request body for `POST /confirm`.
#[derive(Debug, Deserialize)]
struct ConfirmRequest {
    session_id: String,
    trajectory_id: String,
    step_index: u32,
    accepted: bool,
    /// If true, approve all future requests for this tool in this session.
    #[serde(default)]
    allow_for_session: bool,
    /// Name of the tool being confirmed (needed for auto-allow tracking).
    tool_name: Option<String>,
}

/// Request body for `POST /halt`.
#[derive(Debug, Deserialize)]
struct HaltRequest {
    session_id: String,
}

/// Request body for `POST /workspace` — set or change a session's workspace.
#[derive(Debug, Deserialize)]
struct SetWorkspaceRequest {
    session_id: String,
    path: String,
    #[serde(default = "default_workspace_action")]
    action: String,
}

fn default_workspace_action() -> String {
    "add".to_string()
}

/// Query params for `GET /workspace`.
#[derive(Debug, Deserialize)]
struct GetWorkspaceParams {
    session_id: String,
}

// ---------------------------------------------------------------------------
// Helper: build a single SSE Event from name + JSON value
// ---------------------------------------------------------------------------

fn sse_event(event_name: &str, data: serde_json::Value) -> Event {
    Event::default()
        .event(event_name)
        .json_data(data)
        .unwrap_or_else(|_| Event::default().event(event_name).data("{}"))
}

type SseSender = tokio::sync::mpsc::Sender<Result<Event, Infallible>>;

fn is_greeting(message: &str) -> bool {
    matches!(
        message
            .trim()
            .trim_matches(|character: char| !character.is_alphanumeric())
            .to_ascii_lowercase()
            .as_str(),
        "hi" | "hello" | "hey" | "hiya" | "howdy"
    )
}

async fn finish_direct_turn(tx: &SseSender, text: &str) {
    let _ = tx
        .send(Ok(sse_event(
            "token",
            serde_json::json!({"step_index": 0, "text": text, "trajectory_id": "direct"}),
        )))
        .await;
    let _ = tx
        .send(Ok(sse_event(
            "finish",
            serde_json::json!({"text": text, "trajectory_id": "direct"}),
        )))
        .await;
    let _ = tx.send(Ok(sse_event("idle", serde_json::json!({})))).await;
    let _ = tx.send(Ok(sse_event("done", serde_json::json!({})))).await;
}

fn resolution_id() -> String {
    format!(
        "tmp-{}-{}",
        std::process::id(),
        RESOLUTION_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    )
}

fn known_tmp_tool(service: &TmpService, query: &str) -> Option<String> {
    let words = query
        .split_whitespace()
        .map(|word| {
            word.trim_matches(|character: char| !character.is_alphanumeric())
                .to_ascii_lowercase()
        })
        .collect::<HashSet<_>>();
    service
        .list_schemas(None)
        .ok()?
        .into_iter()
        .filter_map(|summary| {
            summary
                .get("tool")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .find(|tool| words.contains(&tool.to_ascii_lowercase()))
}

async fn ask_direct_questions(
    pending_question: &Arc<Mutex<Option<tokio::sync::oneshot::Sender<QuestionHookResult>>>>,
    tx: &SseSender,
    transaction_id: &str,
    questions: &[tmp_core::resolve::ResolutionQuestion],
) -> Option<Vec<QuestionResponse>> {
    let payload = questions
        .iter()
        .map(|question| {
            serde_json::json!({
                "question": question.description,
                "parameter": question.parameter,
                "provided": question.provided,
                "required": question.required,
                "allow_freeform": question.allow_freeform,
                "suggested": question.candidates.first().map(|candidate| &candidate.value),
                "options": question.candidates.iter().enumerate().map(|(index, candidate)| {
                    serde_json::json!({
                        "id": candidate.value,
                        "text": candidate.label,
                        "number": index + 1,
                        "score": candidate.score,
                        "qualifiers": candidate.qualifiers,
                        "sources": candidate.sources,
                    })
                }).collect::<Vec<_>>(),
                "is_multi_select": false,
            })
        })
        .collect::<Vec<_>>();
    let _ = tx
        .send(Ok(sse_event(
            "question",
            serde_json::json!({
                "trajectory_id": transaction_id,
                "step_index": 0,
                "questions": payload,
                "tmp_transaction_id": transaction_id,
            }),
        )))
        .await;

    let (answer_tx, answer_rx) = tokio::sync::oneshot::channel();
    *pending_question.lock().await = Some(answer_tx);
    match answer_rx.await {
        Ok(answer) if !answer.cancelled => Some(answer.responses),
        _ => None,
    }
}

async fn ask_for_workspace(
    pending_question: &Arc<Mutex<Option<tokio::sync::oneshot::Sender<QuestionHookResult>>>>,
    tx: &SseSender,
    transaction_id: &str,
) -> Option<PathBuf> {
    let question = tmp_core::resolve::ResolutionQuestion {
        parameter: "cwd".to_string(),
        description: "Choose or enter the existing folder where this command should run."
            .to_string(),
        required: true,
        provided: None,
        candidates: Vec::new(),
        allow_freeform: true,
    };
    let response = ask_direct_questions(pending_question, tx, transaction_id, &[question])
        .await?
        .into_iter()
        .next()?;
    let value = response
        .selected_option_ids
        .and_then(|values| values.into_iter().next())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(response.freeform_response);
    let path = PathBuf::from(value.trim());
    path.is_dir().then_some(path)
}

async fn request_direct_approval(
    confirm_result_tx: &Arc<Mutex<Option<tokio::sync::oneshot::Sender<bool>>>>,
    tx: &SseSender,
    transaction_id: &str,
    tool_name: &str,
    args: serde_json::Value,
) -> bool {
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    *confirm_result_tx.lock().await = Some(result_tx);
    let _ = tx
        .send(Ok(sse_event(
            "confirm",
            serde_json::json!({
                "trajectory_id": transaction_id,
                "step_index": 0,
                "tool_call": {
                    "id": transaction_id,
                    "name": tool_name,
                    "args": args,
                    "canonical_path": format!("tmp/{tool_name}"),
                },
                "tmp_transaction_id": transaction_id,
            }),
        )))
        .await;
    result_rx.await.unwrap_or(false)
}

fn response_bindings(
    result: &tmp_core::resolve::ResolveNeedsInput,
    responses: Vec<QuestionResponse>,
) -> Option<BTreeMap<String, String>> {
    let mut bindings = result
        .parameters_filled
        .iter()
        .map(|parameter| (parameter.name.clone(), parameter.value.clone()))
        .collect::<BTreeMap<_, _>>();
    for (question, response) in result.questions.iter().zip(responses) {
        if response.skipped && question.required {
            return None;
        }
        let value = response
            .selected_option_ids
            .and_then(|values| values.into_iter().next())
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                question
                    .allow_freeform
                    .then_some(response.freeform_response)
                    .filter(|value| !value.trim().is_empty())
            });
        if let Some(value) = value {
            bindings.insert(question.parameter.clone(), value);
        } else if question.required {
            return None;
        }
    }
    Some(bindings)
}

fn emit_resolver_traces(
    tx: &SseSender,
    transaction_id: &str,
    traces: &[tmp_core::resolver::ResolverTrace],
) {
    for trace in traces {
        let _ = tx.try_send(Ok(sse_event(
            "resolver_trace",
            serde_json::json!({
                "tmp_transaction_id": transaction_id,
                "trace": trace,
            }),
        )));
    }
}

async fn handle_tmp_turn(
    config: &ServerConfig,
    session_arc: &Arc<Mutex<SessionEntry>>,
    message: &str,
    tx: &SseSender,
) -> bool {
    let Some(service) = config.tmp_service.clone() else {
        return false;
    };
    let handles = {
        let session = session_arc.lock().await;
        DirectSessionHandles {
            workspace: session.workspace.clone(),
            pending_question: session.pending_question.clone(),
            confirm_result_tx: session.confirm_result_tx.clone(),
            resolutions: session.resolutions.clone(),
        }
    };

    let explicit_directories = extract_explicit_directories(message);
    let cleaned_message = remove_explicit_directories(message, &explicit_directories);
    {
        let mut workspace = handles.workspace.write().await;
        for directory in &explicit_directories {
            if let Err(error) = workspace.add_and_activate(directory) {
                let _ = tx.try_send(Ok(sse_event(
                    "error",
                    serde_json::json!({"message": error, "http_code": 400}),
                )));
                return true;
            }
        }
    }

    let trimmed = cleaned_message.trim();
    let slash = trimmed.strip_prefix("/tmp");
    if slash.is_some_and(|suffix| suffix.trim().is_empty()) {
        session_arc.lock().await.tmp_mode = true;
        finish_direct_turn(tx, "TMP force mode is on. Use `/tmp off` to exit.").await;
        return true;
    }
    if slash.is_some_and(|suffix| suffix.trim().eq_ignore_ascii_case("off")) {
        session_arc.lock().await.tmp_mode = false;
        finish_direct_turn(tx, "TMP force mode is off.").await;
        return true;
    }

    let transaction_id = resolution_id();
    let mut execute = true;
    let mut forced = slash.is_some();
    let mut query = trimmed.to_string();
    let mut generate_tool = None;
    let mut list_schemas = false;

    if let Some(suffix) = slash {
        let suffix = suffix.trim();
        if suffix.eq_ignore_ascii_case("schemas") {
            list_schemas = true;
        } else if let Some(tool) = suffix.strip_prefix("generate ") {
            generate_tool = Some(tool.trim().to_string());
        } else if let Some(intent) = suffix.strip_prefix("resolve ") {
            execute = false;
            query = intent.trim().to_string();
        } else if let Some(intent) = suffix.strip_prefix("run ") {
            query = intent.trim().to_string();
        } else if !suffix.is_empty() && !suffix.contains(char::is_whitespace) {
            generate_tool = Some(suffix.to_string());
        } else {
            query = suffix.to_string();
        }
    } else {
        let session = session_arc.lock().await;
        forced = session.tmp_mode;
    }

    if list_schemas {
        match service.list_schemas(None) {
            Ok(schemas) => {
                let _ = tx
                    .send(Ok(sse_event(
                        "tool_result",
                        serde_json::json!({
                            "id": transaction_id,
                            "name": "tmp_list_schemas",
                            "result": {"schemas": schemas},
                        }),
                    )))
                    .await;
                finish_direct_turn(tx, "TMP schemas loaded.").await;
            }
            Err(error) => {
                let _ = tx
                    .send(Ok(sse_event(
                        "error",
                        serde_json::json!({"message": error.to_string(), "http_code": 500}),
                    )))
                    .await;
                finish_direct_turn(tx, "TMP schema listing failed.").await;
            }
        }
        return true;
    }

    if let Some(tool) = generate_tool {
        let coverage_question = tmp_core::resolve::ResolutionQuestion {
            parameter: "coverage".to_string(),
            description: "Choose schema coverage.".to_string(),
            required: true,
            provided: None,
            candidates: ["core", "selected", "exhaustive"]
                .into_iter()
                .map(|value| tmp_core::resolve::ResolutionCandidate {
                    value: value.to_string(),
                    label: match value {
                        "core" => "Core commands".to_string(),
                        "selected" => "Selected subcommands".to_string(),
                        _ => "Exhaustive".to_string(),
                    },
                    score: 1.0,
                    qualifiers: BTreeMap::new(),
                    sources: vec!["tmp-generation".to_string()],
                })
                .collect(),
            allow_freeform: false,
        };
        let Some(coverage_response) = ask_direct_questions(
            &handles.pending_question,
            tx,
            &transaction_id,
            &[coverage_question],
        )
        .await
        .and_then(|responses| responses.into_iter().next())
        else {
            finish_direct_turn(tx, "TMP schema generation was cancelled.").await;
            return true;
        };
        let coverage = coverage_response
            .selected_option_ids
            .and_then(|values| values.into_iter().next())
            .unwrap_or_else(|| "core".to_string());
        let mut subcommands = Vec::new();
        if coverage == "selected" {
            let subcommands_question = tmp_core::resolve::ResolutionQuestion {
                parameter: "subcommands".to_string(),
                description: "Enter the subcommands to inspect, separated by commas.".to_string(),
                required: true,
                provided: None,
                candidates: Vec::new(),
                allow_freeform: true,
            };
            let Some(subcommands_response) = ask_direct_questions(
                &handles.pending_question,
                tx,
                &transaction_id,
                &[subcommands_question],
            )
            .await
            .and_then(|responses| responses.into_iter().next())
            else {
                finish_direct_turn(tx, "TMP schema generation was cancelled.").await;
                return true;
            };
            subcommands = subcommands_response
                .freeform_response
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect();
            if subcommands.is_empty() {
                finish_direct_turn(tx, "Selected coverage needs at least one subcommand.").await;
                return true;
            }
        }
        let mut cwd = handles
            .workspace
            .read()
            .await
            .active_cwd
            .clone()
            .map(PathBuf::from);
        if cwd.is_none() {
            cwd = ask_for_workspace(&handles.pending_question, tx, &transaction_id).await;
            if let Some(path) = &cwd {
                let _ = handles.workspace.write().await.add_and_activate(path);
            }
        }
        let Some(cwd) = cwd else {
            finish_direct_turn(tx, "Schema generation needs an existing workspace folder.").await;
            return true;
        };
        let approved = request_direct_approval(
            &handles.confirm_result_tx,
            tx,
            &transaction_id,
            "tmp_generate_schema",
            serde_json::json!({"tool": tool, "cwd": cwd}),
        )
        .await;
        if !approved {
            finish_direct_turn(tx, "TMP schema generation was cancelled.").await;
            return true;
        }
        let _ = tx
            .send(Ok(sse_event(
                "tool_start",
                serde_json::json!({
                    "id": transaction_id,
                    "name": "tmp_generate_schema",
                    "args": {"tool": tool, "cwd": cwd},
                    "label": format!("Generate exhaustive {tool} schema"),
                }),
            )))
            .await;
        match service
            .generate(&GenerateRequest {
                tool: tool.clone(),
                cwd,
                coverage: Some(coverage),
                subcommands,
                ..GenerateRequest::default()
            })
            .await
        {
            Ok(result) => {
                let _ = tx
                    .send(Ok(sse_event(
                        "tool_result",
                        serde_json::json!({"id": transaction_id, "name": "tmp_generate_schema", "result": result}),
                    )))
                    .await;
                finish_direct_turn(
                    tx,
                    &format!("Generated and validated the `{tool}` TMP schema."),
                )
                .await;
            }
            Err(error) => {
                let _ = tx
                    .send(Ok(sse_event(
                        "error",
                        serde_json::json!({"message": error.to_string(), "http_code": 500}),
                    )))
                    .await;
                finish_direct_turn(tx, "TMP schema generation failed.").await;
            }
        }
        return true;
    }

    let tool_hint = known_tmp_tool(&service, &query);
    if !forced && tool_hint.is_none() {
        return false;
    }

    let mut cwd = handles
        .workspace
        .read()
        .await
        .active_cwd
        .clone()
        .map(PathBuf::from);
    if cwd.is_none() {
        cwd = ask_for_workspace(&handles.pending_question, tx, &transaction_id).await;
        if let Some(path) = &cwd {
            if handles
                .workspace
                .write()
                .await
                .add_and_activate(path)
                .is_err()
            {
                cwd = None;
            }
        }
    }
    let Some(cwd) = cwd else {
        finish_direct_turn(
            tx,
            "TMP needs an existing folder for this workspace-aware command.",
        )
        .await;
        return true;
    };
    if !handles.workspace.read().await.contains(&cwd) {
        finish_direct_turn(
            tx,
            "TMP rejected a cwd outside the registered workspace roots.",
        )
        .await;
        return true;
    }

    let _ = tx
        .send(Ok(sse_event(
            "tool_start",
            serde_json::json!({
                "id": transaction_id,
                "name": "tmp_transaction",
                "args": {"query": query, "tool": tool_hint, "cwd": cwd},
                "label": "Resolve and execute with TMP",
            }),
        )))
        .await;

    let mut attempt = match service.resolve(&query, tool_hint.as_deref(), &cwd) {
        Ok(attempt) => attempt,
        Err(error) => {
            if forced {
                let _ = tx
                    .send(Ok(sse_event(
                        "error",
                        serde_json::json!({"message": error.to_string(), "http_code": 422}),
                    )))
                    .await;
                finish_direct_turn(tx, "TMP could not match that request.").await;
                return true;
            }
            return false;
        }
    };

    loop {
        match attempt {
            tmp_core::resolve::ResolveAttempt::ResolverError { result } => {
                emit_resolver_traces(tx, &transaction_id, &result.resolver_traces);
                let _ = tx
                    .send(Ok(sse_event(
                        "tool_result",
                        serde_json::json!({
                            "id": transaction_id,
                            "name": "tmp_transaction",
                            "result": result,
                            "error": "A required TMP resolver failed.",
                        }),
                    )))
                    .await;
                finish_direct_turn(tx, "TMP stopped because a required resolver failed.").await;
                return true;
            }
            tmp_core::resolve::ResolveAttempt::NeedsInput { result } => {
                emit_resolver_traces(tx, &transaction_id, &result.resolver_traces);
                let Some(responses) = ask_direct_questions(
                    &handles.pending_question,
                    tx,
                    &transaction_id,
                    &result.questions,
                )
                .await
                else {
                    finish_direct_turn(tx, "TMP clarification was cancelled.").await;
                    return true;
                };
                if result.questions.len() == 1 && result.questions[0].parameter == "operation" {
                    let Some(selected) = responses
                        .first()
                        .and_then(|response| response.selected_option_ids.as_ref())
                        .and_then(|values| values.first())
                    else {
                        finish_direct_turn(tx, "TMP needs an operation selection.").await;
                        return true;
                    };
                    attempt = match service.resolve(selected, tool_hint.as_deref(), &cwd) {
                        Ok(attempt) => attempt,
                        Err(error) => {
                            finish_direct_turn(tx, &format!("TMP could not resume: {error}")).await;
                            return true;
                        }
                    };
                    continue;
                }
                let Some(bindings) = response_bindings(&result, responses) else {
                    finish_direct_turn(tx, "TMP did not receive all required values.").await;
                    return true;
                };
                attempt =
                    match service.resume(&result.operation_id, Some(&result.tool), &cwd, &bindings)
                    {
                        Ok(attempt) => attempt,
                        Err(error) => {
                            finish_direct_turn(tx, &format!("TMP could not resume: {error}")).await;
                            return true;
                        }
                    };
            }
            tmp_core::resolve::ResolveAttempt::Ready { result } => {
                emit_resolver_traces(tx, &transaction_id, &result.resolver_traces);
                let invocation = match service.invocation(&result, &cwd) {
                    Ok(invocation) => invocation,
                    Err(error) => {
                        finish_direct_turn(tx, &format!("TMP invocation failed: {error}")).await;
                        return true;
                    }
                };
                {
                    let mut resolutions = handles.resolutions.lock().await;
                    resolutions.retain(|_, stored| stored.created_at.elapsed() < RESOLUTION_TTL);
                    resolutions.insert(
                        transaction_id.clone(),
                        StoredResolution {
                            invocation: invocation.clone(),
                            created_at: Instant::now(),
                        },
                    );
                }
                if !execute {
                    let _ = tx
                        .send(Ok(sse_event(
                            "tool_result",
                            serde_json::json!({
                                "id": transaction_id,
                                "name": "tmp_transaction",
                                "result": {"resolution_id": transaction_id, "invocation": invocation},
                            }),
                        )))
                        .await;
                    finish_direct_turn(tx, "TMP resolved the command without executing it.").await;
                    return true;
                }

                if TmpService::requires_approval(&invocation)
                    && !request_direct_approval(
                        &handles.confirm_result_tx,
                        tx,
                        &transaction_id,
                        "tmp_run",
                        serde_json::json!({
                            "resolution_id": transaction_id,
                            "command": invocation.command,
                            "cwd": invocation.cwd,
                        }),
                    )
                    .await
                {
                    finish_direct_turn(tx, "TMP execution was cancelled.").await;
                    return true;
                }

                let stored = {
                    let mut resolutions = handles.resolutions.lock().await;
                    resolutions
                        .remove(&transaction_id)
                        .filter(|stored| stored.created_at.elapsed() < RESOLUTION_TTL)
                };
                let Some(stored) = stored else {
                    finish_direct_turn(tx, "TMP resolution expired before execution.").await;
                    return true;
                };
                let execute_service = service.clone();
                let execution = tokio::task::spawn_blocking(move || {
                    execute_service.execute(&stored.invocation, false)
                })
                .await;
                match execution {
                    Ok(Ok(result)) => {
                        let success = result
                            .get("success")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false);
                        let _ = tx
                            .send(Ok(sse_event(
                                "tool_result",
                                serde_json::json!({
                                    "id": transaction_id,
                                    "name": "tmp_transaction",
                                    "result": result,
                                }),
                            )))
                            .await;
                        finish_direct_turn(
                            tx,
                            if success {
                                "TMP executed the resolved command successfully."
                            } else {
                                "TMP executed the command, but it returned a non-zero exit status."
                            },
                        )
                        .await;
                    }
                    Ok(Err(error)) => {
                        finish_direct_turn(tx, &format!("TMP execution failed: {error}")).await;
                    }
                    Err(error) => {
                        finish_direct_turn(tx, &format!("TMP execution task failed: {error}"))
                            .await;
                    }
                }
                return true;
            }
        }
    }
}

fn looks_like_write_or_build_task(message: &str) -> bool {
    const VERBS: &[&str] = &[
        "build",
        "compile",
        "create",
        "edit",
        "fix",
        "generate",
        "implement",
        "install",
        "refactor",
        "run",
        "test",
        "update",
        "write",
    ];
    let lower = message.to_ascii_lowercase();
    VERBS
        .iter()
        .any(|verb| lower.split_whitespace().any(|word| word == *verb))
}

async fn provision_scratch_if_needed(
    config: &ServerConfig,
    workspace: &Arc<RwLock<WorkspaceState>>,
    confirm_result_tx: &Arc<Mutex<Option<tokio::sync::oneshot::Sender<bool>>>>,
    message: &str,
    tx: &SseSender,
) -> bool {
    if workspace.read().await.active_cwd.is_some() || !looks_like_write_or_build_task(message) {
        return true;
    }
    let transaction_id = resolution_id();
    if !request_direct_approval(
        confirm_result_tx,
        tx,
        &transaction_id,
        "provision_workspace",
        serde_json::json!({
            "message": "Create a scratch workspace for this task?",
            "scratch_base": config.scratch_base,
        }),
    )
    .await
    {
        finish_direct_turn(
            tx,
            "The task needs a workspace, and scratch provisioning was declined.",
        )
        .await;
        return false;
    }
    match workspace
        .write()
        .await
        .create_scratch(&config.scratch_base, message)
    {
        Ok(path) => {
            let _ = tx
                .send(Ok(sse_event(
                    "workspace",
                    serde_json::json!({"active_cwd": path, "provisioned": true}),
                )))
                .await;
            true
        }
        Err(error) => {
            finish_direct_turn(tx, &format!("Could not create scratch workspace: {error}")).await;
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Helper: create a new agent session
// ---------------------------------------------------------------------------

async fn build_session(
    config: &ServerConfig,
    session_id: &str,
) -> Result<SessionEntry, anyhow::Error> {
    let workspace = WorkspaceState::with_initial_root(config.initial_workspace.as_deref())
        .map_err(|error| anyhow::anyhow!("invalid initial workspace: {error}"))?;
    tracing::info!(
        "Session {session_id}: {} registered workspace root(s)",
        workspace.roots.len()
    );

    let mut base = Agent::builder();
    if let Some(ref path) = config.harness_path {
        base = base.binary_path(path.clone());
    }
    if let Some(ref key) = config.api_key {
        base = base.api_key(key.clone());
    }

    let model_name = config.model.clone();

    let capabilities = CapabilitiesConfig {
        enabled_tools: None, // default = all
        disabled_tools: None,
        compaction_threshold: None,
        image_model: None,
        finish_tool_schema_json: None,
    };

    let system_text =
        "You are an expert AI coding assistant. \
         A session may have zero or more registered workspace roots. The current roots and active \
         directory are included at the start of each user turn. Do not inspect or create a workspace \
         for greetings, acknowledgements, general questions, or web-only requests. \
         CRITICAL PATH RULE: When specifying file paths in tool arguments, you MUST use plain \
         absolute filesystem paths that start with '/'. \
         NEVER use file:// or file:/// URI prefixes — they are not valid filesystem paths and \
         will cause tool failures. Always write paths as: /absolute/path/to/file, never as \
         file:///absolute/path/to/file. \
         Only use filesystem tools (like listing directory contents, reading/searching files, and running commands) when relevant to the user request. Do not access the workspace filesystem or run directory listings for queries that only need web search or general information. \
         TMP mapped commands are routed before this model turn. Never repeat a mapped command with \
         generic discovery or command tools after TMP has returned a clarification or resolver error. \
         Use markdown formatting for all responses including code blocks."
            .to_string();

    // Build the shared auto-allowed set and confirm channel.
    // ConfirmHook holds the Sender and auto_allowed Arc.
    // SessionEntry holds the Receiver (moved into stream handler on first chat).
    let auto_allowed: Arc<RwLock<HashSet<String>>> = Arc::new(RwLock::new(HashSet::new()));
    let (confirm_tx, confirm_rx) = tokio::sync::mpsc::channel::<ConfirmHookRequest>(4);
    let hook = Arc::new(ConfirmHook {
        confirm_tx,
        auto_allowed: auto_allowed.clone(),
    });

    // NOTE: We intentionally do NOT call .workspaces() here.
    // When .workspaces() is set, the SDK automatically prepends workspace_only policies
    // BEFORE allow_all() in the hook chain. That workspace_only gate then denies any
    // file operation that doesn't match the allowed paths — even after the user has
    // explicitly approved via ConfirmHook. Since we manage all access control through
    // ConfirmHook + allow_all(), we skip workspace registration to avoid this conflict.
    // The workspace path is already communicated to the agent via the system prompt.
    //
    // Builder type-state: all configuration methods (.hook, .capabilities, etc.) must
    // come BEFORE .allow_all() which transitions NoPolicies → HasPolicies. After that,
    // only .build() is available.
    //
    let gemini_cfg = GeminiConfig {
        api_key: config.api_key.clone(),
        models: ModelConfig {
            default: ModelEntry {
                name: model_name.clone(),
                api_key: None,
                generation: GenerationConfig {
                    thinking_level: Some(config.thinking_level),
                },
            },
            image_generation: ModelEntry::default(),
        },
        enable_google_search: Some(true),
        enable_url_context: Some(true),
        ..Default::default()
    };
    if let Some(service) = config.tmp_service.clone() {
        base = base
            .tool(Arc::new(tmp_tools::TmpListSchemasTool::new(
                service.clone(),
            )))
            .tool(Arc::new(tmp_tools::TmpResolveTool::new(service.clone())))
            .tool(Arc::new(tmp_tools::TmpRunTool::new(service.clone())))
            .tool(Arc::new(tmp_tools::TmpGenerateSchemaTool::new(service)));
    }

    let agent: Agent<Started> = base
        .app_data_dir(&config.app_data_dir)
        .default_model(model_name)
        .gemini_config(gemini_cfg)
        .hook(hook) // register ConfirmHook before allow_all()
        .capabilities(capabilities)
        .system_instructions(SystemInstructions::Custom(CustomSystemInstructions {
            text: system_text,
        }))
        .allow_all() // type-state: NoPolicies → HasPolicies
        .build()
        .start()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to start agent for session {session_id}: {e}"))?;

    let conversation = agent.conversation();

    // Restore the in-memory conversation state from disk if a snapshot
    // exists for this session. This is what makes /export work after a
    // sidecar restart: the new agent finds the prior turn history and
    // token usage already on disk and loads it in.
    let state_path = config
        .base_sessions_dir
        .join(session_id)
        .join("session.json");
    if state_path.exists() {
        if let Err(e) = conversation.load_state(&state_path).await {
            tracing::warn!(
                "Session {session_id}: could not load persisted state from {state_path:?}: {e}"
            );
        } else {
            tracing::info!("Session {session_id}: restored persisted state from {state_path:?}");
        }
    }

    Ok(SessionEntry {
        conversation,
        pending_question: Arc::new(Mutex::new(None)),
        auto_allowed,
        workspace: Arc::new(RwLock::new(workspace)),
        tmp_mode: false,
        resolutions: Arc::new(Mutex::new(HashMap::new())),
        confirm_rx: Arc::new(tokio::sync::Mutex::new(confirm_rx)),
        confirm_result_tx: Arc::new(Mutex::new(None)),
    })
}

/// Look up or lazily create a session entry. Returns a clone of the Arc<Mutex<SessionEntry>>.
async fn get_or_create_session(
    state: &AppState,
    session_id: &str,
) -> Result<Arc<Mutex<SessionEntry>>, anyhow::Error> {
    let sessions = state.sessions.lock().await;
    if let Some(entry) = sessions.get(session_id) {
        return Ok(entry.clone());
    }
    // Not found — create fresh
    drop(sessions); // release lock while we do the async build
    let entry = build_session(&state.config, session_id).await?;
    let entry_arc = Arc::new(Mutex::new(entry));
    let mut sessions = state.sessions.lock().await;
    // Double-check after re-acquiring (another request may have beaten us)
    sessions
        .entry(session_id.to_string())
        .or_insert_with(|| entry_arc.clone());
    Ok(sessions[session_id].clone())
}

// ---------------------------------------------------------------------------
// GET /chat/stream — SSE streaming
// ---------------------------------------------------------------------------

async fn chat_stream_handler(
    State(state): State<AppState>,
    axum::extract::Query(params): axum::extract::Query<ChatStreamParams>,
) -> impl IntoResponse {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(2048);

    let session_id = params.session_id.clone();
    let direct_greeting = is_greeting(&params.message);
    if direct_greeting {
        let tx_direct = tx.clone();
        tokio::spawn(async move {
            finish_direct_turn(&tx_direct, "Hello.").await;
        });
    }

    // Get (or lazily create) the session — on failure emit error events via the same channel
    if !direct_greeting {
        match get_or_create_session(&state, &session_id).await {
            Err(e) => {
                tracing::error!("Failed to create session {session_id}: {e:?}");
                let tx2 = tx.clone();
                tokio::spawn(async move {
                    let _ = tx2
                        .send(Ok(sse_event(
                            "error",
                            serde_json::json!({
                                "message": format!("Failed to start agent: {e}"),
                                "http_code": 500,
                            }),
                        )))
                        .await;
                    let _ = tx2.send(Ok(sse_event("idle", serde_json::json!({})))).await;
                    let _ = tx2.send(Ok(sse_event("done", serde_json::json!({})))).await;
                });
            }
            Ok(session_arc) => {
                let state_for_save = state.clone();
                let session_id_for_save = session_id.clone();
                let message = params.message.clone();
                tokio::spawn(async move {
                    if handle_tmp_turn(&state_for_save.config, &session_arc, &message, &tx).await {
                        return;
                    }

                    let (agent, pending_question, confirm_rx_arc, confirm_result_tx, workspace) = {
                        let session = session_arc.lock().await;
                        (
                            session.conversation.clone(),
                            session.pending_question.clone(),
                            session.confirm_rx.clone(), // Arc clone — receiver stays in session
                            session.confirm_result_tx.clone(),
                            session.workspace.clone(),
                        )
                    };
                    if !provision_scratch_if_needed(
                        &state_for_save.config,
                        &workspace,
                        &confirm_result_tx,
                        &message,
                        &tx,
                    )
                    .await
                    {
                        return;
                    }

                    // ── Concurrent confirm-request handler ─────────────────────────────
                    // Spawned as its own task so it NEVER blocks the step-stream loop.
                    // Locks the shared confirm_rx for this turn only; the lock is released
                    // when this task exits (turn ends), allowing the next turn to reuse it.
                    let tx_confirm = tx.clone();
                    let confirm_result_tx2 = confirm_result_tx.clone();
                    // watch channel: step-stream stores the LATEST WaitingForUser context.
                    // Using watch instead of mpsc so that:
                    //   - send() never blocks (no capacity to fill up)
                    //   - confirm-task always reads the most-recent (trajectory_id, step_index)
                    //   - auto-approved WaitingForUser steps don't accumulate in a buffer and
                    //     block the step-stream loop when the confirm-task is idle.
                    let (ctx_watch_tx, ctx_watch_rx) =
                        tokio::sync::watch::channel((String::new(), 0u32));
                    let confirm_task = tokio::spawn(async move {
                        let mut rx = confirm_rx_arc.lock().await;
                        tracing::debug!("confirm-task: started, waiting for ConfirmHookRequests");
                        while let Some(req) = rx.recv().await {
                            tracing::info!(
                                tool = %req.tool_call.name,
                                "confirm-task: received request — emitting SSE"
                            );
                            // Read the latest WaitingForUser context written by the step-stream.
                            // watch::Sender::borrow() never blocks — just reads the current value.
                            let (trajectory_id, step_index) = ctx_watch_rx.borrow().clone();
                            let _ = tx_confirm
                                .send(Ok(sse_event(
                                    "confirm",
                                    serde_json::json!({
                                        "trajectory_id": trajectory_id,
                                        "step_index":    step_index,
                                        "tool_call": {
                                            "id":             req.tool_call.id,
                                            "name":           req.tool_call.name,
                                            "args":           req.tool_call.args,
                                            "canonical_path": req.tool_call.canonical_path,
                                        },
                                    }),
                                )))
                                .await;
                            let mut crt = confirm_result_tx2.lock().await;
                            *crt = Some(req.result_tx);
                            tracing::debug!("confirm-task: result_tx stored, waiting for /confirm");
                        }
                        tracing::debug!("confirm-task: channel closed — exiting");
                    });

                    // ── Send the prompt ────────────────────────────────────────────────
                    let workspace_context = {
                        let session = session_arc.lock().await;
                        let context = serde_json::to_string(&*session.workspace.read().await)
                            .unwrap_or_else(|_| "{}".to_string());
                        context
                    };
                    let model_prompt = format!(
                        "Current workspace state: {workspace_context}\n\nUser request: {message}"
                    );
                    tracing::debug!(msg = %message, "stream-handler: sending prompt");
                    if let Err(e) = agent.send(&model_prompt).await {
                        tracing::error!("stream-handler: send error: {e}");
                        let _ = tx
                            .send(Ok(sse_event(
                                "error",
                                serde_json::json!({
                                    "message": format!("{e}"),
                                    "http_code": 500,
                                }),
                            )))
                            .await;
                        let _ = tx.send(Ok(sse_event("idle", serde_json::json!({})))).await;
                        let _ = tx.send(Ok(sse_event("done", serde_json::json!({})))).await;
                        return;
                    }

                    let mut step_stream = agent.receive_steps();
                    let conn = agent.connection();

                    // Track which tool call IDs we've already emitted tool_start for.
                    // The SDK sends multiple Active status updates for the same step while
                    // it runs — we only want to emit tool_start once per unique call ID.
                    let mut seen_tool_ids: std::collections::HashSet<String> =
                        std::collections::HashSet::new();

                    while let Some(step_res) = step_stream.next().await {
                        match step_res {
                            Err(e) => {
                                tracing::error!("stream-handler: step error: {e}");
                                let _ = tx
                                    .send(Ok(sse_event(
                                        "error",
                                        serde_json::json!({
                                            "message": format!("{e}"),
                                            "http_code": 500,
                                        }),
                                    )))
                                    .await;
                                let _ = tx.send(Ok(sse_event("idle", serde_json::json!({})))).await;
                                let _ = tx.send(Ok(sse_event("done", serde_json::json!({})))).await;
                                break;
                            }
                            Ok(step) => {
                                let step_index = step.step_index;
                                let trajectory_id = step.trajectory_id.clone();

                                tracing::debug!(
                                    step_index,
                                    status  = ?step.status,
                                    r#type  = ?step.r#type,
                                    source  = ?step.source,
                                    tools   = step.tool_calls.len(),
                                    "stream-handler: step received"
                                );

                                // ── thought delta ──────────────────────────────────────
                                if step.source == StepSource::Model
                                    && !step.thinking_delta.is_empty()
                                {
                                    let _ = tx
                                        .send(Ok(sse_event(
                                            "thought",
                                            serde_json::json!({
                                                "step_index": step_index,
                                                "text": step.thinking_delta,
                                                "trajectory_id": &trajectory_id,
                                            }),
                                        )))
                                        .await;
                                }

                                // ── text token delta ───────────────────────────────────
                                // Skip token emission for ToolCall steps — their content_delta
                                // is the tool label (e.g. "Workspace directory listing"), not
                                // assistant prose. The label is passed via tool_start instead.
                                if step.source == StepSource::Model
                                    && !step.content_delta.is_empty()
                                    && step.r#type != StepType::ToolCall
                                {
                                    let _ = tx
                                        .send(Ok(sse_event(
                                            "token",
                                            serde_json::json!({
                                                "step_index": step_index,
                                                "text": step.content_delta,
                                                "trajectory_id": &trajectory_id,
                                            }),
                                        )))
                                        .await;
                                }

                                // ── tool calls ─────────────────────────────────────────
                                if step.r#type == StepType::ToolCall {
                                    for call in &step.tool_calls {
                                        if step.status == StepStatus::Active {
                                            // Only emit tool_start once per call ID.
                                            if seen_tool_ids.insert(call.id.clone()) {
                                                tracing::info!(
                                                    tool = %call.name, id = %call.id,
                                                    "stream-handler: tool_start"
                                                );
                                                let _ = tx
                                                    .send(Ok(sse_event(
                                                        "tool_start",
                                                        serde_json::json!({
                                                            "id":             call.id,
                                                            "name":           call.name,
                                                            "args":           call.args,
                                                            "canonical_path": call.canonical_path,
                                                            // step.content is the human-readable label
                                                            // the agent sets for this action (e.g. "Change Directory").
                                                            "label":          step.content,
                                                            "trajectory_id":  &trajectory_id,
                                                        }),
                                                    )))
                                                    .await;
                                            }
                                        } else if step.status == StepStatus::Done
                                            || step.status == StepStatus::Error
                                            || step.status == StepStatus::TerminalError
                                        {
                                            // If this tool was never seen as Active (e.g. auto-approved
                                            // non-WRITE_TOOLS like LIST_DIR that go straight from
                                            // WaitingForUser → Done), emit a synthetic tool_start first
                                            // so the frontend creates a proper ToolCallView card.
                                            if seen_tool_ids.insert(call.id.clone()) {
                                                tracing::info!(
                                                    tool = %call.name, id = %call.id,
                                                    "stream-handler: synthetic tool_start (skipped Active)"
                                                );
                                                let _ = tx
                                                    .send(Ok(sse_event(
                                                        "tool_start",
                                                        serde_json::json!({
                                                            "id":             call.id,
                                                            "name":           call.name,
                                                            "args":           call.args,
                                                            "canonical_path": call.canonical_path,
                                                            "label":          step.content,
                                                            "trajectory_id":  &trajectory_id,
                                                        }),
                                                    )))
                                                    .await;
                                            }
                                            tracing::info!(
                                                tool   = %call.name,
                                                status = ?step.status,
                                                "stream-handler: tool_result"
                                            );
                                            // For Done steps, call.args contains the full result
                                            // (e.g. combined_output, exit_code for RUN_COMMAND).
                                            // step.content is only the step label ("Create Rust Project"),
                                            // not the actual command stdout.
                                            let result_val = if step.status == StepStatus::Done {
                                                call.args.clone()
                                            } else {
                                                serde_json::Value::Null
                                            };
                                            let error_val = if step.status == StepStatus::Error {
                                                Some(if step.error.is_empty() {
                                                    "Tool execution failed".to_string()
                                                } else {
                                                    step.error.clone()
                                                })
                                            } else {
                                                None
                                            };
                                            let _ = tx
                                                .send(Ok(sse_event(
                                                    "tool_result",
                                                    serde_json::json!({
                                                        "id":             call.id,
                                                        "name":           call.name,
                                                        "result":         result_val,
                                                        "error":          error_val,
                                                        "canonical_path": call.canonical_path,
                                                        "trajectory_id":  &trajectory_id,
                                                    }),
                                                )))
                                                .await;
                                        }
                                    }
                                }

                                // ── usage metadata ─────────────────────────────────────
                                if let Some(ref usage) = step.usage_metadata {
                                    let _ = tx.send(Ok(sse_event("usage", serde_json::json!({
                                    "prompt_token_count":      usage.prompt_token_count,
                                    "candidates_token_count":  usage.candidates_token_count,
                                    "total_token_count":       usage.total_token_count,
                                    "thoughts_token_count":    usage.thoughts_token_count,
                                })))).await;
                                }

                                // ── compaction ─────────────────────────────────────────
                                if step.r#type == StepType::Compaction {
                                    let _ = tx
                                        .send(Ok(sse_event(
                                            "compaction",
                                            serde_json::json!({
                                                "step_index": step_index,
                                                "trajectory_id": &trajectory_id,
                                            }),
                                        )))
                                        .await;
                                }

                                // ── finish (structured output) ─────────────────────────
                                if step.r#type == StepType::Finish {
                                    let _ = tx
                                        .send(Ok(sse_event(
                                            "finish",
                                            serde_json::json!({
                                                "structured_output": step.structured_output,
                                                "text": step.content,
                                                "trajectory_id": &trajectory_id,
                                            }),
                                        )))
                                        .await;
                                }

                                // ── status update ──────────────────────────────────────
                                let status_str = match step.status {
                                    StepStatus::Active => Some("ACTIVE"),
                                    StepStatus::Done => Some("DONE"),
                                    StepStatus::Error => Some("ERROR"),
                                    StepStatus::WaitingForUser => Some("WAITING_FOR_USER"),
                                    StepStatus::Canceled => Some("CANCELED"),
                                    StepStatus::TerminalError => Some("TERMINAL_ERROR"),
                                    StepStatus::Unknown => None,
                                };
                                if let Some(status) = status_str {
                                    let _ = tx
                                        .send(Ok(sse_event(
                                            "status",
                                            serde_json::json!({
                                                "step_index": step_index,
                                                "status":     status,
                                                "trajectory_id": &trajectory_id,
                                            }),
                                        )))
                                        .await;
                                }

                                // ── question (WAITING_FOR_USER with ask_question content) ──
                                // NOTE: tool-confirm WAITING_FOR_USER is handled by the
                                // concurrent confirm-task above — no blocking needed here.
                                if step.status == StepStatus::WaitingForUser
                                    && !trajectory_id.is_empty()
                                {
                                    let questions: Vec<AskQuestionEntry> =
                                        serde_json::from_str(&step.content).unwrap_or_default();

                                    if !questions.is_empty() {
                                        tracing::info!(
                                            count = questions.len(),
                                            "stream-handler: agent question"
                                        );
                                        let _ = tx
                                            .send(Ok(sse_event(
                                                "question",
                                                serde_json::json!({
                                                    "trajectory_id": trajectory_id,
                                                    "step_index":    step_index,
                                                    "questions":     questions,
                                                }),
                                            )))
                                            .await;

                                        let (oneshot_tx, oneshot_rx) =
                                            tokio::sync::oneshot::channel::<QuestionHookResult>();
                                        {
                                            let mut pq = pending_question.lock().await;
                                            *pq = Some(oneshot_tx);
                                        }
                                        if let Ok(answer) = oneshot_rx.await {
                                            if let Err(e) = conn
                                                .send_question_response(
                                                    &trajectory_id,
                                                    step_index,
                                                    answer,
                                                )
                                                .await
                                            {
                                                let _ = tx.send(Ok(sse_event("error", serde_json::json!({
                                                "message": format!("Failed to send question response: {e}"),
                                                "http_code": 500,
                                            })))).await;
                                            }
                                        }
                                    } else {
                                        // Tool-confirm WaitingForUser — write latest context to
                                        // the watch slot. watch::Sender::send() never blocks.
                                        tracing::debug!(
                                        step_index,
                                        tools = step.tool_calls.len(),
                                        "stream-handler: WaitingForUser (tool confirm) — handled by confirm-task"
                                    );
                                        let _ =
                                            ctx_watch_tx.send((trajectory_id.clone(), step_index));
                                    }
                                }

                                // ── error step ─────────────────────────────────────────
                                if !step.error.is_empty() {
                                    tracing::warn!(err = %step.error, "stream-handler: step error field");
                                    let _ = tx
                                        .send(Ok(sse_event(
                                            "error",
                                            serde_json::json!({
                                                "message":   step.error,
                                                "http_code": step.http_code,
                                            }),
                                        )))
                                        .await;
                                }
                            }
                        }
                    }

                    tracing::debug!("stream-handler: step stream ended — sending idle+done");
                    let _ = tx.send(Ok(sse_event("idle", serde_json::json!({})))).await;
                    let _ = tx.send(Ok(sse_event("done", serde_json::json!({})))).await;

                    // Persist the post-turn state to disk so /export keeps working
                    // across sidecar restarts. Best-effort — a failure here is
                    // logged but never fails the user's turn.
                    let save_path = state_for_save
                        .config
                        .base_sessions_dir
                        .join(&session_id_for_save)
                        .join("session.json");
                    if let Err(e) = agent.save_state(&save_path).await {
                        tracing::warn!(
                            "stream-handler: could not persist session {} to {:?}: {e}",
                            session_id_for_save,
                            save_path
                        );
                    } else {
                        tracing::debug!(
                            "stream-handler: persisted session {} to {:?}",
                            session_id_for_save,
                            save_path
                        );
                    }

                    // Abort the confirm-task so it releases the Arc<Mutex<Receiver>> lock.
                    // Without this the task sits in recv() forever holding the lock, and
                    // the next turn's confirm-task can never acquire it → deadlock.
                    confirm_task.abort();
                });
            }
        }
    }

    let stream =
        futures_util::stream::unfold(
            rx,
            |mut rx| async move { rx.recv().await.map(|val| (val, rx)) },
        );

    Sse::new(stream).keep_alive(
        // Send a SSE comment (`: ping`) every 15 s while the stream is open.
        // This prevents the browser (and any intermediate proxy/WASM layer) from
        // treating a silent confirm-wait as an idle connection and dropping it.
        KeepAlive::new()
            .interval(std::time::Duration::from_secs(15))
            .text("ping"),
    )
}

// ---------------------------------------------------------------------------
// GET /resolve/folder?name=<folder-name>
// Locate directories on this machine matching the given name.
// Called after the browser's showDirectoryPicker() returns a handle.name.
// ---------------------------------------------------------------------------

async fn resolve_folder_handler(
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let name = match params.get("name") {
        Some(n) if !n.trim().is_empty() => n.trim().to_string(),
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "name parameter is required" })),
            )
        }
    };

    let home_dir = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());

    // Search under $HOME, max depth 6, skip hidden dirs, take first 10 matches
    let output = tokio::process::Command::new("find")
        .args([
            &home_dir,
            "-maxdepth",
            "6",
            "-type",
            "d",
            "-name",
            &name,
            // Prune hidden directories for speed
            "!",
            "-path",
            "*/.*",
        ])
        .output()
        .await
        .unwrap_or_else(|_| std::process::Output {
            status: Default::default(),
            stdout: vec![],
            stderr: vec![],
        });

    let paths: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(String::from)
        .take(10)
        .collect();

    tracing::info!("resolve_folder: '{}' -> {} match(es)", name, paths.len());

    (
        StatusCode::OK,
        Json(serde_json::json!({ "name": name, "paths": paths })),
    )
}

// ---------------------------------------------------------------------------
// GET /media — serve generated images and other local files
// ---------------------------------------------------------------------------

/// Query parameters for `GET /media`.
#[derive(Debug, Deserialize)]
struct MediaParams {
    path: String,
}

async fn media_handler(
    axum::extract::Query(params): axum::extract::Query<MediaParams>,
) -> impl IntoResponse {
    use axum::http::header;

    let path = std::path::Path::new(&params.path);

    // Security: only serve files, not directories or symlinks to directories
    if !path.is_file() {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/plain")],
            Vec::new(),
        )
            .into_response();
    }

    let content_type = match path.extension().and_then(|e| e.to_str()) {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        _ => "application/octet-stream",
    };

    match tokio::fs::read(path).await {
        Ok(bytes) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, content_type)],
            bytes,
        )
            .into_response(),
        Err(e) => {
            tracing::error!("media_handler: failed to read {:?}: {e}", path);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(header::CONTENT_TYPE, "text/plain")],
                Vec::new(),
            )
                .into_response()
        }
    }
}

// ---------------------------------------------------------------------------
// POST /halt
// ---------------------------------------------------------------------------

async fn halt_handler(
    State(state): State<AppState>,
    Json(req): Json<HaltRequest>,
) -> impl IntoResponse {
    let sessions = state.sessions.lock().await;
    let Some(entry_arc) = sessions.get(&req.session_id).cloned() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": "Session not found" })),
        );
    };
    drop(sessions);
    let session = entry_arc.lock().await;
    match session.conversation.connection().send_halt_request().await {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({ "ok": true }))),
        Err(e) => {
            tracing::error!("Halt error: {e:?}");
            (
                StatusCode::CONFLICT,
                Json(serde_json::json!({ "ok": false, "error": format!("{e}") })),
            )
        }
    }
}

// ---------------------------------------------------------------------------
// GET /export?session_id=...&format=txt|md|json
// ---------------------------------------------------------------------------

/// Query parameters for `GET /export`.
#[derive(Debug, Deserialize)]
struct ExportParams {
    session_id: String,
    /// One of `txt`, `md`, `markdown`, `json`. Defaults to `txt`.
    #[serde(default)]
    format: Option<String>,
}

/// Render the session transcript in the requested format and return it as a
/// downloadable file. The browser's "Save As" dialog appears because we set
/// `Content-Disposition: attachment` with a sensible filename derived from the
/// session id.
///
/// Tries, in order:
/// 1. The persistence file on disk (`<base>/<session>/session.json`) — works
///    even after a sidecar restart when the session is no longer in the
///    in-memory `HashMap`.
/// 2. The live in-memory session entry, if the sidecar is still running it.
/// 3. 404 if neither is available.
async fn export_handler(
    State(state): State<AppState>,
    axum::extract::Query(params): axum::extract::Query<ExportParams>,
) -> impl IntoResponse {
    use axum::http::HeaderMap;

    let (content_type, ext, format) = match params.format.as_deref() {
        Some("md") | Some("markdown") => {
            ("text/markdown; charset=utf-8", "md", ExportFormat::Markdown)
        }
        Some("json") => (
            "application/json; charset=utf-8",
            "json",
            ExportFormat::Json,
        ),
        // Default — and explicit "txt" / "text" / "plain" all map to plain text.
        _ => ("text/plain; charset=utf-8", "txt", ExportFormat::PlainText),
    };

    let opts = ExportOptions {
        format,
        ..ExportOptions::default()
    };

    // 1. Try the persistence file first. This is what makes the export work
    //    across sidecar restarts.
    let state_path = state
        .config
        .base_sessions_dir
        .join(&params.session_id)
        .join("session.json");
    if state_path.exists() {
        match std::fs::read_to_string(&state_path) {
            Ok(json) => match serde_json::from_str::<ConversationState>(&json) {
                Ok(loaded) => {
                    let view = ConversationView {
                        conversation_id: &params.session_id,
                        steps: &loaded.steps,
                        turn_start_indices: &loaded.turn_start_indices,
                        user_prompts: &loaded.user_prompts,
                        cumulative_usage: &loaded.cumulative_usage,
                    };
                    let body = render_conversation(view, &opts);
                    return build_response(
                        StatusCode::OK,
                        content_type,
                        ext,
                        &params.session_id,
                        body,
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        "Session {}: persistence file at {:?} is malformed: {e}",
                        params.session_id,
                        state_path
                    );
                }
            },
            Err(e) => {
                tracing::warn!(
                    "Session {}: could not read persistence file {:?}: {e}",
                    params.session_id,
                    state_path
                );
            }
        }
    }

    // 2. Fall back to the live in-memory session.
    let sessions = state.sessions.lock().await;
    let Some(entry_arc) = sessions.get(&params.session_id).cloned() else {
        let mut err_headers = HeaderMap::new();
        err_headers.insert(
            axum::http::header::CONTENT_TYPE,
            "text/plain; charset=utf-8".parse().unwrap(),
        );
        err_headers.insert(
            axum::http::header::CONTENT_DISPOSITION,
            "inline; filename=\"error.txt\"".parse().unwrap(),
        );
        return (
            StatusCode::NOT_FOUND,
            err_headers,
            format!("Session '{}' not found.\n", params.session_id),
        );
    };
    drop(sessions);

    let session = entry_arc.lock().await;
    let body = session.conversation.export_text_with_options(opts).await;
    drop(session);

    build_response(StatusCode::OK, content_type, ext, &params.session_id, body)
}

/// Build the success response with `Content-Type` and
/// `Content-Disposition: attachment` headers so the browser triggers a
/// download.
fn build_response(
    status: StatusCode,
    content_type: &'static str,
    ext: &'static str,
    session_id: &str,
    body: String,
) -> (StatusCode, axum::http::HeaderMap, String) {
    use axum::http::HeaderMap;
    let filename = format!("antigravity-session-{session_id}.{ext}");
    let disposition = format!("attachment; filename=\"{filename}\"");
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        content_type.parse().unwrap(),
    );
    headers.insert(
        axum::http::header::CONTENT_DISPOSITION,
        disposition.parse().unwrap(),
    );
    (status, headers, body)
}

// ---------------------------------------------------------------------------
// POST /answer
// ---------------------------------------------------------------------------

async fn answer_handler(
    State(state): State<AppState>,
    Json(req): Json<AnswerRequest>,
) -> impl IntoResponse {
    let sessions = state.sessions.lock().await;
    let Some(entry_arc) = sessions.get(&req.session_id).cloned() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": "Session not found" })),
        );
    };
    drop(sessions);
    let session = entry_arc.lock().await;
    let sender = {
        let mut pq = session.pending_question.lock().await;
        pq.take()
    };

    if let Some(tx) = sender {
        let result = QuestionHookResult {
            responses: req.responses,
            cancelled: req.cancelled,
        };
        let _ = tx.send(result);
        return (StatusCode::OK, Json(serde_json::json!({ "ok": true })));
    }

    // Fallback: direct connection call
    let result = QuestionHookResult {
        responses: req.responses,
        cancelled: req.cancelled,
    };
    match session
        .conversation
        .connection()
        .send_question_response(&req.trajectory_id, req.step_index, result)
        .await
    {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({ "ok": true }))),
        Err(e) => {
            tracing::error!("Answer error: {e:?}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "ok": false, "error": format!("{e}") })),
            )
        }
    }
}

// ---------------------------------------------------------------------------
// POST /confirm
// ---------------------------------------------------------------------------

async fn confirm_handler(
    State(state): State<AppState>,
    Json(req): Json<ConfirmRequest>,
) -> impl IntoResponse {
    let sessions = state.sessions.lock().await;
    let Some(entry_arc) = sessions.get(&req.session_id).cloned() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": "Session not found" })),
        );
    };
    drop(sessions);

    // If user chose "Allow for Session", add tool to auto_allowed so future calls skip the dialog.
    if req.accepted && req.allow_for_session {
        if let Some(ref name) = req.tool_name {
            let session = entry_arc.lock().await;
            session.auto_allowed.write().await.insert(name.clone());
            tracing::info!(
                "Session {}: auto-allowing tool '{name}' for session",
                req.session_id
            );
        }
    }

    // Take the oneshot TX that the stream handler stored from the ConfirmHookRequest.
    // Sending on it unblocks ConfirmHook::pre_tool_call which then returns allow/deny to harness.
    let sender = {
        let session = entry_arc.lock().await;
        let mut crt = session.confirm_result_tx.lock().await;
        crt.take()
    };

    if let Some(tx) = sender {
        let _ = tx.send(req.accepted);
        tracing::info!(
            "Session {}: user {} tool '{}'",
            req.session_id,
            if req.accepted { "approved" } else { "denied" },
            req.tool_name.as_deref().unwrap_or("?"),
        );
        return (StatusCode::OK, Json(serde_json::json!({ "ok": true })));
    }

    // Fallback: if no oneshot TX (e.g. non-WRITE_TOOLS that bypass the hook),
    // send directly via the connection API.
    let result = {
        let session = entry_arc.lock().await;
        session
            .conversation
            .connection()
            .send_tool_confirmation(&req.trajectory_id, req.step_index, req.accepted)
            .await
    };
    match result {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({ "ok": true }))),
        Err(e) => {
            tracing::error!("Confirm error: {e:?}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "ok": false, "error": format!("{e}") })),
            )
        }
    }
}

// ---------------------------------------------------------------------------
// POST /workspace — set or change a session's workspace folder
// ---------------------------------------------------------------------------

async fn set_workspace_handler(
    State(state): State<AppState>,
    Json(req): Json<SetWorkspaceRequest>,
) -> impl IntoResponse {
    let path = std::path::Path::new(&req.path);
    if !path.is_dir() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "ok": false,
                "error": format!("Directory not found: {}", req.path),
            })),
        );
    }

    let entry = match get_or_create_session(&state, &req.session_id).await {
        Ok(entry) => entry,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "ok": false, "error": error.to_string() })),
            );
        }
    };
    let session = entry.lock().await;
    let mut workspace = session.workspace.write().await;
    let result = match req.action.as_str() {
        "add" => workspace.add_and_activate(path).map(|_| ()),
        "activate" => workspace.activate(path).map(|_| ()),
        "remove" => workspace.remove(path),
        action => Err(format!("unsupported workspace action: {action}")),
    };
    match result {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "workspace": workspace.active_cwd,
                "roots": workspace.roots,
                "active_cwd": workspace.active_cwd,
                "scratch_root": workspace.scratch_root,
            })),
        ),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "error": error})),
        ),
    }
}

// ---------------------------------------------------------------------------
// GET /workspace — get current workspace for a session
// ---------------------------------------------------------------------------

async fn get_workspace_handler(
    State(state): State<AppState>,
    axum::extract::Query(params): axum::extract::Query<GetWorkspaceParams>,
) -> impl IntoResponse {
    let sessions = state.sessions.lock().await;
    if let Some(entry_arc) = sessions.get(&params.session_id).cloned() {
        drop(sessions);
        let session = entry_arc.lock().await;
        let workspace = session.workspace.read().await;
        (
            StatusCode::OK,
            Json(serde_json::json!({
                "workspace": workspace.active_cwd,
                "roots": workspace.roots,
                "active_cwd": workspace.active_cwd,
                "scratch_root": workspace.scratch_root,
            })),
        )
    } else {
        let workspace =
            WorkspaceState::with_initial_root(state.config.initial_workspace.as_deref())
                .unwrap_or_default();
        (
            StatusCode::OK,
            Json(serde_json::json!({
                "workspace": workspace.active_cwd,
                "roots": workspace.roots,
                "active_cwd": workspace.active_cwd,
                "scratch_root": workspace.scratch_root,
                "default": true,
            })),
        )
    }
}

// ---------------------------------------------------------------------------
// GET /health
// ---------------------------------------------------------------------------

async fn health_handler(State(state): State<AppState>) -> impl IntoResponse {
    let tmp = state
        .config
        .tmp_service
        .as_ref()
        .map(|service| {
            serde_json::json!({
                "enabled": true,
                "binary": service.binary_path(),
                "binary_version": state.config.tmp_binary_version,
                "config_file": service.config_path(),
                "config_dir": service.config_path().and_then(Path::parent),
                "schema_count": service.schema_count(),
                "registered_tools": [
                    "tmp_list_schemas",
                    "tmp_resolve",
                    "tmp_run",
                    "tmp_generate_schema",
                ],
                "source_version": env!("CARGO_PKG_VERSION"),
            })
        })
        .unwrap_or_else(|| {
            serde_json::json!({
                "enabled": false,
                "registered_tools": [],
                "source_version": env!("CARGO_PKG_VERSION"),
            })
        });
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "status": "ok",
            "version": env!("CARGO_PKG_VERSION"),
            "thinking_level": state.config.thinking_level,
            "tmp": tmp,
        })),
    )
}

// ---------------------------------------------------------------------------
// main
// ---------------------------------------------------------------------------

#[tokio::main]
async fn main() {
    // 1. Load .env for GEMINI_API_KEY
    dotenvy::dotenv().ok();

    // 2. Initialize tracing
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    // 3. Read config from environment
    let port: u16 = std::env::var("AGENT_SERVER_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);

    let home_dir = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| "/tmp".to_string());

    let app_data_dir = std::env::var("ANTIGRAVITY_APP_DATA_DIR")
        .unwrap_or_else(|_| format!("{home_dir}/.gemini/antigravity"));

    let base_sessions_dir = std::path::PathBuf::from(&app_data_dir).join("sessions");
    if let Err(e) = std::fs::create_dir_all(&base_sessions_dir) {
        tracing::warn!("Could not create sessions dir {base_sessions_dir:?}: {e}");
    }
    tracing::info!("Sessions base dir (in app_data): {base_sessions_dir:?}");

    let initial_workspace = std::env::var("WORKSPACE_ROOT").ok();
    if let Some(ref workspace) = initial_workspace {
        tracing::info!("Initial workspace root (WORKSPACE_ROOT): {workspace}");
    } else {
        tracing::info!("No WORKSPACE_ROOT set; sessions start with zero workspace roots");
    }

    let thinking_level = match std::env::var("AGENT_THINKING_LEVEL")
        .unwrap_or_else(|_| "low".to_string())
        .to_ascii_lowercase()
        .as_str()
    {
        "minimal" => ThinkingLevel::Minimal,
        "medium" => ThinkingLevel::Medium,
        "high" => ThinkingLevel::High,
        _ => ThinkingLevel::Low,
    };
    let tmp_enabled = std::env::var("TMP_NATIVE")
        .map(|value| value != "0" && !value.eq_ignore_ascii_case("false"))
        .unwrap_or(false);
    let tmp_binary = std::env::var("TMP_BIN").unwrap_or_else(|_| "tmp".to_string());
    let tmp_config_path = std::env::var("TMP_CONFIG_DIR")
        .ok()
        .map(|directory| PathBuf::from(directory).join("config.toml"));
    let tmp_service =
        tmp_enabled.then(|| TmpService::new(tmp_config_path.clone(), PathBuf::from(&tmp_binary)));
    let tmp_binary_version = tmp_service.as_ref().and_then(|service| {
        std::process::Command::new(service.binary_path())
            .arg("--version")
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
    });
    if let Some(service) = &tmp_service {
        tracing::info!(
            "TMP direct router enabled: binary={}, config={:?}, schemas={}",
            service.binary_path().display(),
            service.config_path(),
            service.schema_count()
        );
    }

    let config = Arc::new(ServerConfig {
        harness_path: std::env::var("ANTIGRAVITY_HARNESS_PATH").ok(),
        api_key: std::env::var("GEMINI_API_KEY").ok(),
        model: std::env::var("GEMINI_MODEL").unwrap_or_else(|_| "gemini-3.5-flash".to_string()),
        app_data_dir,
        base_sessions_dir: base_sessions_dir.clone(),
        initial_workspace,
        scratch_base: PathBuf::from(&home_dir)
            .join(".gemini")
            .join("antigravity")
            .join("scratch"),
        thinking_level,
        tmp_service,
        tmp_binary_version,
    });

    let app_state = AppState {
        sessions: Arc::new(Mutex::new(HashMap::new())),
        config,
    };

    // 4. Build Axum router with CORS
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    let app = Router::new()
        .route("/chat/stream", get(chat_stream_handler))
        .route("/halt", post(halt_handler))
        .route("/answer", post(answer_handler))
        .route("/confirm", post(confirm_handler))
        .route(
            "/workspace",
            get(get_workspace_handler).post(set_workspace_handler),
        )
        .route("/resolve/folder", get(resolve_folder_handler))
        .route("/media", get(media_handler))
        .route("/health", get(health_handler))
        .route("/export", get(export_handler))
        .layer(cors)
        .with_state(app_state.clone());

    // 5. Serve
    let addr = format!("127.0.0.1:{port}");
    tracing::info!("Agent sidecar listening on http://{}", &addr);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .expect("Failed to bind");
    let server = axum::serve(listener, app.into_make_service());

    // Shutdown hook: disconnect all sessions and clean up temp dirs
    let cleanup_sessions_dir = base_sessions_dir;
    let cleanup_state = app_state;
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut sigterm = signal(SignalKind::terminate()).expect("sigterm handler");
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = sigterm.recv() => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        tracing::info!("Shutdown — disconnecting all sessions...");
        let sessions = cleanup_state.sessions.lock().await;
        for (id, entry_arc) in sessions.iter() {
            let session = entry_arc.lock().await;
            let _ = session.conversation.connection().disconnect().await;
            tracing::info!("  Disconnected session {id}");
        }
        drop(sessions);
        if let Err(e) = std::fs::remove_dir_all(&cleanup_sessions_dir) {
            tracing::warn!("Could not remove sessions dir {cleanup_sessions_dir:?}: {e}");
        }
        std::process::exit(0);
    });

    server.await.expect("Server error");
}
