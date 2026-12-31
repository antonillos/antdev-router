# antdev-router reference

A local Rust CLI and library for deterministic model selection in OpenCode and Codex. The supervisor supplies eligible models, launches the selected profile and reports the outcome. The router never calls a model, starts a worker, changes permissions or edits client configuration.

## Install

From a checkout with current stable Rust and a C compiler for bundled SQLite:

```sh
./install.sh
antdev-router doctor
```

The script builds from the checkout using `Cargo.lock` and installs to Cargo's bin directory (typically `~/.cargo/bin`). Add that directory to PATH in each client. Use `./install.sh --root /path/to/prefix` to install into a different prefix. Alternatively install from Git with `cargo install --git https://github.com/antonillos/antdev-router --locked`. The [skills](https://github.com/antonillos/antdev) describe the supervisor workflow. The CLI works independently. By default, `./install.sh` registers the `antdev-router` MCP entry in each installed client using the absolute binary path. It updates that entry on reinstall. Put `--no-mcp` first to skip registration and use Cargo’s native installation settings.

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
- [routing.toml](config/routing.toml) is embedded at build time. Set `ANTDEV_ROUTER_CONFIG` to a trusted replacement TOML path for CLI and MCP. A `--config PATH` argument takes precedence. Routes default to `strategy = "priority"` and select the first eligible choice in catalog order. Supply a comma-separated allowlist of verified model IDs matching the catalog exactly. Omit the provider prefix and effort suffix, and keep slashes that are part of the model ID, as in `inditex/KAIA/glm-5.3-flash`. Verify the provider, profile and effort separately. Do not mix providers under one model ID. Available roles are `commit`, `c0` through `c3`, and `synthesis`. Pinned jobs and tighter role limits take priority.
- Each OpenCode preview and reservation reads `$XDG_CONFIG_HOME/openchamber/settings.json` or `~/.config/openchamber/settings.json`. Choices listed in `hiddenModels` are skipped by exact `providerID` and `modelID`. A missing file or field means no models are hidden. Invalid or unreadable settings stop OpenCode selection. Codex selection works independently of these settings.
- Run `antdev-router catalog` or call `route_catalog` to get the catalog and its hidden OpenCode model pairs. Each role contains an ordered `choices` array. If settings are invalid or unreadable, the response includes `openCodeVisibilityError` in place of `hiddenModels`. OpenCode consumers must stop on this error.
- OpenCode signing prefers Terra, Sol, Luna (`github-copilot/gpt-6-luna#high`), then GLM. GLM is eligible when earlier choices are unavailable and the task still has budget. Historical technical failures recorded against the short GLM ID still apply to the full ID. The default catalog is embedded, so reinstall the binary and restart running MCP clients to load updates.
- Each task has at most three reservations. SQLite serializes selection and reservation. A pending attempt blocks another reservation even after a crash. Recover its token with status. Do not report a timeout from silence alone. Never clear a pending reservation without reconciling the worker and any external effects.
- Report `success`, `blocked_terminal` or legacy `blocked` to close the task. Use `blocked_terminal` for denials, cancellation, signing errors and non-retryable failures. Technical results are `provider-error`, `timeout`, `unavailable` and `rate-limit`. A retry requires `--reconciled`, an assertion by the caller. Respect provider cooldowns and exclude affected candidates.
- Report or reconcile `blocked_recoverable` for stale or missing review evidence, or a supervised development worker waiting solely for a functional or technical decision within authorized scope. The supervisor classifies the stop. Denials, cancellation, signing failures and other definitive stops must stay terminal. After verifying the review or recording the explicit decision, confirming termination and checking effects, run `antdev-router --db "$db" resume "${scope[@]}" --token "$token" --terminated --effects-checked --evidence "Reviewed the current revision"`. Only the latest recoverable token can resume, once, before the third launch. Status retains the result and adds `evidence`. Resume grants no permissions and consumes no launch. Select and reserve normally without `--reconciled` for this correction. The same eligible model can return without a provider penalty. All prior launches and technical exclusions still count.
- First access upgrades legacy SQLite tables transactionally, preserving tokens and results. Upgrade all clients sharing a database together.

