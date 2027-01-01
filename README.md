<p align="center">
  <img src="antdev-router.svg" width="128" alt="antDev Router">
</p>

<h1 align="center">antDev · Router</h1>

<p align="center">
  Choose a model for each Codex or OpenCode task and keep retries safe across restarts.<br>
  The CLI and MCP server share one local SQLite database.
</p>

<p align="center">
  <a href="#quick-start"><strong>Quick start</strong></a> ·
  <a href="#mcp-server">MCP server</a> ·
  <a href="config/routing.toml">Model catalog</a> ·
  <a href="REFERENCE.md">Reference</a> ·
  <a href="https://github.com/antonillos/antdev">antDev skills</a>
</p>

## Quick start

From a checkout with stable Rust and a C compiler, run:

```sh
./install.sh
antdev-router --version
antdev-router --help
antdev-router doctor
```

The installer registers `antdev-router` globally in OpenCode and in the user configuration for Codex when their CLIs are available. Restart open clients to load the registration. Use `./install.sh --no-mcp` for a binary-only install.

Add Cargo’s bin directory (usually `~/.cargo/bin`) to your PATH. Preview a choice using the models available to your client:

```sh
antdev-router select --client codex --repo "$PWD" --session demo \
  --task review-1 --role c2 --available gpt-6.1-terra,gpt-6.2-sol
```

A preview leaves the retry budget intact. The supervisor reserves a choice before launching a worker and reports the outcome using the returned token. A pending reservation blocks duplicate launches, even after a restart. Each task allows up to three attempts.

[Try a complete reservation and retry](REFERENCE.md#try-it-locally) · [Routing rules](REFERENCE.md#policy)

## MCP server

Configure your client to run `antdev-router mcp` over stdio. Use the same database, catalog and task identifiers as the CLI.

| Task | Tools |
| --- | --- |
| Check the setup and available routes | `route_doctor`, `route_catalog` |
| Preview or reserve a model and record the outcome | `route_select`, `route_report` |
| Inspect or recover a pending attempt | `route_status`, `route_reconcile` |
| Resume a resolved review or development decision blocker | `route_resume` |
| Recover a verified pre-upgrade review block with explicit approval | `route_recover_legacy` |
| Record a trusted supervisor's per-attempt terminal classification correction | `route_correct_terminal` |
| Read scoped terminal correction attestations without tokens or private evidence | `route_terminal_correction_history` |

[MCP arguments, results and errors](REFERENCE.md#mcp-server) · [Tests and quality gates](REFERENCE.md#development) · [MIT license](LICENSE)

### Selection diagnostics and runtime identity

Supply verified live model IDs in `available`; profile names identify worker configurations and are not model IDs. The router intersects the supplied IDs with the ordered route and retains its existing visibility, recovery and budget checks. On `no_eligible_model`, `profileIds` identifies supplied profile names and `alternatives` lists catalog entries in priority order with availability, visibility, prior failure and quarantine flags. Catalog alternatives are not evidence of live availability. Refresh live availability before retrying; an error does not reserve a launch.

`route_doctor` returns `runtimeIdentity` with `version`, the build Git `revision` when available, a null `skillsFingerprint` (the router has no bundled skills), and `capabilitiesVersion`. Optional checkpoint fields `delegation_mode`, `denial_scope` and `runtime_identity` preserve supervisor context across restarts. Checkpoints are private references, not authorization grants.
