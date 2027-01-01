use anyhow::{Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    env, fs,
    io::ErrorKind,
    path::PathBuf,
};

pub const DEFAULT: &str = include_str!("../config/routing.toml");
pub const OPENCHAMBER_SETTINGS_ERROR: &str =
    "cannot read valid OpenChamber model visibility settings";
const LEGACY_GLM: &str = "glm-5.3-flash";
const FULL_GLM: &str = "inditex/KAIA/glm-5.3-flash";
const COPILOT: &str = "github-copilot";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    profile: String,
    model: String,
    effort: String,
    provider: String,
}

impl Choice {
    fn is_hidden(&self, hidden: &BTreeSet<ModelPair>) -> bool {
        hidden.iter().any(|pair| self.matches(pair))
    }

    fn matches(&self, pair: &ModelPair) -> bool {
        self.provider == pair.provider && self.model == pair.model
    }

    fn legacy_model(&self, client: &str) -> &str {
        match (client, self.provider.as_str(), self.model.as_str()) {
            ("opencode", COPILOT, FULL_GLM) => LEGACY_GLM,
            ("opencode", COPILOT, LEGACY_GLM) => FULL_GLM,
            _ => &self.model,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Strategy {
    #[default]
    Priority,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    #[serde(rename = "strategy", default, skip_serializing)]
    _strategy: Strategy,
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
                    [&c.profile, &c.provider, &c.effort]
                        .iter()
                        .all(|v| !v.trim().is_empty())
                        && seen.insert(&c.model),
                    "empty or duplicate choice in {role}"
                );
                ensure!(valid_model_id(&c.model), "invalid model ID in {role}");
            }
        }
    }
    Ok(catalog)
}

fn valid_model_id(id: &str) -> bool {
    id.split('/').all(|segment| {
        !segment.is_empty()
            && !segment.contains(|ch: char| ch.is_whitespace() || matches!(ch, '#' | ','))
    })
}

#[derive(Deserialize, Serialize, Eq, Ord, PartialEq, PartialOrd)]
struct ModelPair {
    #[serde(rename = "providerID")]
    provider: String,
    #[serde(rename = "modelID")]
    model: String,
}

fn read_hidden_models() -> Result<BTreeSet<ModelPair>> {
    let Some(base) = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    else {
        return Ok(BTreeSet::new());
    };
    let path = base.join("openchamber/settings.json");
    match fs::read(path) {
        Ok(content) => parse_hidden_models(&content),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(_) => bail!(OPENCHAMBER_SETTINGS_ERROR),
    }
}

fn parse_hidden_models(content: &[u8]) -> Result<BTreeSet<ModelPair>> {
    let redacted = |_| anyhow::anyhow!(OPENCHAMBER_SETTINGS_ERROR);
    let mut settings: serde_json::Map<String, Value> =
        serde_json::from_slice(content).map_err(redacted)?;
    let Some(hidden) = settings.remove("hiddenModels") else {
        return Ok(BTreeSet::new());
    };
    let entries: Vec<serde_json::Map<String, Value>> =
        serde_json::from_value(hidden).map_err(redacted)?;
    entries.into_iter().map(parse_hidden_model).collect()
}

fn parse_hidden_model(entry: serde_json::Map<String, Value>) -> Result<ModelPair> {
    let pair: ModelPair = serde_json::from_value(Value::Object(entry))
        .map_err(|_| anyhow::anyhow!(OPENCHAMBER_SETTINGS_ERROR))?;
    ensure!(
        !pair.provider.is_empty()
            && !pair.provider.contains(char::is_whitespace)
            && valid_model_id(&pair.model),
        OPENCHAMBER_SETTINGS_ERROR
    );
    Ok(pair)
}

pub fn catalog_view(catalog: &Catalog) -> Value {
    let mut output = json!({"catalog": catalog, "hiddenModels": []});
    if let Some(routes) = catalog.get("opencode") {
        match read_hidden_models() {
            Ok(hidden) => output["hiddenModels"] = json!(catalog_hidden_models(routes, hidden)),
            Err(_) => {
                return json!({"catalog": catalog, "openCodeVisibilityError": OPENCHAMBER_SETTINGS_ERROR});
            }
        }
    }
    output
}