- Skip models with prior technical failures on this task. Two technical failures quarantine a model for the session within this client and checkout. Rate limits on two distinct models of one provider quarantine that provider. No eligible choice means stop. The router cannot enforce a launch outside this protocol.
- State lives in `$XDG_STATE_HOME/antdev-router/attempts.sqlite` or `~/.local/state/antdev-router/attempts.sqlite`. Keep it local and private. Use the same absolute database path on every call. Reservations reject temporary and in-memory databases because a new process would lose the pending token. It stores identifiers, paths, models, providers, tokens, results and correction summaries. Keep prompts and secrets out of summaries. History persists until explicitly removed outside the CLI.
- Commands print JSON on success. Check exit status before parsing. Runtime errors return nonzero with JSON on stderr. Argument errors show CLI usage. Doctor validates the catalog and initializes an in-memory schema. It does not probe providers or client registrations.

### Claim interactive OpenCode development dispatch

Use one private persistent database and the same canonical repository, parent session, task, development role (`c0` through `c3`) and attempt across selection, dispatch and reconciliation. Check for `dispatch_claims: true` in CLI `doctor` or MCP `route_doctor`. Interactive OpenCode development callers opt in with `select --reserve --dispatch-managed` or `route_select` with `reserve: true, dispatch_managed: true`. Scheduled routing, signing, Codex and existing reservations keep their normal workflow. An ordinary or pre-upgrade pending reservation cannot be claimed.

Immediately before dispatch, call `claim-dispatch` with the original scope, `--attempt N` and the selected `--profile PROFILE`. Start the worker only if the call returns `{"attempt":N,"claimed":true}`. Replays, including simultaneous calls or calls after a restart, return `claimed: false` for the same pending attempt and profile. Scope, attempt, profile and any supplied `--token` must match. Claims and bindings use the private router connection; the native caller can use the exact scope and attempt without a token. The result contains no token.

As soon as the runtime provides the actual worker session ID, run `bind-worker` with the same scope and attempt and `--worker-session ID`. The ID must be an opaque nonempty child identifier distinct from the parent session. While pending, the first binding is durable, and repeating the same binding is idempotent. A different ID or an ID bound to another reservation is rejected. Binding cannot authorize a launch. A managed success requires a binding.

Status exposes `dispatch: {"claimed":false}` before the claim and `dispatch: {"claimed":true,"worker_session":"..."}` once the worker is known. A claimed attempt without a binding may have launched a worker. If the caller is interrupted, use status and the runtime to identify the worker and check its effects. If independently verified, record its session while the attempt is pending. Reconcile only once termination or absence of a worker and external effects are confirmed. If uncertain, keep the attempt pending. A claim is never reset, and a retry follows the usual outcome and budget rules.

### Plan a review round through MCP

Call `route_plan_review_round` with unique finding IDs, complexity `c0` through `c3`, repository-relative paths, dependency finding IDs, and a positive `max_parallel`. The planner groups eligible C0 findings and keeps conflicting paths or dependent work from running concurrently. Each assignment depends on the preceding wave. Use the resulting assignments to coordinate workers after verifying scope and obtaining any required approvals. Planning leaves reservations and checkpoints untouched.

### Manage a supervised assignment through MCP

Call `route_prepare_dispatch` once immediately before a launch. It reserves a pending attempt and returns the selected profile, provider, model, effort, attempt and private token. Interactive OpenCode development receives a token-free `dispatch_header` to place as the first assignment line. The native hook must successfully claim the attempt using that header before starting the worker. Other prepared routes use the supervisor to dispatch exactly once with the returned profile, model and effort. A repeated prepare against a pending task is rejected. Recover the attempt with `route_status` and reconcile uncertain launch effects with the runtime before any retry.

Once the runtime supplies the actual worker identifier, call `route_confirm_dispatch` with the scope, attempt, token and exact `worker_session`. For Codex use the exact returned worker name, including any leading slash or parent path. An identifier can be bound only once within the same client and parent session. OpenCode native worker IDs are unique across native bindings. Confirmation preserves an identical binding while the attempt is pending and returns the updated attempt history. For interactive OpenCode development, confirmation requires the native claim.

