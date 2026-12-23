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
    let tx = rusqlite::Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    // Only the original schema proves that a blocked result predates the upgrade.
    let legacy: bool = tx.query_row(
        "SELECT count(*)=8 AND group_concat(name, ',')='task,session,role,n,model,provider,token,result'
         AND EXISTS (SELECT 1 FROM pragma_index_list('attempts') AS idx WHERE origin='u'
            AND (SELECT group_concat(name, ',') FROM pragma_index_info(idx.name))='task,model')
         FROM pragma_table_info('attempts')",
        [],
        |row| row.get(0),
    )?;
    if legacy {
        tx.execute_batch("ALTER TABLE attempts RENAME TO legacy_attempts")?;
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS legacy_blocks (
            token TEXT PRIMARY KEY NOT NULL, cause TEXT, evidence TEXT);
        CREATE TABLE IF NOT EXISTS attempts (
        task TEXT, session TEXT, role TEXT, n INTEGER, model TEXT, provider TEXT,
        token TEXT UNIQUE DEFAULT (lower(hex(randomblob(16)))), result TEXT DEFAULT 'pending',
        evidence TEXT, PRIMARY KEY(task,n));",
    )?;
    if legacy {
        tx.execute_batch(
            "INSERT INTO legacy_blocks(token)
            SELECT token FROM legacy_attempts WHERE result='blocked' AND trim(token)<>'';
            INSERT INTO attempts(task,session,role,n,model,provider,token,result)
            SELECT task,session,role,n,model,provider,token,result FROM legacy_attempts;
            DROP TABLE legacy_attempts;",
        )?;
    }
    tx.execute_batch("CREATE INDEX IF NOT EXISTS by_session ON attempts(session);")?;
    tx.commit()?;
    Ok(())
}

pub fn status(db: &Connection, s: &Scope) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(
        "SELECT n,role,model,token,result,coalesce(a.evidence,b.evidence),b.cause,b.token IS NOT NULL
         FROM attempts a LEFT JOIN legacy_blocks b USING(token) WHERE task=? ORDER BY n",
    )?;
    let rows = stmt.query_map([s.key()], |r| {
        let mut item = json!({"attempt":r.get::<_,i64>(0)?,"role":r.get::<_,String>(1)?,"model":r.get::<_,String>(2)?,"token":r.get::<_,String>(3)?,"result":r.get::<_,String>(4)?});
        if let Some(summary) = r.get::<_,Option<String>>(5)? {
            item["evidence"] = json!(summary);
        }
        if r.get::<_,bool>(7)? {
            item["legacy_blocked"] = json!(true);
            if let Some(cause) = r.get::<_,Option<String>>(6)? {
                item["cause"] = json!(cause);
            }
        }
        Ok(item)
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn resume(
    db: &mut Connection,
    s: &Scope,
    token: &str,
    terminated: bool,
    effects_checked: bool,
    evidence: &str,
) -> Result<Value> {
    ensure!(
        terminated && effects_checked,
        "confirm termination and check effects first"
    );
    ensure!(!evidence.trim().is_empty(), "missing correction evidence");
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure!(status(&tx, s)?.len() < 3, "launch budget exhausted");
    let changed = tx.execute(
        "UPDATE attempts SET evidence=?1 WHERE task=?2 AND role=?3 AND token=?4
        AND result='blocked_recoverable' AND evidence IS NULL
        AND n=(SELECT max(n) FROM attempts WHERE task=?2)",
        params![evidence.trim(), s.key(), s.role, token],
    )?;
    ensure!(changed == 1, "reservation not resumable");
    tx.commit()?;
    Ok(json!({"resumed":true}))
}

pub struct LegacyRecovery<'a> {
    pub token: &'a str,
    pub terminated: bool,
    pub effects_checked: bool,
    pub approved: bool,
    pub cause: &'a str,
    pub evidence: &'a str,
}

pub fn recover_legacy(db: &mut Connection, s: &Scope, input: LegacyRecovery<'_>) -> Result<Value> {
    ensure!(
        input.terminated && input.effects_checked,
        "confirm termination and check effects first"
    );
    ensure!(input.approved, "explicit recovery approval required");
    ensure!(
        matches!(input.cause, "stale_review" | "missing_review"),
        "invalid legacy cause"
    );
    ensure!(
        !input.evidence.trim().is_empty(),
        "missing correction evidence"
    );
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let history = status(&tx, s)?;
    ensure!(history.len() < 3, "launch budget exhausted");
    let (last, prior) = history
        .split_last()
        .ok_or_else(|| anyhow::anyhow!("reservation not resumable"))?;
    ensure!(
        prior.iter().all(|a| a["role"] == s.role && technical(a)),
        "reservation not resumable"
    );
    ensure!(
        last["attempt"] == history.len(),
        "reservation not resumable"
    );
    let changed = tx.execute(
        "UPDATE legacy_blocks SET cause=?1,evidence=?2
         WHERE token=?3 AND cause IS NULL AND evidence IS NULL
         AND EXISTS (SELECT 1 FROM attempts WHERE token=?3 AND task=?4 AND role=?5
           AND session=?6 AND n=?7 AND result='blocked' AND evidence IS NULL)",
        params![
            input.cause,
            input.evidence.trim(),
            input.token,
            s.key(),
            s.role,
            s.session_key(),
            i64::try_from(history.len())?
        ],
    )?;
    ensure!(changed == 1, "reservation not resumable");
    tx.commit()?;
    Ok(json!({"recovered":true}))
}

fn technical(a: &Value) -> bool {
    matches!(
        a["result"].as_str(),
        Some("provider-error" | "timeout" | "rate-limit" | "unavailable")
    )
}

fn resumed(a: &Value) -> bool {
    a["evidence"].is_string()
        && (a["result"] == "blocked_recoverable"
            || (a["result"] == "blocked"
                && a["legacy_blocked"] == true
                && matches!(a["cause"].as_str(), Some("stale_review" | "missing_review"))))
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
        ensure!(resumed(a) || technical(a), "pending or terminal task");
    }
    ensure!(
        !reserve || history.is_empty() || reconciled || history.last().is_some_and(resumed),
        "reconcile prior effects first"
    );
    let n = i64::try_from(history.len())? + 1;
    for c in &route.choices {
        if !available.contains(&c.model)
            || history.iter().any(|a| !resumed(a) && a["model"] == c.model)
        {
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
            "success"
                | "blocked"
                | "provider-error"
                | "timeout"
                | "rate-limit"
                | "unavailable"
                | "blocked_terminal"
                | "blocked_recoverable"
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