fn catalog_hidden_models(
    routes: &BTreeMap<String, Route>,
    hidden: BTreeSet<ModelPair>,
) -> Vec<ModelPair> {
    let choices = routes.values().flat_map(|route| &route.choices);
    let known = choices
        .map(|choice| (&choice.provider, &choice.model))
        .collect::<BTreeSet<_>>();
    hidden
        .into_iter()
        .filter(|pair| known.contains(&(&pair.provider, &pair.model)))
        .collect()
}

#[derive(Debug)]
pub struct NoEligibleModel {
    pub profile_ids: Vec<String>,
    pub alternatives: Vec<Value>,
}

impl std::fmt::Display for NoEligibleModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no eligible model")
    }
}
impl std::error::Error for NoEligibleModel {}

pub struct Scope {
    pub client: String,
    pub session: String,
    pub task: String,
    pub role: String,
    pub repo: String,
}
impl Scope {
    fn session_key(&self) -> String {
        session_key(&self.client, &self.repo, &self.session)
    }
    fn key(&self) -> String {
        json!([self.session_key(), self.task]).to_string()
    }
}

pub fn session_key(client: &str, repo: &str, session: &str) -> String {
    json!([client, repo, session]).to_string()
}

pub fn init(db: &Connection) -> Result<()> {
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    let tx = rusqlite::Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    initialize_schema(&tx)?;
    tx.execute_batch("CREATE INDEX IF NOT EXISTS by_session ON attempts(session);")?;
    tx.commit()?;
    Ok(())
}

fn initialize_schema(tx: &Connection) -> Result<()> {
    if has_legacy_schema(tx)? {
        migrate_legacy_schema(tx)
    } else {
        create_schema(tx)
    }
}

fn has_legacy_schema(tx: &Connection) -> Result<bool> {
    // Only the original schema proves that a blocked result predates the upgrade.
    Ok(tx.query_row(
        "SELECT count(*)=8 AND group_concat(name, ',')='task,session,role,n,model,provider,token,result'
         AND EXISTS (SELECT 1 FROM pragma_index_list('attempts') AS idx WHERE origin='u'
            AND (SELECT group_concat(name, ',') FROM pragma_index_info(idx.name))='task,model')
         FROM pragma_table_info('attempts')",
        [],
        |row| row.get(0),
    )?)
}

fn migrate_legacy_schema(tx: &Connection) -> Result<()> {
    tx.execute_batch("ALTER TABLE attempts RENAME TO legacy_attempts")?;
    create_schema(tx)?;
    tx.execute_batch(
        "INSERT INTO legacy_blocks(token)
        SELECT token FROM legacy_attempts WHERE result='blocked' AND trim(token)<>'';
        INSERT INTO attempts(task,session,role,n,model,provider,token,result)
        SELECT task,session,role,n,model,provider,token,result FROM legacy_attempts;
        DROP TABLE legacy_attempts;",
    )?;
    Ok(())
}

fn create_schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS legacy_blocks (
            token TEXT PRIMARY KEY NOT NULL, cause TEXT, evidence TEXT);
        CREATE TABLE IF NOT EXISTS attempts (
        task TEXT, session TEXT, role TEXT, n INTEGER, model TEXT, provider TEXT,
        token TEXT UNIQUE DEFAULT (lower(hex(randomblob(16)))), result TEXT DEFAULT 'pending',
        evidence TEXT, PRIMARY KEY(task,n));
        CREATE TABLE IF NOT EXISTS terminal_corrections (
            task TEXT NOT NULL, n INTEGER NOT NULL,
            cause TEXT NOT NULL CHECK(cause='erroneous_classification'),
            supervisor_id INTEGER NOT NULL, evidence_id INTEGER NOT NULL,
            recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            PRIMARY KEY(task,n));
        CREATE TABLE IF NOT EXISTS supervisor_checkpoints (
            session TEXT PRIMARY KEY NOT NULL,
            version INTEGER NOT NULL CHECK(version > 0),
            checkpoint TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS dispatch_claims (
            token TEXT PRIMARY KEY NOT NULL,
            profile TEXT NOT NULL,
            claimed INTEGER NOT NULL DEFAULT 0,
            worker_session TEXT UNIQUE);
        CREATE TABLE IF NOT EXISTS supervisor_workers (
            token TEXT PRIMARY KEY NOT NULL,
            parent_session TEXT NOT NULL,
            worker_session TEXT NOT NULL,
            UNIQUE(parent_session,worker_session));",
    )?;
    Ok(())
}