Call `route_complete_assignment` after verifying the outcome. It records the result and returns the updated history in the same transaction. Success requires a durable worker binding for a managed reservation. A repeat completion after closure is rejected. After an interrupted operation, use status to determine what persisted. Keep a pending attempt if launch or completion effects are uncertain. The existing reconciliation, model exclusions and launch budget apply to compound calls.

### Save a supervisor checkpoint through MCP

Use `route_get_checkpoint` with `scope` containing only `client`, `repo` and `session`. The repository must resolve to an existing canonical absolute directory. An absent checkpoint returns `{"version":0,"checkpoint":null}`. Use `route_save_checkpoint` with the same scope, the last observed `expected_version`, and the complete replacement `checkpoint`. Version zero creates the first checkpoint. Successful saves increment the version and return the stored checkpoint. An intervening save returns `checkpoint_conflict`. Read the latest checkpoint and reconcile it before a new save.

Optional checkpoint fields are `authorization_refs`, `decision_refs`, `progress` and `pending_checks` (arrays of strings), `worktree` (`path`, `head`, optional `snapshot`), `assignments` (entries with `task`, `role` and positive integer `attempt`), and `delivery` (`kind` and `destination`). Unknown fields are rejected. The serialized checkpoint is limited to 8192 bytes and each string to 512 bytes. Strings must be nonblank and contain no control characters. A worktree path must be absolute. Keep checkpoints private and record only operational references and concise progress. Keep secrets, prompts and reservation tokens outside them. References require independent verification and confer no approval. Checkpoint saves are independent of attempt state.

### Recover a pre-upgrade review block

Only a `blocked` result already present in the original SQLite schema at migration receives `legacy_blocked: true` in status. New reports, pending attempts closed after migration and previously migrated records without provenance stay ineligible. Never infer eligibility from a token, timestamp or result alone.

The supervisor must verify the original cause and the completed correction against independent records, confirm termination, check effects and obtain explicit user approval for this specific attempt. Stop on uncertainty, denial, cancellation, signing failure or any other definitive stop. Use `stale_review` for outdated evidence or `missing_review` for a required review that was missing. Summarize both the original cause and the fix without secrets.

```bash
antdev-router --db "$db" recover-legacy "${scope[@]}" --token "$token" \
  --terminated --effects-checked --approved --cause missing_review \
  --evidence "Original handoff lacked review. Reviewed the current revision."
```

The router checks migration provenance, original scope, latest token, remaining budget, true flags, allowed cause and nonblank evidence. It cannot authenticate approval or verify the supervisor's factual claims from a historical `blocked` result. Recovery atomically records `cause` and `evidence` once, preserving the original result. Proceed directly to normal select and reserve without resume or a new task. The same eligible model may return. All launch counts, technical exclusions and permission boundaries remain in force.

### Correct an erroneous terminal classification

Use this operation only where the governing workflow explicitly permits it. The trusted supervisor must verify the original user authorization and that the exact action was not denied, cancelled, or blocked by a genuine signing failure. Confirm worker termination and reconcile external effects. Obtain a new explicit user dialog approval for correcting this specific attempt, with its scope and evidence. Stop if any fact is uncertain. Permission changes and newly granted permissions are not classification corrections.

```bash
antdev-router --db "$db" correct-terminal "${scope[@]}" --token "$token" \
  --cause erroneous_classification --supervisor-id 7 --evidence-id 12 \
  --approved --terminated --effects-checked
```

Both IDs are nonzero 32-bit unsigned references to private supervisor records, not permission grants or authenticated identities. The `evidence_id`, interpreted under `supervisor_id`, must identify a private record containing the explicit user approval for this exact correction attempt. It is an opaque reference, not the approval itself. Keep the supporting evidence outside the router; do not include tokens, prompts, or other sensitive data in identifiers or evidence. By submitting the three flags the supervisor asserts these checks passed. The router cannot independently verify the original event, approval, identity, termination, side effects, or truth of the attestation. It cannot protect against direct database writes or a caller falsely asserting approval.

