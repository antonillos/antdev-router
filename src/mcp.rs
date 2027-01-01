#[path = "checkpoint.rs"]
mod checkpoint;

use crate::{
    Cli, history_repo, load_catalog, open_db,
    review_plan::{self, ReviewRound},
};
use antdev_router::{
    Catalog, LegacyRecovery, NoEligibleModel, OPENCHAMBER_SETTINGS_ERROR, Scope,
    TerminalCorrection, bind_worker, catalog_view, claim_dispatch, complete_assignment,
    confirm_dispatch, correct_terminal, init, prepare_dispatch, recover_legacy, report, resume,
    select_with_dispatch, status, terminal_correction_history,
};
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use checkpoint::{CheckpointLookup, CheckpointSave};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, tool::ToolCallContext, wrapper::Parameters},
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Icon, ServerCapabilities,
        ServerConfig,
    },
    schemars::{self, JsonSchema},
    service::RequestContext,
    tool, tool_handler, tool_router,
};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Mutex};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Identity {
    client: String,
    session: String,
    repo: PathBuf,
    task: String,
    role: String,
}

impl Identity {
    fn resolve(self, catalog: &Catalog) -> Result<Scope> {
        ensure!(
            !self.session.trim().is_empty() && !self.task.trim().is_empty(),
            "empty task or session"
        );
        ensure!(
            catalog
                .get(&self.client)
                .is_some_and(|roles| roles.contains_key(&self.role)),
            "unknown route"
        );
        ensure!(self.repo.is_absolute(), "repository path must be absolute");
        let repo = self
            .repo
            .canonicalize()
            .context("invalid repository path")?;
        ensure!(repo.is_dir(), "invalid repository path");
        self.into_scope(repo)
    }

    fn resolve_history(self, exact_repo: bool) -> Result<Scope> {
        ensure!(
            !self.session.trim().is_empty() && !self.task.trim().is_empty(),
            "empty task or session"
        );
        ensure!(self.repo.is_absolute(), "repository path must be absolute");
        let repo = history_repo(&self.repo, exact_repo)?;
        self.into_scope(repo)
    }

