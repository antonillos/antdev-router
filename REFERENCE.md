# antdev-router reference

A local Rust CLI and library for deterministic model selection in OpenCode and Codex. The supervisor supplies eligible models, launches the selected profile and reports the outcome. The router never calls a model, starts a worker, changes permissions or edits client configuration.

## Install

From a checkout with current stable Rust and a C compiler for bundled SQLite:

```sh
./install.sh
antdev-router doctor
```

The script builds from the checkout using `Cargo.lock` and installs to Cargo's bin directory (typically `~/.cargo/bin`). Add that directory to PATH in each client. Use `./install.sh --root /path/to/prefix` to install into a different prefix. Alternatively install from Git with `cargo install --git https://github.com/antonillos/antdev-router --locked`. The [skills](https://github.com/antonillos/antonillos-skills) describe the supervisor workflow. The CLI works independently. By default, `./install.sh` registers the `antdev-router` MCP entry in each installed client using the absolute binary path. It updates that entry on reinstall. Put `--no-mcp` first to skip registration and use Cargo’s native installation settings.

## Try it locally

Use an isolated database for this example. The example uses simulated outcomes. In real work report only verified results.

```bash
db=$(mktemp -d)/demo.sqlite
scope=(--client opencode --session demo --repo "$PWD" --task commit-1 --role commit)
models=gpt-6.1-terra,gpt-6.2-sol
antdev-router --db "$db" select "${scope[@]}" --available "$models"
choice=$(antdev-router --db "$db" select "${scope[@]}" --available "$models" --reserve)
echo "$choice"
token=$(printf '%s' "$choice" | jq -r .token)
antdev-router --db "$db" report "${scope[@]}" --token "$token" --result provider-error
antdev-router --db "$db" status "${scope[@]}"
# Only after checking termination and reconciling partial effects:
antdev-router --db "$db" select "${scope[@]}" --available "$models" --reserve --reconciled
```

The example uses jq to extract the reservation token. The first selection previews Terra without reserving it. Only a successful reservation authorizes a launch under the caller's existing permissions. The final selection reserves Sol. Report that reservation with its own token when done.

## Policy

- Use the same canonical checkout path, client, parent session ID and stable task ID across retries and restarts. IDs must be opaque and contain no secrets. A task cannot switch roles. Separate sessions and checkouts have independent budgets.
- [routing.toml](config/routing.toml) is embedded at build time. Pass `--config PATH` for a trusted replacement. Supply a comma-separated allowlist of verified model IDs matching the catalog, without provider paths or effort suffixes. Verify the provider, profile and effort separately. Do not mix providers under one model ID. Available roles are `commit`, `c0` through `c3`, and `synthesis`. Pinned jobs and tighter role limits take priority.
- OpenCode signing prefers Terra, Sol, Luna (`github-copilot/gpt-6-luna#high`), then GLM. GLM is eligible when earlier choices are unavailable and the task still has budget. The default catalog is embedded, so reinstall the binary and restart running MCP clients to load updates.
- Each task has at most three reservations. SQLite serializes selection and reservation. A pending attempt blocks another launch even after a crash. Recover its token with status. Do not report a timeout from silence alone. Never clear a pending reservation without reconciling the worker and any external effects.
- Report `success`, `blocked_terminal` or legacy `blocked` to close the task. Use `blocked_terminal` for denials, cancellation, signing errors and non-retryable failures. Technical results are `provider-error`, `timeout`, `unavailable` and `rate-limit`. A retry requires `--reconciled`, an assertion by the caller. Respect provider cooldowns and exclude affected candidates.
- Report or reconcile `blocked_recoverable` only for stale review evidence or a required review. The supervisor classifies the stop. Denials, cancellation, signing failures and other definitive stops must stay terminal. After correcting the review, confirming termination and checking effects, run `antdev-router --db "$db" resume "${scope[@]}" --token "$token" --terminated --effects-checked --evidence "Reviewed the current revision"`. Only the latest recoverable token can resume, once, before the third launch. Status retains the result and adds `evidence`. Resume grants no permissions and consumes no launch. Select and reserve normally without `--reconciled` for this correction. The same eligible model can return without a provider penalty. All prior launches and technical exclusions still count.
- First access upgrades legacy SQLite tables transactionally, preserving tokens and results. Upgrade all clients sharing a database together.

- Skip models with prior technical failures on this task. Two technical failures quarantine a model for the session within this client and checkout. Rate limits on two distinct models of one provider quarantine that provider. No eligible choice means stop. The router cannot enforce a launch outside this protocol.
- State lives in `$XDG_STATE_HOME/antdev-router/attempts.sqlite` or `~/.local/state/antdev-router/attempts.sqlite`. Keep it local and private. Use the same absolute database path on every call. Reservations reject temporary and in-memory databases because a new process would lose the pending token. It stores identifiers, paths, models, providers, tokens, results and correction summaries. Keep prompts and secrets out of summaries. History persists until explicitly removed outside the CLI.
- Commands print JSON on success. Check exit status before parsing. Runtime errors return nonzero with JSON on stderr. Argument errors show CLI usage. Doctor validates the catalog and initializes an in-memory schema. It does not probe providers or client registrations.