For a new correction, only the latest matching `blocked_terminal` reservation can be corrected, before the third reservation. The transaction appends a separate event with cause, time and attribution. It changes neither the original attempt nor status output, fabricates no provider error, consumes no launch, and does not reserve one. Selection remains separate and still applies the original scope, remaining reservation budget, model exclusions and quarantines. A corrected terminal attempt does not exclude its model; a genuine technical failure on any attempt still does. An identical request for the exact original scope, role and token replays the same receipt across processes, even after later reservations exhaust the budget. That replay still requires the current catalog to contain the original client/role route and the supplied repository path to resolve to the same canonical existing directory as the original scope; CLI and MCP validate these conditions before replay. Replay does not reauthorize an action, create an event, or reserve a launch. Conflicting attribution or evidence is rejected without changing state. The receipt never includes the private token. Do not create a new task to work around a rejection.

The migration adds an empty event table transactionally and infers no provenance from old rows. Existing commands and status payloads retain their shape. The operation is available starting in 0.2.0. Deploy correction-aware binaries together and detect support through `correct-terminal --help` or MCP `tools/list`. Older binaries do not recognize the operation and still treat an original terminal result as terminal when selecting; this is not protection from older or third-party direct database writers. The new operation does not change external routing or permission policy.

### Read terminal correction history

Run `antdev-router --db "$db" terminal-correction-history "${scope[@]}"` or call `route_terminal_correction_history` with the same scope. Use the exact original client, canonical repository, session, task and role. Both interfaces return `{"corrections": [...]}` ordered by attempt; each entry contains `attempt`, `cause`, `recorded_at` (UTC, `YYYY-MM-DD HH:MM:SS`), `supervisor_id` and `evidence_id`. A scope with no corrections returns an empty array; a role mismatch for an existing task is rejected. The history is append-only through the router and remains readable after restarts, later reservations, receipt replay and removal of the role from the routing catalog. It does not include reservation tokens, original evidence, or private records, and does not change `status`. Scope matching is not caller authentication; restrict database and MCP access to trusted callers. Audit entries are supervisor attestations, not independently authenticated approvals.

For durable audit reads, supply the original canonical absolute path (`--repo` in the CLI, `scope.repo` in MCP) and enable `--exact-repo` in the CLI or top-level `"exact_repo": true` in MCP. Exact mode uses the supplied path verbatim, without checking existence or type, normalizing it, or following symlinks. Use the stored identity, not an archive path, relative path, or symlink alias. Unlike correction replay, exact historical reads do not require a current catalog route or an existing checkout, so the original path can still identify history after the repository is moved or deleted and the role is retired. Exact mode neither authenticates the caller nor modifies routing state, and does not expose reservation tokens.

Without exact mode, history still resolves existing directory aliases; if canonicalization reports a missing path, history uses the supplied absolute path verbatim.

## MCP server

Launch the stdio server with `antdev-router mcp`. The client sends MCP requests on stdin and reads protocol messages on stdout. Tool results use `structuredContent`. The server does not launch or monitor workers.

For a separate database or catalog, put `--db /absolute/path/to/attempts.sqlite` or `--config /absolute/path/to/routing.toml` in the server command. The CLI and MCP share reservations when they use the same persistent database and scope. Tools do not accept database or catalog paths. Use the same catalog for both interfaces. Keep the database and stdio connection private.

Assignment-scoped tools take this `scope` object:

```json
{"client":"codex","session":"demo","repo":"/absolute/checkout","task":"work-1","role":"c2"}
```

MCP requires an absolute repository path. The CLI accepts relative repository paths (including its default `.`), resolved from its working directory. Existing paths used for terminal correction or default history lookup must resolve to a directory and are canonicalized as usual. Canonicalization does not protect against untrusted symlinks or later filesystem changes. Only history accepts a missing path as described above; active routing and correction validation are unchanged. The task and session IDs must be nonempty and contain no secrets.

