//! Deterministic Tool Mapping Protocol services used by the sidecar router.

use antigravity_sdk_rust::tools::Tool;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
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
    "query": { "type": "string" },
    "tool": { "type": "string" },
    "cwd": { "type": "string", "description": "Registered workspace root used by dynamic resolvers." }
  },
  "required": ["query", "cwd"]
}"#;

const RUN_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "command": { "type": "string" },
    "operation_id": { "type": "string" },
    "cwd": { "type": "string" },
    "dry_run": { "type": "boolean", "default": false }
  },
  "required": ["command", "operation_id", "cwd"]
}"#;

const GENERATE_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "tool": { "type": "string" },
    "cwd": { "type": "string" },
    "dry_run": { "type": "boolean", "default": false },
    "model": { "type": "string" },
    "coverage": { "type": "string", "enum": ["core", "selected", "exhaustive"] },
    "subcommands": { "type": "array", "items": { "type": "string" } }
  },
  "required": ["tool", "cwd"]
}"#;

#[derive(Clone)]
pub struct TmpService {
    config_path: Option<PathBuf>,
    tmp_bin: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedInvocation {
    pub command: String,
    pub cwd: String,
    pub tool: String,
    pub operation_id: String,
    pub explanation: String,
    pub effect: tmp_core::schema::Effect,
    pub risk: tmp_core::schema::Risk,
    pub approval: tmp_core::schema::Approval,
    pub verified: bool,
    pub resolver_traces: Vec<tmp_core::resolver::ResolverTrace>,
}

#[derive(Debug, Clone, Default)]
pub struct GenerateRequest {
    pub tool: String,
    pub cwd: PathBuf,
    pub dry_run: bool,
    pub model: Option<String>,
    pub coverage: Option<String>,
    pub subcommands: Vec<String>,
}

impl TmpService {
    pub fn new(config_path: Option<PathBuf>, tmp_bin: PathBuf) -> Self {
        Self {
            config_path,
            tmp_bin,
        }
    }

    pub fn config_path(&self) -> Option<&Path> {
        self.config_path.as_deref()
    }

    pub fn binary_path(&self) -> &Path {
        &self.tmp_bin
    }

    pub fn list_schemas(&self, tool_filter: Option<&str>) -> Result<Vec<Value>, anyhow::Error> {
        let schemas = tmp_core::resolve::load_all_schemas(self.config_path.as_deref())
            .map_err(|error| anyhow::anyhow!("tmp schema listing failed: {error}"))?;
        Ok(schemas
            .iter()
            .filter(|schema| tool_filter.is_none_or(|tool| schema.meta.tool == tool))
            .map(schema_summary)
            .collect())
    }

    pub fn schema_count(&self) -> usize {
        tmp_core::resolve::load_all_schemas(self.config_path.as_deref())
            .map(|schemas| schemas.len())
            .unwrap_or_default()
    }

    pub fn resolve(
        &self,
        query: &str,
        tool_filter: Option<&str>,
        cwd: &Path,
    ) -> Result<tmp_core::resolve::ResolveAttempt, anyhow::Error> {
        let context = tmp_core::context::Context::detect_lazy(cwd, None, None);
        tmp_core::resolve::resolve_interactive(
            query,
            &context,
            tool_filter,
            self.config_path.as_deref(),
        )
        .map_err(|error| anyhow::anyhow!("tmp resolve failed: {error}"))
    }

    pub fn resume(
        &self,
        operation_id: &str,
        tool_filter: Option<&str>,
        cwd: &Path,
        bindings: &BTreeMap<String, String>,
    ) -> Result<tmp_core::resolve::ResolveAttempt, anyhow::Error> {
        let context = tmp_core::context::Context::detect_lazy(cwd, None, None);
        tmp_core::resolve::resume_resolution(
            operation_id,
            &context,
            tool_filter,
            bindings,
            self.config_path.as_deref(),
        )
        .map_err(|error| anyhow::anyhow!("tmp resume failed: {error}"))
    }