### Recover a pre-upgrade review block

Only a `blocked` result already present in the original SQLite schema at migration receives `legacy_blocked: true` in status. New reports, pending attempts closed after migration and previously migrated records without provenance stay ineligible. Never infer eligibility from a token, timestamp or result alone.

The supervisor must verify the original cause and the completed correction against independent records, confirm termination, check effects and obtain explicit user approval for this specific attempt. Stop on uncertainty, denial, cancellation, signing failure or any other definitive stop. Use `stale_review` for outdated evidence or `missing_review` for a required review that was missing. Summarize both the original cause and the fix without secrets.

```bash
antdev-router --db "$db" recover-legacy "${scope[@]}" --token "$token" \
  --terminated --effects-checked --approved --cause missing_review \
  --evidence "Original handoff lacked review. Reviewed the current revision."
```

The router checks migration provenance, original scope, latest token, remaining budget, true flags, allowed cause and nonblank evidence. It cannot authenticate approval or verify the supervisor's factual claims from a historical `blocked` result. Recovery atomically records `cause` and `evidence` once, preserving the original result. Proceed directly to normal select and reserve without resume or a new task. The same eligible model may return. All launch counts, technical exclusions and permission boundaries remain in force.

## MCP server

Launch the stdio server with `antdev-router mcp`. The client sends MCP requests on stdin and reads protocol messages on stdout. Tool results use `structuredContent`. The server does not launch or monitor workers.

For a separate database or catalog, put `--db /absolute/path/to/attempts.sqlite` or `--config /absolute/path/to/routing.toml` in the server command. The CLI and MCP share reservations when they use the same persistent database and scope. Tools do not accept database or catalog paths. Use the same catalog for both interfaces. Keep the database and stdio connection private.

All scoped tools take this `scope` object:

```json
{"client":"codex","session":"demo","repo":"/absolute/checkout","task":"work-1","role":"c2"}
```

The repository must be an existing absolute directory. The server canonicalizes it. The task and session IDs must be nonempty and contain no secrets.

| Tool | Arguments | Structured result |
| --- | --- | --- |
| `route_select` | `scope`, `available` (array of model IDs), optional `reserve` and `reconciled` (both default to false) | `profile`, `model`, `effort`, `provider`, `attempt`, and `token` only for a reservation |
| `route_report` | `scope`, `token`, `result` | `{"result":"success"}` for a successful worker outcome |
| `route_status` | `scope` | `{"attempts":[...]}` in attempt order. Entries contain `attempt`, `role`, `model`, `token` and `result`. |
| `route_reconcile` | `scope`, `token`, `result`, `terminated: true`, `effects_checked: true` | `{"result":"provider-error"}` for a confirmed provider failure |
| `route_recover_legacy` | Original `scope`, `token`, `terminated: true`, `effects_checked: true`, `approved: true`, `cause` (`stale_review` or `missing_review`), nonblank `evidence` string | `{"recovered":true}` |
| `route_resume` | Original `scope`, `token`, `terminated: true`, `effects_checked: true`, nonblank `evidence` string | `{"resumed":true}` |
| `route_catalog` | `{}` | `{"catalog":{...}}` with clients, roles and ordered choices |
| `route_doctor` | `{}` | `version`, `clients` and `storage: "ok"` |

For example, call `route_select` with these arguments to preview a choice:

```json
{"scope":{"client":"codex","session":"demo","repo":"/absolute/checkout","task":"work-1","role":"c2"},"available":["gpt-6.1-terra","gpt-6.2-sol"]}
```

The default catalog returns:

```json
{"model":"gpt-6.1-terra","profile":"antdev_worker","effort":"low","provider":"openai","attempt":1}
```

Call again with `reserve: true` before launch. Report each reservation once with its token. Valid results are `success`, `blocked`, `blocked_terminal`, `blocked_recoverable`, `provider-error`, `timeout`, `unavailable` and `rate-limit`. After a supervisor restart, use status to recover a pending token. Reconcile only after confirming worker termination and checking external effects. Reconciliation records an outcome for the existing attempt. It never resets the attempt budget or creates a new reservation. After a confirmed technical result and reconciliation of prior effects, use `reserve: true` and `reconciled: true` to reserve a retry.

Tool failures set `isError: true` with `structuredContent` containing a stable `code` and a human-readable `message`. Codes are `invalid_arguments`, `unknown_tool`, `unknown_route`, `role_mismatch`, `budget_exhausted`, `task_not_retryable`, `reconciliation_required`, `reservation_not_pending`, `no_eligible_model` and `storage_error`. Protocol errors use normal MCP JSON-RPC errors.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
python3 tools/crap/test_check.py
```

The [Verify workflow](.github/workflows/verify.yml) runs tests, dependency checks and the CRAP gate on GitHub Actions. For local Rust verification through Cargo MCP, call `cargo_verify` with the absolute checkout path and `locked: true`, `deny_warnings: true` and `crap: true`.

CRAP combines cyclomatic complexity with line coverage. The gate permits at most three functions with a score above 8. CI rejects increases to the budget compared with the base commit and uploads the JSON report.

Licensed under MIT.