pub fn status(db: &Connection, s: &Scope) -> Result<Vec<Value>> {
    history(db, s, false)
}

fn history(db: &Connection, s: &Scope, include_corrections: bool) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(
        "SELECT a.n,role,model,token,result,coalesce(a.evidence,b.evidence),b.cause,b.token IS NOT NULL,
           EXISTS(SELECT 1 FROM terminal_corrections c WHERE c.task=a.task AND c.n=a.n),provider,
           d.claimed,coalesce(d.worker_session,w.worker_session)
         FROM attempts a LEFT JOIN legacy_blocks b USING(token)
         LEFT JOIN dispatch_claims d USING(token)
         LEFT JOIN supervisor_workers w USING(token) WHERE a.task=? ORDER BY a.n",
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
        if include_corrections {
            item["provider"] = json!(r.get::<_, Option<String>>(9)?);
            if r.get::<_,bool>(8)? {
                item["terminal_correction"] = json!(true);
            }
        }
        if let Some(claimed) = r.get::<_, Option<bool>>(10)? {
            item["dispatch"] = dispatch_state(claimed, r.get(11)?);
        }
        Ok(item)
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn dispatch_state(claimed: bool, worker_session: Option<String>) -> Value {
    let mut state = json!({"claimed": claimed});
    if let Some(worker_session) = worker_session {
        state["worker_session"] = json!(worker_session);
    }
    state
}

/// Read correction attestations for one exact task scope, without private evidence or tokens.
pub fn terminal_correction_history(db: &Connection, s: &Scope) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(
        "SELECT a.role,a.n,c.cause,c.recorded_at,c.supervisor_id,c.evidence_id
         FROM attempts a LEFT JOIN terminal_corrections c ON c.task=a.task AND c.n=a.n
         WHERE a.task=? AND a.session=? ORDER BY a.n",
    )?;
    let mut rows = stmt.query(params![s.key(), s.session_key()])?;
    let mut history = Vec::new();
    while let Some(row) = rows.next()? {
        ensure!(row.get::<_, String>(0)? == s.role, "role mismatch");
        if let Some(cause) = row.get::<_, Option<String>>(2)? {
            history.push(json!({
                "attempt": row.get::<_, i64>(1)?,
                "cause": cause,
                "recorded_at": row.get::<_, String>(3)?,
                "supervisor_id": row.get::<_, u32>(4)?,
                "evidence_id": row.get::<_, u32>(5)?,
            }));
        }
    }
    Ok(history)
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

/// Attest to a per-attempt decision made and checked by the trusted supervisor.
/// The IDs refer to records maintained outside the router, not authenticated identities.
/// The evidence record must contain the explicit user approval for this exact attempt.
pub struct TerminalCorrection<'a> {
    pub token: &'a str,
    pub cause: &'a str,
    pub supervisor_id: std::num::NonZeroU32,
    pub evidence_id: std::num::NonZeroU32,
    pub approved: bool,
    pub terminated: bool,
    pub effects_checked: bool,
}

