use antdev_router::{Catalog, session_key};
use anyhow::{Context, Result, ensure};
use rmcp::schemars::{self, JsonSchema};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

const MAX_PAYLOAD_BYTES: usize = 8192;
const MAX_FIELD_BYTES: usize = 512;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CheckpointScope {
    client: String,
    repo: PathBuf,
    session: String,
}

impl CheckpointScope {
    fn resolve(self, catalog: &Catalog) -> Result<String> {
        ensure!(valid_field(&self.session), "invalid checkpoint scope");
        ensure!(catalog.contains_key(&self.client), "unknown route");
        ensure!(self.repo.is_absolute(), "repository path must be absolute");
        let repo = self
            .repo
            .canonicalize()
            .context("invalid repository path")?;
        ensure!(repo.is_dir(), "invalid repository path");
        let repo = repo.to_str().context("non UTF-8 path")?;
        Ok(session_key(&self.client, repo, &self.session))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CheckpointLookup {
    scope: CheckpointScope,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CheckpointSave {
    scope: CheckpointScope,
    expected_version: u32,
    checkpoint: Checkpoint,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    #[serde(skip_serializing_if = "Option::is_none")]
    delegation_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    denial_scope: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    runtime_identity: Option<RuntimeIdentity>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    authorization_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    decision_refs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<Worktree>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    progress: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending_checks: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    assignments: Vec<Assignment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivery: Option<Delivery>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RuntimeIdentity {
    version: String,
    revision: Option<String>,
    skills_fingerprint: Option<String>,
    capabilities_version: u32,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Worktree {
    path: String,
    head: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Assignment {
    task: String,
    role: String,
    attempt: NonZeroU32,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Delivery {
    kind: String,
    destination: String,
}

fn valid_field(field: &str) -> bool {
    field.len() <= MAX_FIELD_BYTES
        && !field.trim().is_empty()
        && !field.chars().any(char::is_control)
}

impl Checkpoint {
    fn encode(&self) -> Result<String> {
        let checkpoint = serde_json::to_string(self)?;
        ensure!(
            checkpoint.len() <= MAX_PAYLOAD_BYTES,
            "invalid checkpoint data"
        );
        ensure!(self.fields().all(valid_field), "invalid checkpoint data");
        ensure!(
            self.worktree
                .as_ref()
                .is_none_or(|worktree| Path::new(&worktree.path).is_absolute()),
            "invalid checkpoint data"
        );
        Ok(checkpoint)
    }

    fn fields(&self) -> impl Iterator<Item = &str> {
        self.delegation_mode
            .iter()
            .map(String::as_str)
            .chain(self.denial_scope.iter().map(String::as_str))
            .chain(self.runtime_identity.iter().flat_map(|identity| {
                std::iter::once(identity.version.as_str())
                    .chain(identity.revision.as_deref())
                    .chain(identity.skills_fingerprint.as_deref())
            }))
            .chain(self.authorization_refs.iter().map(String::as_str))
            .chain(self.decision_refs.iter().map(String::as_str))
            .chain(self.progress.iter().map(String::as_str))
            .chain(self.pending_checks.iter().map(String::as_str))
            .chain(self.worktree.iter().flat_map(|worktree| {
                [worktree.path.as_str(), worktree.head.as_str()]
                    .into_iter()
                    .chain(worktree.snapshot.as_deref())
            }))
            .chain(
                self.assignments
                    .iter()
                    .flat_map(|assignment| [assignment.task.as_str(), assignment.role.as_str()]),
            )
            .chain(
                self.delivery
                    .iter()
                    .flat_map(|delivery| [delivery.kind.as_str(), delivery.destination.as_str()]),
            )
    }
}

pub(super) fn save(db: &Connection, catalog: &Catalog, input: CheckpointSave) -> Result<Value> {
    let key = input.scope.resolve(catalog)?;
    let checkpoint = input.checkpoint.encode()?;
    let version = input
        .expected_version
        .checked_add(1)
        .context("invalid checkpoint version")?;
    let changed = db.execute(
        "INSERT INTO supervisor_checkpoints(session,version,checkpoint)
         SELECT ?1,?2,?3 WHERE ?4=0 OR EXISTS (
             SELECT 1 FROM supervisor_checkpoints WHERE session=?1 AND version=?4)
         ON CONFLICT(session) DO UPDATE SET version=excluded.version, checkpoint=excluded.checkpoint
         WHERE supervisor_checkpoints.version=?4",
        params![key, version, checkpoint, input.expected_version],
    )?;
    ensure!(changed == 1, "stale checkpoint version");
    Ok(json!({"version": version, "checkpoint": input.checkpoint}))
}

pub(super) fn get(db: &Connection, catalog: &Catalog, input: CheckpointLookup) -> Result<Value> {
    let key = input.scope.resolve(catalog)?;
    let row: Option<(u32, String)> = db
        .query_row(
            "SELECT version,checkpoint FROM supervisor_checkpoints WHERE session=?",
            [key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((version, checkpoint)) = row else {
        return Ok(json!({"version": 0, "checkpoint": null}));
    };
    let checkpoint: Checkpoint = serde_json::from_str(&checkpoint)?;
    Ok(json!({"version": version, "checkpoint": checkpoint}))
}
