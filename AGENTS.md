# AGENTS.md

Repository guidance for AI agents working on `rookery`.

## Scope

`rookery` is a jj workspace manager for coding agents. The core is a Rust
Cargo workspace (`core/`), and the CLI (`cli/`) and the board (`tui/`) are
frontends over it. The CLI keeps the text and JSON consumer contract; the TUI
links the core and renders its read model. The v0.4.0 bash implementation
remains as `rookery-legacy` for one release as the parity oracle and rollback;
it is frozen. The agent/terminal backend abstraction is planned, not present;
do not introduce it beyond the `SeatBackend` and `SessionProvider` traits.

## Layout

- `core/`: rookery-core, the library: config, jj, tasks, lifecycle, seats,
  the board read model and the derived lanes
- `cli/`: the `rookery` binary (clap)
- `tui/`: the board, a workspace member that depends on `rookery-core`
- `packages/rookery.nix`: the v0.4.0 shell, shipped as `rookery-legacy`
- `nix/module.nix`: `programs.rookery` options, the configured CLI and TUI
  wrappers, and the GC service
- `tests/board.sh`, `tests/tasks.sh`, `tests/reap.sh`: behavioral tests for the
  shipping CLI
- `tests/parity.sh`: the legacy shell and the Rust CLI on the same fixtures
- `flake.nix`: packages, module export, checks, dev shell, formatting

## Rules

- The public tree is sanitized: no fleet hostnames, private paths, incident
  details, tokens, or notification URLs. Comments describe current behavior;
  leave out the history of how it got there.
- One concern per change.
- `ROOKERY_*` names, the `rookery` command, the eight-field `ls --counts`
  order, the board headings, the `seat --json` field names, the `ls --json`
  field names and their nullability, and the `tasks.json` document shape are
  consumer contracts. Change them only with a compatibility path and a test.
  The `ocws` command alias and the `OCWS_*` fallbacks are the v0.2.0 migration
  path; keep them until the separate compatibility cleanup.
- The CLI and TUI are two frontends over `rookery-core`. The TUI never reads
  the task store or the jj store directly, and never calls herdr or jj; it
  calls the core, which calls the backends. Lanes are derived in
  `core/src/board.rs`.
- Task writes go through `Store::mutate`; read paths stay lock-free because the
  document is replaced atomically. A clean marker is a request, not a stored
  lane.
- The default reaper prunes child subagent transcripts whose whole subtree is
  older than `ROOKERY_REAP_CHILD_AGE`, and never deletes a top-level
  conversation: that is the person's review record. With `ROOKERY_AGENT_API`
  set it archives a root whose directory is gone through the agent service
  API, because the running server owns the session database; without it the
  conversation stays. `reap --roots` is the explicit pass that exports and
  deletes a dead root. Every member is exported and validated before any
  delete; one failed export keeps the whole tree. A live workspace and a
  subdirectory of one are never touched. The agent entry point is the same one
  the seats use (`ROOKERY_V2`/`ROOKERY_AGENT_BIN`).
- The task status is the lifecycle authority: `open` holds its workspaces out
  of `gc` and `clean --apply`, `done` releases them, `archived` hides the task.
  `task done` must refuse a caller inside a grouped workspace; only the lead
  finishes a task. Keep the marker-then-status write order so a crash leaves an
  open task that a retry can finish.
- A root task may record one ungrouped lead seat (`task lead`, `task release`).
  The seat is outside `workspaces`: `task done` does not mark it, `gc` and
  `clean --apply` keep it while the task is not archived, and `task archive`
  refuses until the seat is released. A removed workspace clears its link, and
  a rename follows it. Never archive a task with a live lead seat.
- The cleanup gate is derived in `core`, never stored. It is true only for a
  done task whose subtree has no wait, live process, unpushed, in-flight, or
  conflicted workspace, whose recorded PRs are merged or closed, whose recorded
  reports exist, and whose children are done. Do not add a second approval
  flag: the existing `task done` caller check is the human approval.
- The Rex launcher creates the workspace in `core`, then drives `rex window
new`. Resolve the session from `--session`, `REX_BLOCK`, the caller's
  rex-seat claim, or the only running session; an ambiguous claim is an error,
  never a guess. `--wait` waits for a new claim on the opened block, not for
  the block alone. Never depend on the client's `init.lua`.
- The audit is a read model: derive stray, blocked, silent and stale in
  `core`, expose the counts in the task-first JSON, and never write a marker,
  a workspace or task state. Notifications belong to the digest or the
  orchestrator, not to Rookery.
- The package wraps jj, rip, direnv and the other runtime inputs on PATH.
  Consumers that follow their own nixpkgs get that nixpkgs's jj; do not assume
  the version in this flake is the one at runtime.
- Never rename or migrate a user's base directory, marker files, or workspace
  names in a mechanical change.
- `rookery-legacy` is frozen: it exists for parity and rollback, not for
  features or fixes.

## Validation

```sh
nix fmt
nix flake check
nix build .#rookery
nix build .#rookery-tui
nix build .#rookery-legacy
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
bash tests/reap.sh
```

`nix flake check` builds `checks.rookery-board`, `checks.rookery-tasks`,
`checks.rookery-reap`, `checks.rookery-tui`, and `checks.rookery-parity` (the
shell oracle against the Rust CLI). CI runs all of the above on every push and
pull request.
