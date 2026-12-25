mod mcp;
mod review_plan;

use antdev_router::{
    DEFAULT, LegacyRecovery, Scope, init, parse, recover_legacy, report, resume, select, status,
};
use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{env, fs, path::PathBuf};

#[derive(Parser)]
#[command(
    about,
    version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("ANTDEV_ROUTER_BUILD_DATE"), ")")
)]
struct Cli {
    /// Override the built-in routing catalog with a TOML file.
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
    /// Serve the routing tools over MCP stdio.
    Mcp,
    /// Show the recorded attempts for a task.
    Status(Identity),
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
    /// Resume a corrected review blocker without reserving a launch.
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

fn run(cli: Cli) -> Result<Value> {
    let id = match &cli.command {
        Command::Doctor | Command::Mcp => None,
        Command::RecoverLegacy { scope, .. }
        | Command::Resume { scope, .. }
        | Command::Select { scope, .. }
        | Command::Report { scope, .. }
        | Command::Status(scope) => Some(scope),
    };
    let config = cli.config.map(fs::read_to_string).transpose()?;
    let catalog = parse(config.as_deref().unwrap_or(DEFAULT))?;
    let Some(id) = id else {
        init(&Connection::open_in_memory()?)?;
        return Ok(
            json!({"version":env!("CARGO_PKG_VERSION"),"clients":catalog.keys().collect::<Vec<_>>()}),
        );
    };
    ensure!(
        !id.task.trim().is_empty() && !id.session.trim().is_empty(),
        "empty task or session"
    );
    let s = Scope {
        repo: id
            .repo
            .canonicalize()?
            .to_str()
            .context("non UTF-8 path")?
            .to_owned(),
        client: id.client.clone(),
        role: id.role.clone(),
        task: id.task.clone(),
        session: id.session.clone(),
    };
    let mut db = open_db(cli.db)?;
    if matches!(cli.command, Command::Select { reserve: true, .. }) {
        ensure!(
            db.path().is_some_and(|p| !p.is_empty()),
            "reservations require a persistent database"
        );
    }
    init(&db)?;
    match cli.command {
        Command::Select {
            available,
            reserve,
            reconciled,
            ..
        } => {
            let route = catalog
                .get(&s.client)
                .and_then(|roles| roles.get(&s.role))
                .context("unknown route")?;
            select(&mut db, &s, route, &available, reserve, reconciled)
        }
        Command::Status(_) => Ok(json!(status(&db, &s)?)),
        Command::Report { token, result, .. } => report(&db, &s, &token, &result),
        Command::RecoverLegacy {
            token,
            terminated,
            effects_checked,
            approved,
            cause,
            evidence,
            ..
        } => recover_legacy(
            &mut db,
            &s,
            LegacyRecovery {
                token: &token,
                terminated,
                effects_checked,
                approved,
                cause: &cause,
                evidence: &evidence,
            },
        ),
        Command::Resume {
            token,
            terminated,
            effects_checked,
            evidence,
            ..
        } => resume(&mut db, &s, &token, terminated, effects_checked, &evidence),
        Command::Doctor | Command::Mcp => unreachable!(),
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
