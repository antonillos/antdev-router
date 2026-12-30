mod mcp;
mod review_plan;

use antdev_router::{
    Catalog, DEFAULT, LegacyRecovery, Scope, TerminalCorrection, bind_worker, catalog_view,
    claim_dispatch, correct_terminal, init, parse, recover_legacy, report, resume,
    select_with_dispatch, status, terminal_correction_history,
};
use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

#[derive(Parser)]
#[command(
    about,
    version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("ANTDEV_ROUTER_BUILD_DATE"), ")")
)]
struct Cli {
    /// Override the routing catalog, including any path set in ANTDEV_ROUTER_CONFIG.
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,
    /// Use a specific SQLite state database.
    #[arg(long, global = true, value_name = "PATH")]
    db: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}
#[derive(clap::Args)]
struct Identity {
    #[arg(long)]
    client: String,
    #[arg(long)]
    session: String,
    #[arg(long)]
    task: String,
    #[arg(long)]
    role: String,
    #[arg(long, default_value = ".")]
    repo: PathBuf,
}
#[derive(Subcommand)]
enum Command {
    /// Validate the routing catalog and SQLite support.
    Doctor,
    /// Show ordered routes and catalog models hidden in OpenChamber.
    Catalog,
    /// Serve the routing tools over MCP stdio.
    Mcp,
    /// Show the recorded attempts for a task.
    Status(Identity),
    /// Show terminal correction attestations for one task without private evidence or tokens.
    TerminalCorrectionHistory {
        #[command(flatten)]
        scope: Identity,
        /// Use the original canonical absolute repository path verbatim.
        #[arg(long)]
        exact_repo: bool,
    },
    /// Preview or reserve a model for a task.
    Select {
        #[command(flatten)]
        scope: Identity,
        #[arg(long, value_delimiter = ',', required = true)]
        available: Vec<String>,
        #[arg(long)]
        reserve: bool,
        #[arg(long, requires = "reserve")]
        reconciled: bool,
        /// Require a one-shot dispatch claim and worker binding for this reservation.
        #[arg(long, requires = "reserve")]
        dispatch_managed: bool,
    },
    /// Atomically grant permission to dispatch an exact managed attempt once.
    ClaimDispatch {
        #[command(flatten)]
        scope: Identity,
        #[arg(long)]
        attempt: u32,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        profile: String,
    },
    /// Record the actual child session for a claimed managed attempt.
    BindWorker {
        #[command(flatten)]
        scope: Identity,
        #[arg(long)]
        attempt: u32,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        worker_session: String,
    },
    /// Record the outcome of a pending reservation.
    Report {
        #[command(flatten)]
        scope: Identity,
        #[arg(long)]
        token: String,
        #[arg(long)]
        result: String,
    },
    /// Recover a verified pre-upgrade review block with explicit per-attempt approval.
    RecoverLegacy {
        #[command(flatten)]
        scope: Identity,
        #[arg(long)]
        token: String,
        #[arg(long)]
        terminated: bool,
        #[arg(long)]
        effects_checked: bool,
        #[arg(long)]
        approved: bool,
        #[arg(long,value_parser=["stale_review","missing_review"])]
        cause: String,
        #[arg(long)]
        evidence: String,
    },
    /// Record a trusted supervisor's per-attempt correction without reserving a launch.
    CorrectTerminal {
        #[command(flatten)]
        scope: Identity,
        #[arg(long)]
        token: String,
        #[arg(long)]
        cause: String,
        #[arg(long)]
        supervisor_id: std::num::NonZeroU32,
        #[arg(long)]
        evidence_id: std::num::NonZeroU32,
        #[arg(long)]
        approved: bool,
        #[arg(long)]
        terminated: bool,
        #[arg(long)]
        effects_checked: bool,
    },
    /// Resume a resolved review or development decision blocker without reserving a launch.
    Resume {
        #[command(flatten)]
        scope: Identity,
        #[arg(long)]
        token: String,
        #[arg(long)]
        terminated: bool,
        #[arg(long)]
        effects_checked: bool,
        #[arg(long)]
        evidence: String,
    },
}
fn open_db(db: Option<PathBuf>) -> Result<Connection> {
    let path = match db {
        Some(path) => path,
        None => {
            let base = env::var_os("XDG_STATE_HOME")
                .map(PathBuf::from)
                .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
                .context("set HOME or --db")?;
            let dir = base.join("antdev-router");
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.recursive(true).create(&dir)?;
            dir.join("attempts.sqlite")
        }
    };
    Ok(Connection::open(path)?)
}

fn load_catalog(config: Option<PathBuf>) -> Result<Catalog> {
    let source = config
        .or_else(|| env::var_os("ANTDEV_ROUTER_CONFIG").map(PathBuf::from))
        .map(fs::read_to_string)
        .transpose()?;
    parse(source.as_deref().unwrap_or(DEFAULT))
}

fn run(cli: Cli) -> Result<Value> {
    let catalog = load_catalog(cli.config)?;
    let id = match &cli.command {
        Command::Catalog => return Ok(catalog_view(&catalog)),
        Command::Doctor => return doctor(&catalog),
        command => command.identity().expect("command requires a scope"),
    };
    let s = resolve_scope(id, &cli.command, &catalog)?;
    let mut db = open_command_db(cli.db, &cli.command)?;
    dispatch(cli.command, &mut db, &s, &catalog)
}

fn doctor(catalog: &Catalog) -> Result<Value> {
    init(&Connection::open_in_memory()?)?;
    Ok(
        json!({"version":env!("CARGO_PKG_VERSION"),"clients":catalog.keys().collect::<Vec<_>>(),"dispatch_claims":true}),
    )
}