pub fn correct_terminal(
    db: &mut Connection,
    s: &Scope,
    input: TerminalCorrection<'_>,
) -> Result<Value> {
    ensure!(input.approved, "explicit recovery approval required");
    ensure!(
        input.terminated && input.effects_checked,
        "confirm termination and check effects first"
    );
    ensure!(
        input.cause == "erroneous_classification",
        "invalid terminal correction cause"
    );
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let key = s.key();
    let (n, eligible): (i64, bool) = tx
        .query_row(
            "SELECT n, result='blocked_terminal' AND evidence IS NULL FROM attempts
             WHERE task=? AND session=? AND role=? AND token=?",
            params![key, s.session_key(), s.role, input.token],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| anyhow::anyhow!("reservation not resumable"))?;
    let receipt = json!({"corrected": true, "attempt": n});
    let attribution = (input.supervisor_id.get(), input.evidence_id.get());
    let recorded: Option<(String, u32, u32)> = tx
        .query_row(
            "SELECT cause,supervisor_id,evidence_id FROM terminal_corrections WHERE task=? AND n=?",
            params![key, n],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((cause, supervisor_id, evidence_id)) = recorded {
        ensure!(
            cause == input.cause && (supervisor_id, evidence_id) == attribution,
            "conflicting terminal correction"
        );
        return Ok(receipt);
    }

    let history = history(&tx, s, true)?;
    ensure!(history.len() < 3, "launch budget exhausted");
    let (last, prior) = history
        .split_last()
        .ok_or_else(|| anyhow::anyhow!("reservation not resumable"))?;
    ensure!(
        eligible
            && n == i64::try_from(history.len())?
            && last["attempt"] == n
            && prior.iter().all(|a| a["role"] == s.role && retryable(a)),
        "reservation not resumable"
    );
    tx.execute(
        "INSERT INTO terminal_corrections(task,n,cause,supervisor_id,evidence_id) VALUES(?,?,?,?,?)",
        params![key, n, input.cause, attribution.0, attribution.1],
    )?;
    tx.commit()?;
    Ok(receipt)
}

fn terminal_corrected(a: &Value) -> bool {
    a["result"] == "blocked_terminal" && a["terminal_correction"] == true
}

fn retryable(a: &Value) -> bool {
    resumed(a) || technical(a) || terminal_corrected(a)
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

fn selection_hidden_models(client: &str) -> Result<BTreeSet<ModelPair>> {
    match client {
        "opencode" => read_hidden_models(),
        _ => Ok(BTreeSet::new()),
    }
}

pub fn select(
    db: &mut Connection,
    s: &Scope,
    route: &Route,
    available: &[String],
    reserve: bool,
    reconciled: bool,
) -> Result<Value> {
    select_with_dispatch(db, s, route, available, reserve, reconciled, false)
}

pub fn select_with_dispatch(
    db: &mut Connection,
    s: &Scope,
    route: &Route,
    available: &[String],
    reserve: bool,
    reconciled: bool,
    dispatch_managed: bool,
) -> Result<Value> {
    if dispatch_managed {
        ensure!(reserve, "dispatch_managed requires reserve");
        ensure_dispatch_scope(s)?;
    }
    let dispatch = dispatch_managed.then_some(Dispatch::NativeClaim);
    select_attempt(db, s, route, available, reserve, reconciled, dispatch)
}

#[derive(Clone, Copy)]
enum Dispatch {
    NativeClaim,
    Supervisor,
}

pub fn prepare_dispatch(
    db: &mut Connection,
    s: &Scope,
    route: &Route,
    available: &[String],
    reconciled: bool,
) -> Result<Value> {
    let dispatch = if native_dispatch_scope(s) {
        Dispatch::NativeClaim
    } else {
        Dispatch::Supervisor
    };
    let mut receipt = select_attempt(db, s, route, available, true, reconciled, Some(dispatch))?;
    if matches!(dispatch, Dispatch::NativeClaim) {
        let marker = json!({
            "repo": s.repo, "task": s.task, "role": s.role, "attempt": receipt["attempt"]
        });
        receipt["dispatch_header"] = json!(format!("ANTDEV_DISPATCH {marker}"));
    }
    Ok(receipt)
}

fn select_attempt(
    db: &mut Connection,
    s: &Scope,
    route: &Route,
    available: &[String],
    reserve: bool,
    reconciled: bool,
    dispatch: Option<Dispatch>,
) -> Result<Value> {
    let hidden = selection_hidden_models(&s.client)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let history = history(&tx, s, true)?;
    ensure_selection_retryable(&history, s, reserve, reconciled)?;
    let c = eligible_choice(&tx, s, route, available, &history, &hidden)?;
    let out = selection_receipt(&tx, s, c, history.len(), reserve, dispatch)?;
    tx.commit()?;
    Ok(out)
}

fn selection_receipt(
    tx: &Connection,
    s: &Scope,
    c: &Choice,
    prior_attempts: usize,
    reserve: bool,
    dispatch: Option<Dispatch>,
) -> Result<Value> {
    let n = i64::try_from(prior_attempts)? + 1;
    let mut out = serde_json::to_value(c)?;
    out["attempt"] = json!(n);
    if reserve {
        let token: String = tx.query_row(
            "INSERT INTO attempts(task,session,role,n,model,provider)
            VALUES(?,?,?,?,?,?) RETURNING token",
            params![s.key(), s.session_key(), s.role, n, c.model, c.provider],
            |r| r.get(0),
        )?;
        if let Some(dispatch) = dispatch {
            tx.execute(
                "INSERT INTO dispatch_claims(token,profile,claimed) VALUES(?,?,?)",
                params![token, c.profile, matches!(dispatch, Dispatch::Supervisor)],
            )?;
        }
        out["token"] = json!(token);
    }
    Ok(out)
}

fn ensure_selection_retryable(
    history: &[Value],
    s: &Scope,
    reserve: bool,
    reconciled: bool,
) -> Result<()> {
    ensure!(history.len() < 3, "launch budget exhausted");
    for a in history {
        ensure!(a["role"] == s.role, "role mismatch");
        ensure!(retryable(a), "pending or terminal task");
    }
    ensure!(
        !reserve
            || history.is_empty()
            || reconciled
            || history
                .last()
                .is_some_and(|a| resumed(a) || terminal_corrected(a)),
        "reconcile prior effects first"
    );
    Ok(())
}

fn eligible_choice<'a>(
    tx: &Connection,
    s: &Scope,
    route: &'a Route,
    available: &[String],
    history: &[Value],
    hidden: &BTreeSet<ModelPair>,
) -> Result<&'a Choice> {
    for c in &route.choices {
        if c.is_hidden(hidden) || !available.contains(&c.model) {
            continue;
        }
        let legacy = c.legacy_model(&s.client);
        if history.iter().any(|a| {
            technical(a)
                && (a["model"] == c.model || (a["model"] == legacy && a["provider"] == c.provider))
        }) || quarantined(tx, s, c, legacy)?
        {
            continue;
        }
        return Ok(c);
    }
    let profile_ids = available
        .iter()
        .filter(|id| {
            route
                .choices
                .iter()
                .any(|c| c.profile == **id && c.model != **id)
        })
        .cloned()
        .collect();
    let mut alternatives = Vec::new();
    for c in &route.choices {
        let legacy = c.legacy_model(&s.client);
        let attempted = history.iter().any(|a| {
            technical(a)
                && (a["model"] == c.model || (a["model"] == legacy && a["provider"] == c.provider))
        });
        alternatives.push(
            json!({"profile": c.profile, "model": c.model, "provider": c.provider,
            "available": available.contains(&c.model), "hidden": c.is_hidden(hidden),
            "previouslyFailed": attempted, "quarantined": quarantined(tx, s, c, legacy)?}),
        );
    }
    Err(NoEligibleModel {
        profile_ids,
        alternatives,
    }
    .into())
}