    pub fn operation(
        &self,
        tool: &str,
        operation_id: &str,
    ) -> Result<tmp_core::schema::Operation, anyhow::Error> {
        tmp_core::resolve::load_all_schemas(self.config_path.as_deref())
            .map_err(|error| anyhow::anyhow!("tmp schema loading failed: {error}"))?
            .into_iter()
            .find(|schema| schema.meta.tool == tool)
            .and_then(|schema| {
                schema
                    .operations
                    .into_iter()
                    .find(|operation| operation.id.0 == operation_id)
            })
            .ok_or_else(|| anyhow::anyhow!("operation not found: {operation_id}"))
    }

    pub fn invocation(
        &self,
        result: &tmp_core::resolve::ResolveResult,
        cwd: &Path,
    ) -> Result<ResolvedInvocation, anyhow::Error> {
        let operation = self.operation(&result.tool, &result.operation_id)?;
        Ok(ResolvedInvocation {
            command: result.command.clone(),
            cwd: cwd.to_string_lossy().into_owned(),
            tool: result.tool.clone(),
            operation_id: result.operation_id.clone(),
            explanation: result.explanation.clone(),
            effect: operation.effect,
            risk: operation.risk,
            approval: operation.approval,
            verified: operation.verified,
            resolver_traces: result.resolver_traces.clone(),
        })
    }

    pub fn requires_approval(invocation: &ResolvedInvocation) -> bool {
        use tmp_core::schema::{Approval, Effect};
        invocation.approval == Approval::Required
            || matches!(
                invocation.effect,
                Effect::LocalWrite
                    | Effect::BuildTest
                    | Effect::Network
                    | Effect::DatabaseWrite
                    | Effect::Deployment
                    | Effect::Destructive
            )
    }

    pub fn execute(
        &self,
        invocation: &ResolvedInvocation,
        dry_run: bool,
    ) -> Result<Value, anyhow::Error> {
        let operation = self.operation(&invocation.tool, &invocation.operation_id)?;
        let mut result = tmp_core::run::run_resolved(
            &invocation.command,
            &operation,
            dry_run,
            Path::new(&invocation.cwd),
        )
        .map_err(|error| anyhow::anyhow!("tmp run failed: {error}"))?;
        if let Some(output) = result.output.as_mut() {
            let required = Self::requires_approval(invocation);
            output.summary["approval"] = json!({
                "required": required,
                "granted": true,
                "reason": if required {
                    "Approved by user through the server safety floor"
                } else {
                    "No approval required"
                }
            });
        }
        Ok(json!({
            "command": result.command,
            "working_dir": result.working_dir,
            "exit_code": result.status.code(),
            "success": result.status.success(),
            "dry_run": dry_run,
            "output": result.output,
        }))
    }

    pub async fn generate(&self, request: &GenerateRequest) -> Result<Value, anyhow::Error> {
        let mut command = tokio::process::Command::new(&self.tmp_bin);
        command
            .args([
                "agent",
                "generate",
                &request.tool,
                "--schema-format",
                "tmp-native",
                "--output",
                "tmp-config",
                "--json-events",
            ])
            .current_dir(&request.cwd)
            .kill_on_drop(true);
        if request.dry_run {
            command.arg("--dry-run");
        }
        if let Some(model) = &request.model {
            command.args(["--model", model]);
        }
        if let Some(coverage) = &request.coverage {
            command.args(["--coverage", coverage]);
        }
        if !request.subcommands.is_empty() {
            command.args(["--subcommands", &request.subcommands.join(",")]);
        }
        if let Some(config_dir) = self.config_path.as_deref().and_then(Path::parent) {
            command.env("TMP_CONFIG_DIR", config_dir);
        }
        command.env(
            "TMP_AGENT_THINKING_LEVEL",
            std::env::var("TMP_AGENT_THINKING_LEVEL").unwrap_or_else(|_| "medium".to_string()),
        );

        let output = command.output().await.map_err(|error| {
            anyhow::anyhow!(
                "failed to execute TMP binary `{}`: {error}",
                self.tmp_bin.display()
            )
        })?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let events = parse_generate_events(&stdout);
        if let Some(questions) = events.questions {
            return Ok(json!({
                "status": "needs_input",
                "tool": request.tool,
                "questions": questions,
            }));
        }
        if !output.status.success() {
            return Err(anyhow::anyhow!(
                "TMP schema generation for `{}` failed: {}",
                request.tool,
                events
                    .message
                    .as_deref()
                    .filter(|message| !message.is_empty())
                    .unwrap_or_else(|| stderr.trim())
            ));
        }
        let schema = match events.schema_path {
            Some(path) => Some(inspect_schema_file(&path)?),
            None if request.dry_run => None,
            None => {
                return Err(anyhow::anyhow!(
                    "TMP reported success but emitted no schema_written event"
                ));
            }
        };
        Ok(json!({
            "status": "success",
            "tool": request.tool,
            "dry_run": request.dry_run,
            "schema": schema,
        }))
    }
}

pub struct TmpListSchemasTool {
    service: TmpService,
}

impl TmpListSchemasTool {
    pub fn new(service: TmpService) -> Self {
        Self { service }
    }
}

impl Tool for TmpListSchemasTool {
    fn name(&self) -> &str {
        "tmp_list_schemas"
    }