impl Command {
    fn identity(&self) -> Option<&Identity> {
        match self {
            Self::Catalog | Self::Doctor | Self::Mcp => None,
            Self::CorrectTerminal { scope, .. }
            | Self::RecoverLegacy { scope, .. }
            | Self::Resume { scope, .. }
            | Self::Select { scope, .. }
            | Self::ClaimDispatch { scope, .. }
            | Self::BindWorker { scope, .. }
            | Self::Report { scope, .. }
            | Self::Status(scope)
            | Self::TerminalCorrectionHistory { scope, .. } => Some(scope),
        }
    }
}

fn history_repo(repo: &Path, exact_repo: bool) -> Result<PathBuf> {
    if exact_repo {
        ensure!(repo.is_absolute(), "repository path must be absolute");
        return Ok(repo.to_owned());
    }
    match repo.canonicalize() {
        Ok(path) if path.is_dir() => Ok(path),
        Err(err) if err.kind() == ErrorKind::NotFound && repo.is_absolute() => {
            // Use the supplied spelling as the stored identity, not a normalized guess.
            Ok(repo.to_owned())
        }
        _ => anyhow::bail!("invalid repository path"),
    }
}

fn resolve_scope(id: &Identity, command: &Command, catalog: &Catalog) -> Result<Scope> {
    ensure!(
        !id.task.trim().is_empty() && !id.session.trim().is_empty(),
        "empty task or session"
    );
    let repo = if let Command::TerminalCorrectionHistory { exact_repo, .. } = command {
        history_repo(&id.repo, *exact_repo)?
    } else {
        id.repo.canonicalize()?
    };
    let s = Scope {
        repo: repo.to_str().context("non UTF-8 path")?.to_owned(),
        client: id.client.clone(),
        role: id.role.clone(),
        task: id.task.clone(),
        session: id.session.clone(),
    };
    if matches!(command, Command::CorrectTerminal { .. }) {
        ensure!(
            catalog
                .get(&s.client)
                .is_some_and(|roles| roles.contains_key(&s.role)),
            "unknown route"
        );
        ensure!(repo.is_dir(), "invalid repository path");
    }
    Ok(s)
}

fn open_command_db(path: Option<PathBuf>, command: &Command) -> Result<Connection> {
    let db = open_db(path)?;
    if matches!(command, Command::Select { reserve: true, .. }) {
        ensure!(
            db.path().is_some_and(|p| !p.is_empty()),
            "reservations require a persistent database"
        );
    }
    init(&db)?;
    Ok(db)
}

fn dispatch(command: Command, db: &mut Connection, s: &Scope, catalog: &Catalog) -> Result<Value> {
    match command {
        Command::Select {
            available,
            reserve,
            reconciled,
            dispatch_managed,
            ..
        } => catalog
            .get(&s.client)
            .and_then(|roles| roles.get(&s.role))
            .context("unknown route")
            .and_then(|route| {
                select_with_dispatch(
                    db,
                    s,
                    route,
                    &available,
                    reserve,
                    reconciled,
                    dispatch_managed,
                )
            }),
        Command::Status(_) => status(db, s).map(|attempts| json!(attempts)),
        Command::TerminalCorrectionHistory { .. } => terminal_correction_history(db, s)
            .map(|corrections| json!({"corrections": corrections})),
        Command::Catalog | Command::Doctor | Command::Mcp => unreachable!(),
        command @ (Command::ClaimDispatch { .. } | Command::BindWorker { .. }) => {
            dispatch_worker(command, db, s)
        }
        command @ (Command::Report { .. }
        | Command::RecoverLegacy { .. }
        | Command::CorrectTerminal { .. }
        | Command::Resume { .. }) => dispatch_outcome(command, db, s),
    }
}

fn dispatch_worker(command: Command, db: &mut Connection, s: &Scope) -> Result<Value> {
    match command {
        Command::ClaimDispatch {
            attempt,
            token,
            profile,
            ..
        } => claim_dispatch(db, s, attempt, token.as_deref(), &profile),
        Command::BindWorker {
            attempt,
            token,
            worker_session,
            ..
        } => bind_worker(db, s, attempt, token.as_deref(), &worker_session),
        _ => unreachable!(),
    }
}

fn dispatch_outcome(command: Command, db: &mut Connection, s: &Scope) -> Result<Value> {
    match command {
        Command::Report { token, result, .. } => report(db, s, &token, &result),
        Command::RecoverLegacy {
            token,
            terminated,
            effects_checked,
            approved,
            cause,
            evidence,
            ..
        } => recover_legacy(
            db,
            s,
            LegacyRecovery {
                token: &token,
                terminated,
                effects_checked,
                approved,
                cause: &cause,
                evidence: &evidence,
            },
        ),
        Command::CorrectTerminal {
            token,
            cause,
            supervisor_id,
            evidence_id,
            approved,
            terminated,
            effects_checked,
            ..
        } => correct_terminal(
            db,
            s,
            TerminalCorrection {
                token: &token,
                cause: &cause,
                supervisor_id,
                evidence_id,
                approved,
                terminated,
                effects_checked,
            },
        ),
        Command::Resume {
            token,
            terminated,
            effects_checked,
            evidence,
            ..
        } => resume(db, s, &token, terminated, effects_checked, &evidence),
        _ => unreachable!(),
    }
}
fn main() {
    let cli = Cli::parse();
    let result = if matches!(cli.command, Command::Mcp) {
        mcp::serve(cli).map(|()| None)
    } else {
        run(cli).map(Some)
    };
    match result {
        Ok(Some(value)) => println!("{value}"),
        Ok(None) => {}
        Err(e) => {
            eprintln!("{}", json!({"error":e.to_string()}));
            std::process::exit(1)
        }
    }
}
