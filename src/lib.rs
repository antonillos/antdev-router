use anyhow::{Result, bail, ensure};
use rusqlite::{Connection, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

pub const DEFAULT: &str = include_str!("../config/routing.toml");
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    profile: String,
    model: String,
    effort: String,
    provider: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    choices: Vec<Choice>,
}
pub type Catalog = BTreeMap<String, BTreeMap<String, Route>>;

pub fn parse(input: &str) -> Result<Catalog> {
    let catalog: Catalog = toml::from_str(input)?;
    ensure!(!catalog.is_empty(), "empty catalog");
    for (client, roles) in &catalog {
        ensure!(
            matches!(client.as_str(), "codex" | "opencode") && !roles.is_empty(),
            "invalid client"
        );
        for (role, route) in roles {
            let mut seen = HashSet::new();
            ensure!(!role.is_empty() && !route.choices.is_empty(), "empty route");
            for c in &route.choices {
                ensure!(
                    [&c.profile, &c.model, &c.provider, &c.effort]
                        .iter()
                        .all(|v| !v.trim().is_empty())
                        && seen.insert(&c.model),
                    "empty or duplicate choice in {role}"
                );
            }
        }
    }
    Ok(catalog)
}

pub struct Scope {
    pub client: String,
    pub session: String,
    pub task: String,
    pub role: String,
    pub repo: String,
}
impl Scope {
    fn session_key(&self) -> String {
        json!([self.client, self.repo, self.session]).to_string()
    }
    fn key(&self) -> String {
        json!([self.session_key(), self.task]).to_string()
    }
}

pub fn init(db: &Connection) -> Result<()> {
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS attempts (
        task TEXT, session TEXT, role TEXT, n INTEGER, model TEXT, provider TEXT,
        token TEXT UNIQUE DEFAULT (lower(hex(randomblob(16)))), result TEXT DEFAULT 'pending',
        PRIMARY KEY(task,n), UNIQUE(task,model));
        CREATE INDEX IF NOT EXISTS by_session ON attempts(session);",
    )?;
    Ok(())
}

pub fn status(db: &Connection, s: &Scope) -> Result<Vec<Value>> {
    let mut stmt =
        db.prepare("SELECT n,role,model,token,result FROM attempts WHERE task=? ORDER BY n")?;
    let rows=stmt.query_map([s.key()],|r|Ok(json!({"attempt":r.get::<_,i64>(0)?,"role":r.get::<_,String>(1)?,"model":r.get::<_,String>(2)?,"token":r.get::<_,String>(3)?,"result":r.get::<_,String>(4)?})))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn select(
    db: &mut Connection,
    s: &Scope,
    route: &Route,
    available: &[String],
    reserve: bool,
    reconciled: bool,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let history = status(&tx, s)?;
    ensure!(history.len() < 3, "launch budget exhausted");
    for a in &history {
        ensure!(a["role"] == s.role, "role mismatch");
        ensure!(
            matches!(
                a["result"].as_str(),
                Some("provider-error" | "timeout" | "rate-limit" | "unavailable")
            ),
            "pending or terminal task"
        );
    }
    ensure!(
        !reserve || history.is_empty() || reconciled,
        "reconcile prior effects first"
    );
    let n = i64::try_from(history.len())? + 1;
    for c in &route.choices {
        if !available.contains(&c.model) || history.iter().any(|a| a["model"] == c.model) {
            continue;
        }
        let blocked:bool=tx.query_row("SELECT count(*) FILTER(WHERE model=?1)>=2 OR
            count(DISTINCT model) FILTER(WHERE provider=?2 AND result='rate-limit')>=2
            FROM attempts WHERE session=?3 AND result IN ('provider-error','timeout','rate-limit','unavailable')",
            params![c.model,c.provider,s.session_key()],|r|r.get(0))?;
        if blocked {
            continue;
        }
        let mut out = serde_json::to_value(c)?;
        out["attempt"] = json!(n);
        if reserve {
            let token: String = tx.query_row(
                "INSERT INTO attempts(task,session,role,n,model,provider)
                VALUES(?,?,?,?,?,?) RETURNING token",
                params![s.key(), s.session_key(), s.role, n, c.model, c.provider],
                |r| r.get(0),
            )?;
            out["token"] = json!(token);
        }
        tx.commit()?;
        return Ok(out);
    }
    bail!("no eligible model")
}

pub fn report(db: &Connection, s: &Scope, token: &str, result: &str) -> Result<Value> {
    ensure!(
        matches!(
            result,
            "success" | "blocked" | "provider-error" | "timeout" | "rate-limit" | "unavailable"
        ),
        "invalid result"
    );
    let changed = db.execute(
        "UPDATE attempts SET result=? WHERE task=? AND role=? AND token=? AND result='pending'",
        params![result, s.key(), s.role, token],
    )?;
    ensure!(changed == 1, "unknown or closed reservation");
    Ok(json!({"result":result}))
}
