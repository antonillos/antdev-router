use antdev_router::{DEFAULT, Scope, init, parse, report, select, status};
use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{env, fs, path::PathBuf};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[arg(long, global = true)]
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
    Doctor,
    Status(Identity),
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
    Report {
        #[command(flatten)]
        scope: Identity,
        #[arg(long)]
        token: String,
        #[arg(long)]
        result: String,
    },
}
fn run(cli: Cli) -> Result<Value> {
    let id = match &cli.command {
        Command::Doctor => None,
        Command::Select { scope, .. } | Command::Report { scope, .. } | Command::Status(scope) => {
            Some(scope)
        }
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
    let path = match cli.db {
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
    let mut db = Connection::open(path)?;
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
        Command::Doctor => unreachable!(),
    }
}
fn main() {
    match run(Cli::parse()) {
        Ok(value) => println!("{value}"),
        Err(e) => {
            eprintln!("{}", json!({"error":e.to_string()}));
            std::process::exit(1)
        }
    }
}
