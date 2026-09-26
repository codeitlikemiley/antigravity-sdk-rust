//! Native Tool Mapping Protocol (TMP) tools backed by `tmp-core` and the TMP CLI.

use antigravity_sdk_rust::tools::Tool;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

const LIST_SCHEMAS_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "tool": { "type": "string", "description": "Optional exact tool-name filter." }
  }
}"#;

const RESOLVE_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "query": { "type": "string", "description": "Natural-language dev intent, e.g. 'checkout branch feature/demo'." },
    "tool":  { "type": "string", "description": "Optional schema filter, e.g. 'git'." }
  },
  "required": ["query"]
}"#;

const RUN_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "file":    { "type": "string", "description": "Optional TMP workflow file. Omit to run the last resolved command." },
    "dry_run": { "type": "boolean", "default": false }
  }
}"#;

const GENERATE_SCHEMA: &str = r#"{
  "type": "object",
    "properties": {
        "tool":    { "type": "string", "description": "CLI executable name to inspect and generate a TMP schema for." },
        "dry_run": { "type": "boolean", "default": false, "description": "Generate and validate without writing the schema." },
        "model":   { "type": "string", "description": "Optional model override for TMP's schema-generation agent." },
        "coverage": {
          "type": "string",
          "enum": ["core", "selected", "exhaustive"],
          "description": "Schema coverage selected by the user."
        },
        "subcommands": {
          "type": "array",
          "items": { "type": "string" },
          "description": "Subcommands to inspect when coverage is selected."
        }
  },
  "required": ["tool"]
}"#;

pub struct TmpListSchemasTool {
    config_path: Option<PathBuf>,
}

impl TmpListSchemasTool {
    pub fn new(config_path: Option<PathBuf>) -> Self {
        Self { config_path }
    }
}

impl Tool for TmpListSchemasTool {
    fn name(&self) -> &str {
        "tmp_list_schemas"
    }

    fn description(&self) -> &str {
        "List installed TMP schemas, including operation counts and dynamic data resolvers."
    }

    fn parameters_json_schema(&self) -> &str {
        LIST_SCHEMAS_SCHEMA
    }

    async fn call(&self, args: Value) -> Result<Value, anyhow::Error> {
        let tool_filter = args.get("tool").and_then(Value::as_str);
        let schemas = tmp_core::resolve::load_all_schemas(self.config_path.as_deref())
            .map_err(|e| anyhow::anyhow!("tmp schema listing failed: {e}"))?;

        let schemas = schemas
            .iter()
            .filter(|schema| match tool_filter {
                Some(tool) => schema.meta.tool == tool,
                None => true,
            })
            .map(schema_summary)
            .collect::<Vec<_>>();

        Ok(json!({ "schemas": schemas }))
    }
}

/// Resolve a natural-language intent to a verified command.
pub struct TmpResolveTool {
    cwd: PathBuf,
    config_path: Option<PathBuf>,
}

impl TmpResolveTool {
    pub fn new(cwd: impl Into<PathBuf>, config_path: Option<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            config_path,
        }
    }
}

impl Tool for TmpResolveTool {
    fn name(&self) -> &str {
        "tmp_resolve"
    }

    fn description(&self) -> &str {
        "Resolve a natural-language dev intent into a schema-verified CLI command. Returns \
         dynamic resolver evidence so callers can verify values came from the active workspace. \
         Fails closed when no operation matches."
    }

    fn parameters_json_schema(&self) -> &str {
        RESOLVE_SCHEMA
    }

    async fn call(&self, args: Value) -> Result<Value, anyhow::Error> {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("missing required `query`"))?;
        let tool_filter = args.get("tool").and_then(Value::as_str);

        let ctx = tmp_core::context::Context::detect(&self.cwd, None, None);
        let attempt = tmp_core::resolve::resolve_interactive(
            query,
            &ctx,
            tool_filter,
            self.config_path.as_deref(),
        )
        .map_err(|e| anyhow::anyhow!("tmp resolve failed: {e:?}"))?;

        let resolved = match attempt {
            tmp_core::resolve::ResolveAttempt::Ready { result } => result,
            needs_input @ tmp_core::resolve::ResolveAttempt::NeedsInput { .. } => {
                return Ok(serde_json::to_value(needs_input)?);
            }
        };