    fn into_scope(self, repo: PathBuf) -> Result<Scope> {
        Ok(Scope {
            client: self.client,
            session: self.session,
            repo: repo
                .into_os_string()
                .into_string()
                .map_err(|_| anyhow::anyhow!("non UTF-8 path"))?,
            task: self.task,
            role: self.role,
        })
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Selection {
    scope: Identity,
    available: Vec<String>,
    #[serde(default)]
    reserve: bool,
    #[serde(default)]
    reconciled: bool,
    #[serde(default)]
    dispatch_managed: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PrepareDispatch {
    scope: Identity,
    available: Vec<String>,
    #[serde(default)]
    reconciled: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ConfirmDispatch {
    scope: Identity,
    attempt: u32,
    token: String,
    worker_session: String,
}

fn validate_available(available: &[String]) -> Result<()> {
    ensure!(
        !available.is_empty() && available.iter().all(|id| !id.trim().is_empty()),
        "available must contain nonempty model IDs"
    );
    Ok(())
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DispatchClaim {
    scope: Identity,
    attempt: u32,
    token: Option<String>,
    profile: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WorkerBinding {
    scope: Identity,
    attempt: u32,
    token: Option<String>,
    worker_session: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Lookup {
    scope: Identity,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct HistoryLookup {
    scope: Identity,
    /// Use the original canonical absolute repository path verbatim.
    #[serde(default)]
    exact_repo: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
enum Outcome {
    Success,
    Blocked,
    #[serde(rename = "blocked_terminal")]
    BlockedTerminal,
    #[serde(rename = "blocked_recoverable")]
    BlockedRecoverable,
    ProviderError,
    Timeout,
    Unavailable,
    RateLimit,
}

impl Outcome {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Blocked => "blocked",
            Self::BlockedTerminal => "blocked_terminal",
            Self::BlockedRecoverable => "blocked_recoverable",
            Self::ProviderError => "provider-error",
            Self::Timeout => "timeout",
            Self::Unavailable => "unavailable",
            Self::RateLimit => "rate-limit",
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Report {
    scope: Identity,
    token: String,
    result: Outcome,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Reconcile {
    scope: Identity,
    token: String,
    result: Outcome,
    terminated: bool,
    effects_checked: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Resume {
    scope: Identity,
    token: String,
    terminated: bool,
    effects_checked: bool,
    evidence: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RecoverLegacy {
    scope: Identity,
    token: String,
    terminated: bool,
    effects_checked: bool,
    approved: bool,
    cause: ReviewCause,
    evidence: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ReviewCause {
    StaleReview,
    MissingReview,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CorrectTerminal {
    scope: Identity,
    token: String,
    cause: String,
    supervisor_id: std::num::NonZeroU32,
    evidence_id: std::num::NonZeroU32,
    approved: bool,
    terminated: bool,
    effects_checked: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

struct Router {
    db: Mutex<Connection>,
    catalog: Catalog,
    tool_router: ToolRouter<Self>,
}

fn error(code: &str, message: &str) -> CallToolResult {
    CallToolResult::structured_error(json!({"code": code, "message": message}))
}

fn reply(result: Result<Value>) -> CallToolResult {
    match result {
        Ok(value) => CallToolResult::structured(value),
        Err(err) => {
            if let Some(detail) = err.downcast_ref::<NoEligibleModel>() {
                return CallToolResult::structured_error(json!({"code": "no_eligible_model",
                    "message": "No eligible model. Pass verified live model IDs, not profile IDs; inspect alternatives and refresh availability before retrying.",
                    "profileIds": detail.profile_ids, "alternatives": detail.alternatives}));
            }
            let message = err.to_string();
            let Some(code) = public_error_code(&message) else {
                return error("storage_error", "Router state operation failed");
            };
            error(code, &message)
        }
    }
}

fn public_error_code(message: &str) -> Option<&'static str> {
    const INVALID_ARGUMENTS: &[&str] = &[
        "invalid legacy cause",
        "invalid terminal correction cause",
        "explicit recovery approval required",
        "missing correction evidence",
        "empty task or session",
        "repository path must be absolute",
        "invalid repository path",
        "non UTF-8 path",
        "available must contain nonempty model IDs",
        "reconciled requires reserve",
        "dispatch_managed requires reserve",
        "dispatch requires an OpenCode development scope",
        "invalid worker session",
        "invalid checkpoint scope",
        "invalid checkpoint data",
        "invalid checkpoint version",
    ];
    const PUBLIC_ERRORS: &[(&str, &str)] = &[
        ("unknown route", "unknown_route"),
        ("role mismatch", "role_mismatch"),
        ("launch budget exhausted", "budget_exhausted"),
        ("reservation not resumable", "task_not_retryable"),
        ("pending or terminal task", "task_not_retryable"),
        ("reconcile prior effects first", "reconciliation_required"),
        (
            "confirm termination and check effects first",
            "reconciliation_required",
        ),
        ("unknown or closed reservation", "reservation_not_pending"),
        (
            "unknown or closed managed reservation",
            "reservation_not_pending",
        ),
        ("dispatch profile mismatch", "dispatch_profile_mismatch"),
        (
            "dispatch claim unavailable or worker binding conflicts",
            "worker_binding_conflict",
        ),
        ("conflicting terminal correction", "correction_conflict"),
        ("no eligible model", "no_eligible_model"),
        ("stale checkpoint version", "checkpoint_conflict"),
        (OPENCHAMBER_SETTINGS_ERROR, "invalid_openchamber_settings"),
    ];
    if INVALID_ARGUMENTS.contains(&message) {
        return Some("invalid_arguments");
    }
    PUBLIC_ERRORS
        .iter()
        .find_map(|&(text, code)| (text == message).then_some(code))
}

impl Router {
    fn with_db(&self, action: impl FnOnce(&mut Connection) -> Result<Value>) -> CallToolResult {
        reply(
            self.db
                .lock()
                .map_err(|_| anyhow::anyhow!("database lock poisoned"))
                .and_then(|mut db| action(&mut db)),
        )
    }
}

#[tool_router]
impl Router {
    #[tool(description = "Plan assignments for a review round without reserving workers")]
    fn route_plan_review_round(
        &self,
        Parameters(input): Parameters<ReviewRound>,
    ) -> CallToolResult {
        match review_plan::plan(input) {
            Ok(assignments) => CallToolResult::structured(json!({"assignments": assignments})),
            Err(err) => error("invalid_arguments", &err.to_string()),
        }
    }

    #[tool(description = "Preview an eligible model or atomically reserve one launch")]
    fn route_select(&self, Parameters(input): Parameters<Selection>) -> CallToolResult {
        self.with_db(|db| {
            validate_available(&input.available)?;
            ensure!(
                !input.reconciled || input.reserve,
                "reconciled requires reserve"
            );
            let scope = input.scope.resolve(&self.catalog)?;
            let route = &self.catalog[&scope.client][&scope.role];
            select_with_dispatch(
                db,
                &scope,
                route,
                &input.available,
                input.reserve,
                input.reconciled,
                input.dispatch_managed,
            )
        })
    }

    #[tool(
        description = "Atomically reserve one launch and return its exact dispatch instructions"
    )]
    fn route_prepare_dispatch(
        &self,
        Parameters(input): Parameters<PrepareDispatch>,
    ) -> CallToolResult {
        self.with_db(|db| {
            validate_available(&input.available)?;
            let scope = input.scope.resolve(&self.catalog)?;
            let route = &self.catalog[&scope.client][&scope.role];
            prepare_dispatch(db, &scope, route, &input.available, input.reconciled)
        })
    }

    #[tool(
        description = "Bind the actual worker to a claimed reservation and read updated attempts"
    )]
    fn route_confirm_dispatch(
        &self,
        Parameters(input): Parameters<ConfirmDispatch>,
    ) -> CallToolResult {
        self.with_db(|db| {
            let scope = input.scope.resolve(&self.catalog)?;
            confirm_dispatch(
                db,
                &scope,
                input.attempt,
                &input.token,
                &input.worker_session,
            )
        })
    }

    #[tool(description = "Record a verified outcome once and read updated attempts")]
    fn route_complete_assignment(&self, Parameters(input): Parameters<Report>) -> CallToolResult {
        self.with_db(|db| {
            let scope = input.scope.resolve(&self.catalog)?;
            complete_assignment(db, &scope, &input.token, input.result.as_str())
        })
    }

    #[tool(
        description = "Save private operational references with a checkpoint version precondition"
    )]
    fn route_save_checkpoint(
        &self,
        Parameters(input): Parameters<CheckpointSave>,
    ) -> CallToolResult {
        self.with_db(|db| checkpoint::save(db, &self.catalog, input))
    }

    #[tool(description = "Read the current private checkpoint for the exact supervisor session")]
    fn route_get_checkpoint(
        &self,
        Parameters(input): Parameters<CheckpointLookup>,
    ) -> CallToolResult {
        self.with_db(|db| checkpoint::get(db, &self.catalog, input))
    }

    #[tool(description = "Atomically grant permission to dispatch an exact managed attempt once")]
    fn route_claim_dispatch(&self, Parameters(input): Parameters<DispatchClaim>) -> CallToolResult {
        self.with_db(|db| {
            let scope = input.scope.resolve(&self.catalog)?;
            claim_dispatch(
                db,
                &scope,
                input.attempt,
                input.token.as_deref(),
                &input.profile,
            )
        })
    }

    #[tool(description = "Record the actual child session for a claimed managed attempt")]
    fn route_bind_worker(&self, Parameters(input): Parameters<WorkerBinding>) -> CallToolResult {
        self.with_db(|db| {
            let scope = input.scope.resolve(&self.catalog)?;
            bind_worker(
                db,
                &scope,
                input.attempt,
                input.token.as_deref(),
                &input.worker_session,
            )
        })
    }

    #[tool(description = "Report a verified outcome once for a pending reservation")]
    fn route_report(&self, Parameters(input): Parameters<Report>) -> CallToolResult {
        self.with_db(|db| {
            let scope = input.scope.resolve(&self.catalog)?;
            report(db, &scope, &input.token, input.result.as_str())
        })
    }

    #[tool(
        description = "Read terminal correction attestations for one task without private evidence or tokens"
    )]
    fn route_terminal_correction_history(
        &self,
        Parameters(input): Parameters<HistoryLookup>,
    ) -> CallToolResult {
        self.with_db(|db| {
            let scope = input.scope.resolve_history(input.exact_repo)?;
            Ok(json!({"corrections": terminal_correction_history(db, &scope)?}))
        })
    }

    #[tool(description = "Read the ordered attempts for a task")]
    fn route_status(&self, Parameters(input): Parameters<Lookup>) -> CallToolResult {
        self.with_db(|db| {
            let scope = input.scope.resolve(&self.catalog)?;
            let attempts = status(db, &scope)?;
            ensure!(
                attempts.iter().all(|attempt| attempt["role"] == scope.role),
                "role mismatch"
            );
            Ok(json!({"attempts": attempts}))
        })
    }

    #[tool(
        description = "Record a recovered pending attempt after confirming termination and effects"
    )]
    fn route_reconcile(&self, Parameters(input): Parameters<Reconcile>) -> CallToolResult {
        self.with_db(|db| {
            ensure!(
                input.terminated && input.effects_checked,
                "confirm termination and check effects first"
            );
            let scope = input.scope.resolve(&self.catalog)?;
            report(db, &scope, &input.token, input.result.as_str())
        })
    }

    #[tool(
        description = "Recover a verified pre-upgrade review block once with explicit per-attempt approval"
    )]
    fn route_recover_legacy(&self, Parameters(input): Parameters<RecoverLegacy>) -> CallToolResult {
        self.with_db(|db| {
            let scope = input.scope.resolve(&self.catalog)?;
            recover_legacy(
                db,
                &scope,
                LegacyRecovery {
                    token: &input.token,
                    terminated: input.terminated,
                    effects_checked: input.effects_checked,
                    approved: input.approved,
                    cause: match input.cause {
                        ReviewCause::StaleReview => "stale_review",
                        ReviewCause::MissingReview => "missing_review",
                    },
                    evidence: &input.evidence,
                },
            )
        })
    }

    #[tool(
        description = "Record a trusted supervisor's per-attempt correction without reserving a launch"
    )]
    fn route_correct_terminal(
        &self,
        Parameters(input): Parameters<CorrectTerminal>,
    ) -> CallToolResult {
        self.with_db(|db| {
            let scope = input.scope.resolve(&self.catalog)?;
            correct_terminal(
                db,
                &scope,
                TerminalCorrection {
                    token: &input.token,
                    cause: &input.cause,
                    supervisor_id: input.supervisor_id,
                    evidence_id: input.evidence_id,
                    approved: input.approved,
                    terminated: input.terminated,
                    effects_checked: input.effects_checked,
                },
            )
        })
    }

    #[tool(description = "Resume once after review or a development decision without reserving")]
    fn route_resume(&self, Parameters(input): Parameters<Resume>) -> CallToolResult {
        self.with_db(|db| {
            let scope = input.scope.resolve(&self.catalog)?;
            resume(
                db,
                &scope,
                &input.token,
                input.terminated,
                input.effects_checked,
                &input.evidence,
            )
        })
    }

    #[tool(description = "Read ordered routes and catalog models hidden in OpenChamber")]
    fn route_catalog(&self, Parameters(_): Parameters<Empty>) -> CallToolResult {
        CallToolResult::structured(catalog_view(&self.catalog))
    }

    #[tool(description = "Check router version, catalog and SQLite access")]
    fn route_doctor(&self, Parameters(_): Parameters<Empty>) -> CallToolResult {
        self.with_db(|db| {
            db.query_row("SELECT count(*) FROM attempts", [], |row| row.get::<_, i64>(0))?;
            Ok(json!({"version": env!("CARGO_PKG_VERSION"), "clients": self.catalog.keys().collect::<Vec<_>>(), "storage": "ok", "dispatch_claims": true, "runtimeIdentity": {"version": env!("CARGO_PKG_VERSION"), "revision": option_env!("ANTDEV_ROUTER_REVISION"), "skillsFingerprint": null, "capabilitiesVersion": 1}}))
        })
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Router {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        info.server_info.name = env!("CARGO_PKG_NAME").into();
        info.server_info.version = env!("CARGO_PKG_VERSION").into();
        let icon = STANDARD.encode(include_bytes!("../mcp-icon.svg"));
        info.server_info.icons = Some(vec![
            Icon::new(format!("data:image/svg+xml;base64,{icon}"))
                .with_mime_type("image/svg+xml")
                .with_sizes(vec!["any".into()]),
        ]);
        info
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if !self.tool_router.has_route(request.name.as_ref()) {
            return Ok(CallToolResponse::Complete(error(
                "unknown_tool",
                "Unknown router tool",
            )));
        }
        let response = self
            .tool_router
            .call(ToolCallContext::new(self, request, context))
            .await;
        match response {
            Ok(CallToolResponse::Complete(result)) if result.structured_content.is_some() => {
                Ok(CallToolResponse::Complete(result))
            }
            _ => Ok(CallToolResponse::Complete(error(
                "invalid_arguments",
                "Arguments do not match the tool schema",
            ))),
        }
    }
}

#[tokio::main(flavor = "current_thread")]
pub(super) async fn serve(cli: Cli) -> Result<()> {
    let catalog = load_catalog(cli.config)?;
    let db = open_db(cli.db)?;
    ensure!(
        db.path().is_some_and(|path| !path.is_empty()),
        "MCP requires a persistent database"
    );
    init(&db)?;
    let server = Router {
        db: Mutex::new(db),
        catalog,
        tool_router: Router::tool_router(),
    };
    server
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}