fn quarantined(tx: &Connection, s: &Scope, c: &Choice, legacy: &str) -> Result<bool> {
    let legacy_glm = (s.client == "opencode").then_some(LEGACY_GLM);
    Ok(tx.query_row(
        "SELECT count(*) FILTER(WHERE model=?1 OR (model=?2 AND provider=?3))>=2 OR
         count(DISTINCT CASE WHEN provider=?5 AND model=?6 THEN ?7 ELSE model END)
             FILTER(WHERE provider=?3 AND result='rate-limit')>=2
         FROM attempts WHERE session=?4 AND result IN ('provider-error','timeout','rate-limit','unavailable')",
        params![c.model, legacy, c.provider, s.session_key(), COPILOT, legacy_glm, FULL_GLM],
        |r| r.get(0),
    )?)
}

fn native_dispatch_scope(s: &Scope) -> bool {
    s.client == "opencode" && matches!(s.role.as_str(), "c0" | "c1" | "c2" | "c3")
}

fn ensure_dispatch_scope(s: &Scope) -> Result<()> {
    ensure!(
        native_dispatch_scope(s),
        "dispatch requires an OpenCode development scope"
    );
    Ok(())
}

pub fn claim_dispatch(
    db: &mut Connection,
    s: &Scope,
    attempt: u32,
    token: Option<&str>,
    profile: &str,
) -> Result<Value> {
    ensure_dispatch_scope(s)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let reservation = pending_dispatch(&tx, s, attempt, token)?;
    let claimed = tx
        .query_row(
            "UPDATE dispatch_claims SET claimed=1 WHERE token=?1 AND profile=?2 AND claimed=0
             RETURNING claimed",
            params![reservation, profile],
            |row| row.get::<_, bool>(0),
        )
        .optional()?;
    let claimed = match claimed {
        Some(claimed) => claimed,
        None => {
            ensure!(
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM dispatch_claims WHERE token=?1 AND profile=?2)",
                    params![reservation, profile],
                    |row| row.get::<_, bool>(0),
                )?,
                "dispatch profile mismatch"
            );
            false
        }
    };
    tx.commit()?;
    Ok(json!({"attempt": attempt, "claimed": claimed}))
}