        let project_root = ctx
            .project_root
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| self.cwd.clone());
        let tmp_dir = project_root.join(".tmp");
        fs::create_dir_all(&tmp_dir)
            .map_err(|e| anyhow::anyhow!("failed to create {}: {e}", tmp_dir.display()))?;
        let json_str = serde_json::to_string_pretty(&resolved)?;
        fs::write(tmp_dir.join("last_command.json"), json_str)
            .map_err(|e| anyhow::anyhow!("failed to write last_command.json: {e}"))?;

        let data_sources =
            resolution_data_sources(&tmp_dir.join("last_operation.json"), &ctx, &resolved)?;

        Ok(json!({
            "status": resolved.status,
            "command": resolved.command,
            "tool": resolved.tool,
            "operation_id": resolved.operation_id,
            "explanation": resolved.explanation,
            "confidence": resolved.confidence,
            "parameters_filled": resolved.parameters_filled,
            "data_sources": data_sources,
        }))
    }
}

/// Execute the resolved command through TMP's output-shaping path.
pub struct TmpRunTool {
    cwd: PathBuf,
}

impl TmpRunTool {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self { cwd: cwd.into() }
    }
}

impl Tool for TmpRunTool {
    fn name(&self) -> &str {
        "tmp_run"
    }

    fn description(&self) -> &str {
        "Execute the last TMP-resolved command (or a named workflow file). Nonzero command exits \
         are returned as tool errors. This action requires user confirmation."
    }

    fn parameters_json_schema(&self) -> &str {
        RUN_SCHEMA
    }

    async fn call(&self, args: Value) -> Result<Value, anyhow::Error> {
        let file = args.get("file").and_then(Value::as_str);
        let dry_run = args
            .get("dry_run")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let cwd = self.cwd.to_string_lossy();

        let result = tmp_core::run::run(file, dry_run, &cwd)
            .map_err(|e| anyhow::anyhow!("tmp run failed: {e}"))?;
        let exit_code = result.status.code();

        if !result.status.success() {
            return Err(anyhow::anyhow!(
                "TMP command `{}` failed with exit code {} in {}",
                result.command,
                exit_code
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "terminated by signal".to_string()),
                result.working_dir.display()
            ));
        }

        Ok(json!({
            "command": result.command,
            "working_dir": result.working_dir,
            "exit_code": exit_code,
            "success": true,
            "dry_run": dry_run,
            "output": result.output,
        }))
    }
}

/// Generate and inspect a TMP schema using TMP's agentic CLI flow.
pub struct TmpGenerateSchemaTool {
    cwd: PathBuf,
    config_path: Option<PathBuf>,
    tmp_bin: PathBuf,
}

impl TmpGenerateSchemaTool {
    pub fn new(
        cwd: impl Into<PathBuf>,
        config_path: Option<PathBuf>,
        tmp_bin: impl Into<PathBuf>,
    ) -> Self {
        Self {
            cwd: cwd.into(),
            config_path,
            tmp_bin: tmp_bin.into(),
        }
    }
}

impl Tool for TmpGenerateSchemaTool {
    fn name(&self) -> &str {
        "tmp_generate_schema"
    }

    fn description(&self) -> &str {
        "Generate a TMP schema for a CLI executable using `tmp agent generate`. The generated \
         schema is parsed and returned with operation and dynamic-resolver details. This action \
         writes to TMP_CONFIG_DIR and requires user confirmation."
    }

    fn parameters_json_schema(&self) -> &str {
        GENERATE_SCHEMA
    }

    async fn call(&self, args: Value) -> Result<Value, anyhow::Error> {
        let tool = args
            .get("tool")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|tool| !tool.is_empty())
            .ok_or_else(|| anyhow::anyhow!("missing required `tool`"))?;
        let dry_run = args
            .get("dry_run")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let mut command = tokio::process::Command::new(&self.tmp_bin);
        command
            .args([
                "agent",
                "generate",
                tool,
                "--schema-format",
                "tmp-native",
                "--output",
                "tmp-config",
                "--json-events",
            ])
            .current_dir(&self.cwd)
            .kill_on_drop(true);

