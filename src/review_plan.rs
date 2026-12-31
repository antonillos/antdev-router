use anyhow::{Result, ensure};
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::path::{Component, Path};

#[derive(
    Clone, Copy, Debug, Deserialize, Eq, JsonSchema, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Complexity {
    C0,
    C1,
    C2,
    C3,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Finding {
    id: String,
    complexity: Complexity,
    paths: Vec<String>,
    depends_on: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewRound {
    findings: Vec<Finding>,
    max_parallel: usize,
}

#[derive(Debug, Serialize)]
pub(crate) struct Assignment {
    id: String,
    finding_ids: Vec<String>,
    complexity: Complexity,
    paths: Vec<String>,
    depends_on: Vec<String>,
}

fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
        && !path.contains('\\')
}

fn overlaps(left: &[String], right: &[String]) -> bool {
    left.iter().any(|a| {
        let a = a.to_lowercase();
        right.iter().any(|b| {
            let b = b.to_lowercase();
            Path::new(&a).starts_with(&b) || Path::new(&b).starts_with(&a)
        })
    })
}

fn validate(input: &ReviewRound) -> Result<()> {
    ensure!(input.max_parallel > 0, "max_parallel must be positive");
    let mut ids = HashSet::new();
    for finding in &input.findings {
        ensure!(
            !finding.id.trim().is_empty() && ids.insert(finding.id.clone()),
            "finding IDs must be nonempty and unique"
        );
        ensure!(
            !finding.paths.is_empty() && finding.paths.iter().all(|path| valid_path(path)),
            "finding paths must be nonempty relative paths without traversal"
        );
    }
    for finding in &input.findings {
        ensure!(
            finding
                .depends_on
                .iter()
                .all(|id| ids.contains(id) && id != &finding.id),
            "finding dependencies must name other findings"
        );
    }
    Ok(())
}

fn schedule_wave(
    ready: Vec<&Finding>,
    max_parallel: usize,
    previous_wave: &[String],
) -> Vec<Assignment> {
    let mut wave: Vec<Assignment> = Vec::new();
    for finding in ready {
        if finding.complexity == Complexity::C0 {
            let other_conflict = wave.iter().any(|group| {
                group.complexity != Complexity::C0 && overlaps(&group.paths, &finding.paths)
            });
            if !other_conflict
                && let Some(group) = wave
                    .iter_mut()
                    .find(|group| group.complexity == Complexity::C0)
            {
                group.finding_ids.push(finding.id.clone());
                let paths: BTreeSet<_> =
                    group.paths.iter().chain(&finding.paths).cloned().collect();
                group.paths = paths.into_iter().collect();
                continue;
            }
        }
        if wave.len() >= max_parallel
            || wave
                .iter()
                .any(|group| overlaps(&group.paths, &finding.paths))
        {
            continue;
        }
        wave.push(Assignment {
            id: String::new(),
            finding_ids: vec![finding.id.clone()],
            complexity: finding.complexity,
            paths: finding.paths.clone(),
            depends_on: previous_wave.to_vec(),
        });
    }
    wave
}

pub(crate) fn plan(input: ReviewRound) -> Result<Vec<Assignment>> {
    validate(&input)?;

    let mut remaining: Vec<&Finding> = input.findings.iter().collect();
    let mut completed = HashSet::new();
    let mut previous_wave = Vec::new();
    let mut assignments = Vec::new();

    while !remaining.is_empty() {
        let ready: Vec<&Finding> = remaining
            .iter()
            .copied()
            .filter(|finding| finding.depends_on.iter().all(|id| completed.contains(id)))
            .collect();
        ensure!(!ready.is_empty(), "finding dependencies contain a cycle");

        let wave = schedule_wave(ready, input.max_parallel, &previous_wave);
        // Every selected assignment in this wave waits for the entire preceding wave.
        previous_wave.clear();
        for mut assignment in wave {
            assignment.id = format!("assignment-{}", assignments.len() + 1);
            previous_wave.push(assignment.id.clone());
            completed.extend(assignment.finding_ids.iter().cloned());
            assignments.push(assignment);
        }
        remaining.retain(|finding| !completed.contains(&finding.id));
    }
    Ok(assignments)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(value: serde_json::Value) -> Result<Vec<Assignment>> {
        plan(serde_json::from_value(value)?)
    }

    #[test]
    fn groups_trivial_findings_and_limits_parallel_waves() {
        let assignments = run(json!({
            "max_parallel": 2,
            "findings": [
                {"id":"a","complexity":"c0","paths":["a"],"depends_on":[]},
                {"id":"b","complexity":"c0","paths":["b"],"depends_on":[]},
                {"id":"c","complexity":"c2","paths":["c"],"depends_on":[]},
                {"id":"d","complexity":"c3","paths":["d"],"depends_on":[]}
            ]
        }))
        .unwrap();
        assert_eq!(assignments.len(), 3);
        assert_eq!(assignments[0].finding_ids, ["a", "b"]);
        assert_eq!(assignments[1].complexity, Complexity::C2);
        assert!(assignments[0].depends_on.is_empty());
        assert!(assignments[1].depends_on.is_empty());
        assert_eq!(assignments[2].depends_on, ["assignment-1", "assignment-2"]);
    }

    #[test]
    fn sequences_overlapping_paths_and_dependencies() {
        let assignments = run(json!({
            "max_parallel": 3,
            "findings": [
                {"id":"a","complexity":"c2","paths":["src"],"depends_on":[]},
                {"id":"b","complexity":"c1","paths":["src/a"],"depends_on":[]},
                {"id":"c","complexity":"c3","paths":["other"],"depends_on":["b"]}
            ]
        }))
        .unwrap();
        assert_eq!(assignments.len(), 3);
        assert_eq!(assignments[1].depends_on, ["assignment-1"]);
        assert_eq!(assignments[2].depends_on, ["assignment-2"]);
    }

    #[test]
    fn serializes_case_variants() {
        let assignments = run(json!({
            "max_parallel": 2,
            "findings": [
                {"id":"a","complexity":"c1","paths":["Src/Foo.rs"],"depends_on":[]},
                {"id":"b","complexity":"c2","paths":["src/foo.rs"],"depends_on":[]}
            ]
        }))
        .unwrap();
        assert_eq!(assignments[1].depends_on, ["assignment-1"]);
    }

    #[test]
    fn rejects_invalid_and_cyclic_input() {
        for value in [
            json!({"max_parallel":0,"findings":[]}),
            json!({"max_parallel":1,"findings":[{"id":"a","complexity":"c1","paths":["../a"],"depends_on":[]}]}),
            json!({"max_parallel":1,"findings":[{"id":"a","complexity":"c1","paths":["a"],"depends_on":["missing"]}]}),
            json!({"max_parallel":1,"findings":[
                {"id":"a","complexity":"c1","paths":["a"],"depends_on":["b"]},
                {"id":"b","complexity":"c1","paths":["b"],"depends_on":["a"]}
            ]}),
        ] {
            assert!(run(value).is_err());
        }
    }

    #[test]
    fn never_adds_overlapping_c0_path_to_another_wave_worker() {
        let assignments = run(json!({
            "max_parallel": 2,
            "findings": [
                {"id":"a","complexity":"c0","paths":["a"],"depends_on":[]},
                {"id":"b","complexity":"c2","paths":["b"],"depends_on":[]},
                {"id":"c","complexity":"c0","paths":["b/sub"],"depends_on":[]}
            ]
        }))
        .unwrap();
        assert_eq!(assignments.len(), 3);
        assert_eq!(assignments[2].depends_on, ["assignment-1", "assignment-2"]);
    }
}
