# antdev-router

A local Rust CLI and library for deterministic model selection in OpenCode and Codex. The supervisor supplies eligible models, launches the selected profile and reports the outcome. The router never calls a model, starts a worker, changes permissions or edits client configuration.

## Install

From a checkout with current stable Rust and a C compiler for bundled SQLite:

```sh
./install.sh
antdev-router doctor
```

The script builds from the checkout using `Cargo.lock` and installs to Cargo's bin directory (typically `~/.cargo/bin`). Add that directory to PATH in each client. Use `./install.sh --root /path/to/prefix` to install into a different prefix. Alternatively install from Git with `cargo install --git https://github.com/antonillos/antdev-router --locked`. The [skills](https://github.com/antonillos/antonillos-skills) describe the supervisor workflow. No plugin, daemon or MCP registration is required.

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
- Each task has at most three reservations. SQLite serializes selection and reservation. A pending attempt blocks another launch even after a crash. Recover its token with status. Do not report a timeout from silence alone. Never clear a pending reservation without reconciling the worker and any external effects.
- Report `success` or `blocked` to close the task. Use `blocked` for denials, cancellation, signing errors and non-retryable failures. Technical results are `provider-error`, `timeout`, `unavailable` and `rate-limit`. A retry requires `--reconciled`, an assertion by the caller. Respect provider cooldowns and exclude affected candidates.
- Skip previously attempted models. Two technical failures quarantine a model for the session within this client and checkout. Rate limits on two distinct models of one provider quarantine that provider. No eligible choice means stop. The router cannot enforce a launch outside this protocol.
- State lives in `$XDG_STATE_HOME/antdev-router/attempts.sqlite` or `~/.local/state/antdev-router/attempts.sqlite`. Keep it local and private. Use the same absolute database path on every call. Reservations reject temporary and in-memory databases because a new process would lose the pending token. It stores identifiers, paths, models, providers, tokens and results, never prompts. History persists until explicitly removed outside the CLI.
- Commands print JSON on success. Check exit status before parsing. Runtime errors return nonzero with JSON on stderr. Argument errors show CLI usage. Doctor validates the catalog and initializes an in-memory schema. It does not probe providers or client registrations.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Licensed under MIT.