    fn description(&self) -> &str {
        "List installed TMP schemas and their dynamic resolvers."
    }

    fn parameters_json_schema(&self) -> &str {
        LIST_SCHEMAS_SCHEMA
    }

    async fn call(&self, args: Value) -> Result<Value, anyhow::Error> {
        Ok(json!({
            "schemas": self
                .service
                .list_schemas(args.get("tool").and_then(Value::as_str))?
        }))
    }
}

pub struct TmpResolveTool {
    service: TmpService,
}

impl TmpResolveTool {
    pub fn new(service: TmpService) -> Self {
        Self { service }
    }
}

impl Tool for TmpResolveTool {
    fn name(&self) -> &str {
        "tmp_resolve"
    }

    fn description(&self) -> &str {
        "Resolve a CLI intent deterministically in an explicit registered workspace."
    }

    fn parameters_json_schema(&self) -> &str {
        RESOLVE_SCHEMA
    }

    async fn call(&self, args: Value) -> Result<Value, anyhow::Error> {
        let query = required_string(&args, "query")?;
        let cwd = required_string(&args, "cwd")?;
        Ok(serde_json::to_value(self.service.resolve(
            query,
            args.get("tool").and_then(Value::as_str),
            Path::new(cwd),
        )?)?)
    }
}

pub struct TmpRunTool {
    service: TmpService,
}

impl TmpRunTool {
    pub fn new(service: TmpService) -> Self {
        Self { service }
    }
}

impl Tool for TmpRunTool {
    fn name(&self) -> &str {
        "tmp_run"
    }

    fn description(&self) -> &str {
        "Execute an explicit resolved TMP invocation without shared last-command state."
    }

    fn parameters_json_schema(&self) -> &str {
        RUN_SCHEMA
    }

    async fn call(&self, args: Value) -> Result<Value, anyhow::Error> {
        let command = required_string(&args, "command")?.to_string();
        let operation_id = required_string(&args, "operation_id")?.to_string();
        let cwd = required_string(&args, "cwd")?.to_string();
        let operation = self.service.operation(
            operation_id.split('.').next().unwrap_or_default(),
            &operation_id,
        )?;
        self.service.execute(
            &ResolvedInvocation {
                command,
                cwd,
                tool: operation_id
                    .split('.')
                    .next()
                    .unwrap_or_default()
                    .to_string(),
                operation_id,
                explanation: operation.description,
                effect: operation.effect,
                risk: operation.risk,
                approval: operation.approval,
                verified: operation.verified,
                resolver_traces: Vec::new(),
            },
            args.get("dry_run")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        )
    }
}

pub struct TmpGenerateSchemaTool {
    service: TmpService,
}

impl TmpGenerateSchemaTool {
    pub fn new(service: TmpService) -> Self {
        Self { service }
    }
}

impl Tool for TmpGenerateSchemaTool {
    fn name(&self) -> &str {
        "tmp_generate_schema"
    }

    fn description(&self) -> &str {
        "Generate a TMP schema through the TMP schema agent."
    }

    fn parameters_json_schema(&self) -> &str {
        GENERATE_SCHEMA
    }