        if dry_run {
            command.arg("--dry-run");
        }
        if let Some(model) = args.get("model").and_then(Value::as_str) {
            command.args(["--model", model]);
        }
        if let Some(coverage) = args.get("coverage").and_then(Value::as_str) {
            command.args(["--coverage", coverage]);
        }
        if let Some(subcommands) = args.get("subcommands").and_then(Value::as_array) {
            let subcommands = subcommands
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|subcommand| !subcommand.is_empty())
                .collect::<Vec<_>>();
            if !subcommands.is_empty() {
                command.args(["--subcommands", &subcommands.join(",")]);
            }
        }
        if let Some(config_dir) = self.config_path.as_deref().and_then(Path::parent) {
            command.env("TMP_CONFIG_DIR", config_dir);
        }

        let output = command.output().await.map_err(|e| {
            anyhow::anyhow!(
                "failed to execute TMP binary `{}`: {e}",
                self.tmp_bin.display()
            )
        })?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let events = parse_generate_events(&stdout);

        if let Some(questions) = events.questions {
            return Ok(json!({
                "status": "needs_input",
                "tool": tool,
                "questions": questions,
                "message": "TMP needs clarification. Ask the user, then retry `/tmp <tool>` after the request is clarified.",
            }));
        }

        if !output.status.success() {
            let detail = events
                .message
                .as_deref()
                .filter(|message| !message.is_empty())
                .unwrap_or_else(|| stderr.trim());
            return Err(anyhow::anyhow!(
                "TMP schema generation for `{tool}` failed with exit code {}: {}",
                output
                    .status
                    .code()
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "terminated by signal".to_string()),
                truncate(detail, 4000)
            ));
        }

        let schema = match events.schema_path {
            Some(path) => Some(inspect_schema_file(&path)?),
            None if dry_run => None,
            None => {
                return Err(anyhow::anyhow!(
                    "TMP reported success for `{tool}` but emitted no schema_written event"
                ))
            }
        };

        Ok(json!({
            "status": "success",
            "tool": tool,
            "dry_run": dry_run,
            "schema": schema,
        }))
    }
}

#[derive(Default)]
struct GenerateEvents {
    schema_path: Option<PathBuf>,
    questions: Option<Value>,
    message: Option<String>,
}

fn parse_generate_events(stdout: &str) -> GenerateEvents {
    let mut events = GenerateEvents::default();

    for value in stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        match value.get("event").and_then(Value::as_str) {
            Some("schema_written") => {
                events.schema_path = value.get("path").and_then(Value::as_str).map(PathBuf::from);
            }
            Some("needs_input") => {
                events.questions = value.get("questions").cloned();
            }
            Some("done") if value.get("status").and_then(Value::as_str) == Some("error") => {
                events.message = value
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            _ => {}
        }
    }

    events
}

fn inspect_schema_file(path: &Path) -> Result<Value, anyhow::Error> {
    let contents = fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("failed to read generated schema {}: {e}", path.display()))?;
    let schema = tmp_core::schema::Schema::from_json(&contents)
        .map_err(|e| anyhow::anyhow!("generated schema {} is invalid: {e}", path.display()))?;

    Ok(json!({
        "path": path,
        "summary": schema_summary(&schema),
    }))
}

fn schema_summary(schema: &tmp_core::schema::Schema) -> Value {
    let mut resolvers = BTreeSet::new();
    let mut dynamic_parameters = Vec::new();
    let mut parameter_count = 0usize;
    let mut alias_count = 0usize;

    for operation in &schema.operations {
        for parameter in &operation.parameters {
            parameter_count += 1;
            alias_count += parameter.aliases.len();
            let Some(data_source) = &parameter.data_source else {
                continue;
            };
            if let Some(resolver) = &data_source.resolver {
                resolvers.insert(resolver.clone());
            }
            dynamic_parameters.push(json!({
                "operation": operation.id.0,
                "template": operation.invocation.template,
                "parameter": parameter.name,
                "resolver": data_source.resolver,
                "command": data_source.command,
                "parse": data_source.parse,
            }));
        }
    }

    json!({
        "tool": schema.meta.tool,
        "version": schema.meta.version,
        "verified": schema.meta.verified,
        "coverage": schema.meta.coverage,
        "operation_count": schema.operations.len(),
        "parameter_count": parameter_count,
        "alias_count": alias_count,
        "dynamic_parameter_count": dynamic_parameters.len(),
        "resolvers": resolvers,
        "dynamic_parameters": dynamic_parameters,
    })
}