pub fn bind_worker(
    db: &mut Connection,
    s: &Scope,
    attempt: u32,
    token: Option<&str>,
    worker_session: &str,
) -> Result<Value> {
    ensure_dispatch_scope(s)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let receipt = bind_claimed_worker(&tx, s, attempt, token, worker_session)?;
    tx.commit()?;
    Ok(receipt)
}

pub fn confirm_dispatch(
    db: &mut Connection,
    s: &Scope,
    attempt: u32,
    token: &str,
    worker_session: &str,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut receipt = bind_claimed_worker(&tx, s, attempt, Some(token), worker_session)?;
    receipt["attempts"] = json!(status(&tx, s)?);
    tx.commit()?;
    Ok(receipt)
}

fn bind_claimed_worker(
    tx: &Connection,
    s: &Scope,
    attempt: u32,
    token: Option<&str>,
    worker_session: &str,
) -> Result<Value> {
    ensure!(
        !worker_session.trim().is_empty() && worker_session != s.session,
        "invalid worker session"
    );
    let reservation = pending_dispatch(tx, s, attempt, token)?;
    let changed = if native_dispatch_scope(s) {
        bind_native_worker(tx, &reservation, worker_session)?
    } else {
        bind_supervisor_worker(tx, s, &reservation, worker_session)?
    };
    ensure!(
        changed == 1,
        "dispatch claim unavailable or worker binding conflicts"
    );
    Ok(json!({"attempt": attempt, "worker_session": worker_session}))
}

fn bind_native_worker(db: &Connection, token: &str, worker_session: &str) -> Result<usize> {
    Ok(db.execute(
        "UPDATE dispatch_claims SET worker_session=?2 WHERE token=?1 AND claimed=1
         AND (worker_session IS NULL OR worker_session=?2)
         AND NOT EXISTS(SELECT 1 FROM dispatch_claims WHERE worker_session=?2 AND token<>?1)",
        params![token, worker_session],
    )?)
}

fn bind_supervisor_worker(
    db: &Connection,
    s: &Scope,
    token: &str,
    worker_session: &str,
) -> Result<usize> {
    let parent_session = json!([s.client, s.session]).to_string();
    Ok(db.execute(
        "INSERT INTO supervisor_workers(token,parent_session,worker_session)
         SELECT ?1,?2,?3 WHERE EXISTS (
             SELECT 1 FROM dispatch_claims WHERE token=?1 AND claimed=1)
         AND NOT EXISTS (
             SELECT 1 FROM supervisor_workers WHERE parent_session=?2 AND worker_session=?3 AND token<>?1)
         ON CONFLICT(token) DO UPDATE SET worker_session=excluded.worker_session
         WHERE supervisor_workers.worker_session=excluded.worker_session",
        params![token, parent_session, worker_session],
    )?)
}

fn pending_dispatch(
    db: &Connection,
    s: &Scope,
    attempt: u32,
    token: Option<&str>,
) -> Result<String> {
    db.query_row(
        "SELECT a.token FROM attempts a JOIN dispatch_claims d USING(token)
         WHERE a.task=?1 AND a.session=?2 AND a.role=?3 AND a.n=?4 AND a.result='pending'
         AND (?5 IS NULL OR a.token=?5)",
        params![s.key(), s.session_key(), s.role, attempt, token],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| anyhow::anyhow!("unknown or closed managed reservation"))
}

pub fn complete_assignment(
    db: &mut Connection,
    s: &Scope,
    token: &str,
    result: &str,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut receipt = report(&tx, s, token, result)?;
    receipt["attempts"] = json!(status(&tx, s)?);
    tx.commit()?;
    Ok(receipt)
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
        "UPDATE attempts SET result=?1 WHERE task=?2 AND role=?3 AND token=?4 AND result='pending'
         AND (?1<>'success' OR NOT EXISTS(
             SELECT 1 FROM dispatch_claims d LEFT JOIN supervisor_workers w USING(token)
             WHERE d.token=?4 AND coalesce(d.worker_session,w.worker_session) IS NULL))",
        params![result, s.key(), s.role, token],
    )?;
    ensure!(changed == 1, "unknown or closed reservation");
    Ok(json!({"result":result}))
}