    async fn call(&self, args: Value) -> Result<Value, anyhow::Error> {
        self.service
            .generate(&GenerateRequest {
                tool: required_string(&args, "tool")?.to_string(),
                cwd: PathBuf::from(required_string(&args, "cwd")?),
                dry_run: args
                    .get("dry_run")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                model: args
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                coverage: args
                    .get("coverage")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                subcommands: args
                    .get("subcommands")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
            })
            .await
    }
}

fn required_string<'a>(args: &'a Value, name: &str) -> Result<&'a str, anyhow::Error> {
    args.get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow::anyhow!("missing required `{name}`"))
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
            Some("needs_input") => events.questions = value.get("questions").cloned(),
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
    let contents = std::fs::read_to_string(path)
        .map_err(|error| anyhow::anyhow!("failed to read {}: {error}", path.display()))?;
    let schema = tmp_core::schema::Schema::from_json(&contents)
        .map_err(|error| anyhow::anyhow!("generated schema is invalid: {error}"))?;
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
            for source in parameter.sources() {
                if let Some(resolver) = &source.resolver {
                    resolvers.insert(resolver.clone());
                }
                dynamic_parameters.push(json!({
                    "operation": operation.id.0,
                    "template": operation.invocation.template,
                    "parameter": parameter.name,
                    "source": source.trace_id(0),
                    "resolver": source.resolver,
                    "command": source.command,
                    "parse": source.parse,
                    "depends_on": source.depends_on,
                    "required": source.required,
                }));
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use tempfile::tempdir;

    fn service_with_git_schema() -> (tempfile::TempDir, TmpService, PathBuf) {
        let directory = tempdir().expect("tempdir");
        let config_dir = directory.path().join("config");
        std::fs::create_dir_all(config_dir.join("schemas")).expect("schemas");
        std::fs::write(
            config_dir.join("schemas/git.json"),
            r#"{
              "meta":{"tool":"git","version":2,"verified":true,"requires_binary":"git"},
              "operations":[{
                "id":"git.checkout",
                "surface":"cli",
                "intent":["checkout branch","git checkout"],
                "description":"Switch branch",
                "invocation":{"template":"git checkout {target}"},
                "parameters":[{
                  "name":"target",
                  "description":"Branch",
                  "required":true,
                  "type":"Enum",
                  "data_sources":[{"id":"branches","resolver":"git:branches"}]
                }],
                "effect":"local-write",
                "risk":"medium",
                "approval":"required",
                "output_policy":{"mode":"raw"},
                "evidence":["parsed_help"],
                "verified":true
              }]
            }"#,
        )
        .expect("schema");
        let repo = directory.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo");
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "tmp@example.test"][..],
            &["config", "user.name", "TMP Fixture"][..],
            &["commit", "--allow-empty", "-qm", "fixture"][..],
            &["branch", "attemp1"][..],
        ] {
            assert!(Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .expect("git")
                .success());
        }
        let service = TmpService::new(Some(config_dir.join("config.toml")), PathBuf::from("tmp"));
        (directory, service, repo)
    }

    #[test]
    fn fuzzy_branch_is_returned_without_generic_tool_discovery() {
        let (_directory, service, repo) = service_with_git_schema();
        let attempt = service
            .resolve("git checkout attempt", Some("git"), &repo)
            .expect("resolve");
        let tmp_core::resolve::ResolveAttempt::NeedsInput { result } = attempt else {
            panic!("expected clarification");
        };
        assert_eq!(result.questions[0].candidates[0].value, "attemp1");
        assert_eq!(result.resolver_traces[0].source, "branches");
    }

    #[test]
    fn resume_uses_explicit_binding() {
        let (_directory, service, repo) = service_with_git_schema();
        let bindings = BTreeMap::from([("target".to_string(), "attemp1".to_string())]);
        let attempt = service
            .resume("git.checkout", Some("git"), &repo, &bindings)
            .expect("resume");
        let tmp_core::resolve::ResolveAttempt::Ready { result } = attempt else {
            panic!("expected ready invocation");
        };
        assert_eq!(result.command, "git checkout attemp1");
    }
}