fn resolution_data_sources(
    operation_path: &Path,
    context: &tmp_core::context::Context,
    resolved: &tmp_core::resolve::ResolveResult,
) -> Result<Vec<Value>, anyhow::Error> {
    let contents = fs::read_to_string(operation_path).map_err(|e| {
        anyhow::anyhow!(
            "resolved operation state missing at {}: {e}",
            operation_path.display()
        )
    })?;
    let operation: tmp_core::schema::Operation = serde_json::from_str(&contents)
        .map_err(|e| anyhow::anyhow!("invalid resolved operation state: {e}"))?;
    let mut evidence = Vec::new();

    for parameter in &operation.parameters {
        let Some(data_source) = &parameter.data_source else {
            continue;
        };
        let matched_value = resolved
            .parameters_filled
            .iter()
            .find(|filled| filled.name == parameter.name)
            .map(|filled| filled.value.clone());

        match tmp_core::resolver::DataResolver::resolve(data_source, context) {
            Ok(mut candidates) => {
                let candidate_count = candidates.len();
                candidates.truncate(50);
                evidence.push(json!({
                    "parameter": parameter.name,
                    "resolver": data_source.resolver,
                    "command": data_source.command,
                    "candidate_count": candidate_count,
                    "candidates": candidates,
                    "matched_value": matched_value,
                }));
            }
            Err(error) => {
                evidence.push(json!({
                    "parameter": parameter.name,
                    "resolver": data_source.resolver,
                    "command": data_source.command,
                    "error": error,
                    "matched_value": matched_value,
                }));
            }
        }
    }

    Ok(evidence)
}