| Tool | Arguments | Structured result |
| --- | --- | --- |
| `route_plan_review_round` | `findings` (entries with `id`, `complexity`, `paths` and `depends_on`), positive `max_parallel` | `assignments` with assignment `id`, `finding_ids`, `complexity`, `paths` and prior-wave `depends_on` assignment IDs |
| `route_select` | `scope`, `available` (array of model IDs), optional `reserve`, `reconciled` and `dispatch_managed` (default to false) | `profile`, `model`, `effort`, `provider`, `attempt`, and `token` only for a reservation |
| `route_prepare_dispatch` | `scope`, `available`, optional `reconciled` (default `false`) | Reserved selection receipt, with `dispatch_header` for interactive OpenCode development |
| `route_confirm_dispatch` | `scope`, `attempt`, `token`, `worker_session` | `attempt`, `worker_session` and updated `attempts` |
| `route_complete_assignment` | `scope`, `token`, `result` | `result` and updated `attempts` |
| `route_get_checkpoint` | Session `scope` (`client`, `repo`, `session`) | `version` and `checkpoint` |
| `route_save_checkpoint` | Session `scope` (`client`, `repo`, `session`), `expected_version`, `checkpoint` | Incremented `version` and stored `checkpoint` |
| `route_claim_dispatch` | `scope`, `attempt`, `profile`, optional `token` | `{"attempt":1,"claimed":true}` for the winning claim, or `claimed: false` on replay |
| `route_bind_worker` | `scope`, `attempt`, `worker_session`, optional `token` | `{"attempt":1,"worker_session":"..."}` |
| `route_report` | `scope`, `token`, `result` | `{"result":"success"}` for a successful worker outcome |
| `route_status` | `scope` | `{"attempts":[...]}` in attempt order. Entries contain `attempt`, `role`, `model`, `token` and `result`, with `dispatch` on managed attempts. |
| `route_reconcile` | `scope`, `token`, `result`, `terminated: true`, `effects_checked: true` | `{"result":"provider-error"}` for a confirmed provider failure |
| `route_recover_legacy` | Original `scope`, `token`, `terminated: true`, `effects_checked: true`, `approved: true`, `cause` (`stale_review` or `missing_review`), nonblank `evidence` string | `{"recovered":true}` |
| `route_correct_terminal` | Original `scope`, `token`, `cause: "erroneous_classification"`, nonzero unsigned 32-bit `supervisor_id` and `evidence_id`, and `approved: true`, `terminated: true`, `effects_checked: true` | `{"corrected":true,"attempt":1}` for attempt 1 |
| `route_terminal_correction_history` | Original `scope`, optional `exact_repo` (default `false`) | `{"corrections": [...]}` with scoped correction attestations, or an empty array |
| `route_resume` | Original `scope`, `token`, `terminated: true`, `effects_checked: true`, nonblank `evidence` string | `{"resumed":true}` |
| `route_catalog` | `{}` | `{"catalog":{...},"hiddenModels":[...]}` with ordered choices per role and exact hidden OpenCode model pairs, or `openCodeVisibilityError` in place of `hiddenModels` |
| `route_doctor` | `{}` | `version`, `clients`, `storage: "ok"` and `dispatch_claims: true` |

For example, call `route_select` with these arguments to preview a choice:

```json
{"scope":{"client":"codex","session":"demo","repo":"/absolute/checkout","task":"work-1","role":"c2"},"available":["gpt-6.1-terra","gpt-6.2-sol"]}
```

The default catalog returns:

```json
{"model":"gpt-6.1-terra","profile":"antdev_worker","effort":"low","provider":"openai","attempt":1}
```

Call again with `reserve: true` before launch. Report each reservation once with its token. Valid results are `success`, `blocked`, `blocked_terminal`, `blocked_recoverable`, `provider-error`, `timeout`, `unavailable` and `rate-limit`. After a supervisor restart, use status to recover a pending token. Reconcile only after confirming worker termination and checking external effects. Reconciliation records an outcome for the existing attempt. It never resets the attempt budget or creates a new reservation. After a confirmed technical result and reconciliation of prior effects, use `reserve: true` and `reconciled: true` to reserve a retry.

Tool failures set `isError: true` with `structuredContent` containing a stable `code` and a human-readable `message`. Codes are `invalid_arguments`, `unknown_tool`, `unknown_route`, `role_mismatch`, `budget_exhausted`, `task_not_retryable`, `reconciliation_required`, `reservation_not_pending`, `correction_conflict`, `checkpoint_conflict`, `dispatch_profile_mismatch`, `worker_binding_conflict`, `no_eligible_model`, `invalid_openchamber_settings` and `storage_error`. Protocol errors use normal MCP JSON-RPC errors.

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