fn truncate(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use tempfile::tempdir;

    const GIT_SCHEMA: &str = r#"{
      "meta": {
        "tool": "git",
        "version": 1,
        "author": "agent_server fixture",
        "verified": true,
        "requires_binary": "git",
        "keywords": ["git", "branch"]
      },
      "operations": [{
        "id": "git.checkout",
        "surface": "cli",
        "intent": ["checkout branch", "switch branch", "change current branch"],
        "description": "Switch to an existing branch",
        "invocation": { "template": "git checkout {branch_name}" },
        "parameters": [{
          "name": "branch_name",
          "description": "Existing local Git branch",
          "required": true,
          "type": "Enum",
          "resolver": "git:branches"
        }],
        "effect": "local-write",
        "risk": "medium",
        "approval": "required",
        "output_policy": { "mode": "raw" },
        "evidence": [],
        "verified": true
      }]
    }"#;

    fn setup_git_fixture() -> (tempfile::TempDir, PathBuf) {
        let dir = tempdir().expect("tempdir");
        let config_dir = dir.path().join("config");
        fs::create_dir_all(config_dir.join("schemas")).expect("schemas dir");
        fs::write(config_dir.join("schemas/git.json"), GIT_SCHEMA).expect("git schema");

        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).expect("repo dir");
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "tmp@example.test"][..],
            &["config", "user.name", "TMP Fixture"][..],
            &["commit", "--allow-empty", "-qm", "fixture"][..],
            &["branch", "feature/tmp-verification"][..],
        ] {
            let status = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .expect("git command");
            assert!(status.success(), "git {args:?} failed");
        }

        (dir, repo)
    }

    #[tokio::test]
    async fn resolve_uses_git_branches_resolver_from_workspace() {
        let (dir, repo) = setup_git_fixture();
        let config_path = dir.path().join("config/config.toml");
        let resolve = TmpResolveTool::new(repo, Some(config_path));

        let output = resolve
            .call(json!({
                "query": "checkout branch feature/tmp-verification",
                "tool": "git"
            }))
            .await
            .expect("resolve should succeed");

        assert_eq!(
            output["data_sources"][0],
            json!({
                "parameter": "branch_name",
                "resolver": "git:branches",
                "command": null,
                "candidate_count": 2,
                "candidates": ["feature/tmp-verification", "main"],
                "matched_value": "feature/tmp-verification",
            })
        );
    }

    #[tokio::test]
    async fn resolve_then_run_dry_run_uses_last_command_handoff() {
        let (dir, repo) = setup_git_fixture();
        let config_path = dir.path().join("config/config.toml");
        let resolve = TmpResolveTool::new(&repo, Some(config_path));
        let resolved = resolve
            .call(json!({
                "query": "checkout branch feature/tmp-verification",
                "tool": "git"
            }))
            .await
            .expect("resolve should succeed");

        let run = TmpRunTool::new(repo);
        let ran = run
            .call(json!({ "dry_run": true }))
            .await
            .expect("dry run should succeed");

        assert_eq!(ran["command"], resolved["command"]);
    }

    #[tokio::test]
    async fn resolve_returns_choices_for_missing_and_fuzzy_branch_values() {
        let (dir, repo) = setup_git_fixture();
        let status = Command::new("git")
            .args(["branch", "attempt1"])
            .current_dir(&repo)
            .status()
            .expect("create branch");
        assert!(status.success());

        let config_path = dir.path().join("config/config.toml");
        let resolve = TmpResolveTool::new(repo, Some(config_path));

        let missing = resolve
            .call(json!({ "query": "git checkout", "tool": "git" }))
            .await
            .expect("missing branch should return a question");
        assert_eq!(missing["status"], "needs_input");
        assert_eq!(missing["questions"][0]["parameter"], "branch_name");

        let fuzzy = resolve
            .call(json!({ "query": "git checkout attempt", "tool": "git" }))
            .await
            .expect("fuzzy branch should return a question");
        assert_eq!(fuzzy["status"], "needs_input");
        assert_eq!(fuzzy["questions"][0]["provided"], "attempt");
        assert_eq!(fuzzy["questions"][0]["candidates"][0]["value"], "attempt1");
    }

    #[tokio::test]
    async fn run_returns_error_for_nonzero_command_exit() {
        let dir = tempdir().expect("tempdir");
        let tmp_dir = dir.path().join(".tmp");
        fs::create_dir_all(&tmp_dir).expect("tmp dir");
        fs::write(
            tmp_dir.join("last_command.json"),
            r#"{"command":"exit 23"}"#,
        )
        .expect("last command");

        let error = TmpRunTool::new(dir.path())
            .call(json!({}))
            .await
            .expect_err("nonzero command must fail the tool");

        assert!(error.to_string().contains("exit code 23"));
    }

    #[tokio::test]
    async fn run_returns_shaped_command_output() {
        let dir = tempdir().expect("tempdir");
        let tmp_dir = dir.path().join(".tmp");
        fs::create_dir_all(&tmp_dir).expect("tmp dir");
        fs::write(
            tmp_dir.join("last_command.json"),
            r#"{"command":"printf 'alpha\nbeta\n'"}"#,
        )
        .expect("last command");
        fs::write(
            tmp_dir.join("last_operation.json"),
            r#"{
              "id": "test.list",
              "surface": "cli",
              "intent": ["list test values"],
              "description": "List test values",
              "invocation": { "template": "printf 'alpha\nbeta\n'" },
              "parameters": [],
              "effect": "read-only",
              "risk": "low",
              "approval": "not_required",
              "output_policy": { "mode": "raw" },
              "evidence": [],
              "verified": true
            }"#,
        )
        .expect("last operation");

        let output = TmpRunTool::new(dir.path())
            .call(json!({}))
            .await
            .expect("command should succeed");

        assert_eq!(output["output"]["summary"]["text"], "alpha\nbeta\n");
        assert_eq!(output["output"]["success"], true);
    }

    #[tokio::test]
    async fn unmatchable_intent_fails_closed() {
        let (dir, repo) = setup_git_fixture();
        let config_path = dir.path().join("config/config.toml");
        let error = TmpResolveTool::new(repo, Some(config_path))
            .call(json!({
                "query": "do the flim flam",
                "tool": "no_such_schema"
            }))
            .await
            .expect_err("unknown schema must fail closed");

        assert!(error.to_string().contains("tmp resolve failed"));
    }

    #[test]
    fn generate_event_parser_extracts_schema_path_and_error() {
        let events = parse_generate_events(
            "{\"event\":\"schema_written\",\"path\":\"/tmp/schemas/demo.json\"}\n\
             {\"event\":\"done\",\"status\":\"error\",\"message\":\"invalid schema\"}\n",
        );

        assert_eq!(
            events.schema_path,
            Some(PathBuf::from("/tmp/schemas/demo.json"))
        );
        assert_eq!(events.message.as_deref(), Some("invalid schema"));
    }

    #[tokio::test]
    async fn missing_query_is_rejected() {
        let dir = tempdir().expect("tempdir");
        let error = TmpResolveTool::new(dir.path(), None)
            .call(json!({}))
            .await
            .expect_err("missing query must fail");

        assert!(error.to_string().contains("missing required `query`"));
    }
}
