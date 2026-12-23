# Rookery

`rookery` gives every agent its own jj workspace in one repository. It creates
the workspace, claims it with a change description, starts OpenCode rooted
there, classifies every workspace from jj state, and reclaims the finished
ones. It also drives herdr and Rex seats: a new workspace, a new tab or window,
and a lookup from an OpenCode session back to its pane. Tasks group workspaces
that belong to one piece of work, the JSON board feeds a TUI client, and
`rookery-tui` renders that board.

A rookery is a colony of nests in one place: one base directory, one or more
workspaces per task, one agent per workspace. A rook is also a piece on a
board, which is what the board view is.

This project is the extracted workspace manager of a personal NixOS fleet. The
fleet pins it as a flake input and configures it through the bundled Home
Manager module.

## Requirements

- Linux (the liveness probe reads `/proc`), bash for hooks and the agent
  launch, git
- jj 0.38 or newer (`rookery` uses the `root` field of `jj workspace list`)
- direnv for the `.envrc` approval on a new workspace
- herdr and OpenCode for `rookery herdr`, `rookery open`, and `rookery title`
- Rex and its rex-seat TUI plugin for `rookery rex` and the Rex branch of
  `rookery seat` (`REX_BIN` names the CLI)
- `gh` on the OpenCode server PATH for the plugin's `rookery_cleanup` PR
  verification; the Rookery package itself does not wrap `gh`

## Install

As a flake input:

```nix
{
  inputs.rookery.url = "github:FelixSchausberger/rookery";
  inputs.rookery.inputs.nixpkgs.follows = "nixpkgs";
}
```

and in a Home Manager module:

```nix
{
  imports = [inputs.rookery.homeManagerModules.default];

  programs.rookery = {
    enable = true;
    base = "${config.home.homeDirectory}/.local/share/ocws";
    workspacePrefix = "ws-";
    trunk = "main@origin";
    tui.enable = true;
  };
}
```

The module installs the configured binary under both names, `rookery` and the
pre-rename `ocws`, which carries the options as environment defaults. A runtime
`ROOKERY_*` variable still wins. `OCWS_*` is read as a fallback when the new
name is unset.

Without Nix, build the workspace with `cargo build --release -p rookery-cli`
and `cargo build --release -p rookery-tui`. The v0.4.0 shell remains as
`rookery-legacy` for one release; the module installs only the Rust CLI.

## Commands

| command                                                                            | effect                                                                                     |
| ---------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------ |
| `rookery <task> [-- <opencode args>]`                                              | create a workspace and start OpenCode there                                                |
| `rookery create <workspace> [--json]`                                              | create a jj workspace without launching an agent                                           |
| `rookery herdr [--json] [--no-focus] [--wait] [--task ID] [<task>]`                | create a workspace in a new herdr tab and start OpenCode                                   |
| `rookery rex [--json] [--no-focus] [--session ID] [--wait] [--task ID] [<task>]`   | create a workspace in a new Rex window and start OpenCode                                  |
| `rookery tab <task>`                                                               | create a workspace in a new zellij tab                                                     |
| `rookery seat [--json]`                                                            | print the calling agent's Rex block or herdr workspace, tab, and pane                      |
| `rookery title <text...>`                                                          | claim the current seat: describe, rename the workspace and tab                             |
| `rookery ls [--counts\|--board\|--json] [--refresh]`                               | classify every workspace                                                                   |
| `rookery ls --tasks [--json] [--refresh]`                                          | the task-first lanes over the task tree, with roles and facts                              |
| `rookery audit [--json]`                                                           | derive the stray, blocked, silent and stale exceptions without writing                     |
| `rookery why <task>`                                                               | explain each cleanup-gate condition for a root task                                        |
| `rookery review <task>`                                                            | print the read-only review handoff: PRs, reports and workspace commands                    |
| `rookery task add [--json] [--id ID] [--parent ID] [--notes TEXT] <title...>`      | create a backlog task or a child of an existing task                                       |
| `rookery task parent [--clear] <child> [<parent>]`                                 | set or clear a task's parent                                                               |
| `rookery task assign [--move] <task> <workspace>`                                  | group an existing workspace under a task                                                   |
| `rookery task list [--json]`                                                       | list tasks and their workspaces                                                            |
| `rookery task lead <task> [workspace]`                                             | record the ungrouped workspace that leads a root task                                      |
| `rookery task release <task>`                                                      | release the lead seat after its conversation is closed                                     |
| `rookery task done [--recursive] <task>`                                           | lead-only: mark the workspaces, or a whole subtree, for cleanup                            |
| `rookery task note <task> <text...>`                                               | append a decision or follow-up to the task's notes                                         |
| `rookery task fact <task> [--pr URL] [--pr-state STATE] [--report PATH] [--clear]` | record or clear the PR, its state, and the report the board shows                          |
| `rookery task archive <task>`                                                      | archive a done task whose workspaces and lead seat are released                            |
| `rookery clean [--current\|<workspace>]`                                           | mark a workspace for the cleanup sweep                                                     |
| `rookery clean --unmark [--current\|<workspace>]`                                  | clear the cleanup mark                                                                     |
| `rookery clean --apply`                                                            | remove marked workspaces that are safe to remove                                           |
| `rookery open <workspace\|task>`                                                   | focus a workspace's seat, starting one in a new tab when none runs                         |
| `rookery wait <task> [reason...]`                                                  | park a workspace; gc keeps it until `rookery go`                                           |
| `rookery go <task>`                                                                | release a parked workspace                                                                 |
| `rookery done [--force] <task>`                                                    | remove a finished workspace                                                                |
| `rookery rm [--force] <task>`                                                      | remove a workspace                                                                         |
| `rookery gc`                                                                       | reclaim empty and merged workspaces idle past the age gate                                 |
| `rookery reap [--dry-run] [--roots]`                                               | prune child subagent transcripts; archive or `--roots`-delete dead top-level conversations |

`rookery help` prints the usage and never creates a workspace; without it the
external-subcommand fallback would treat `help` as a task name.

`rookery ls --counts` prints eight integers in this order: total, empty, merged,
unpushed, in-flight, conflict, stale, waitold. The order is a consumer contract.
`rookery ls --json` prints one JSON object per workspace (NDJSON) with `task`,
`workspace`, `path`, `state`, `hold`, `description`, `session` (title and last
update), `wait` (reason and age), `clean` (age), and `age` (the workspace
target's commit age). Task ids are null for ungrouped workspaces.

`rookery create <workspace> [--json]` runs the same creation path as a seat
(fetch, `jj workspace add`, the create hooks, `ROOKERY_TASK_ASSIGN` and the
`.envrc` approval) without launching an agent or opening a pane, and refuses an
existing workspace or directory. `--json` prints one object on stdout,
`{"workspace":"<name>","dir":"<absolute path>"}`, with warnings and hook output
on stderr. `rookery task add --json` similarly prints one object,
`{"id":"<id>","parent":<id|null>}`, and keeps the human output as the default.

## OpenCode plugin

`opencode-plugin/` is a source-only OpenCode plugin package (built as
`packages.rookery-opencode`) with server (`index.ts`, `./server`) and TUI
(`tui.tsx`, `./tui`) parts. The host resolves `@opencode/plugin`, `effect`,
`solid-js` and `@opentui/solid` itself, so the package bundles no dependencies.
Configure the server part with
`{ "rookery": "<absolute rookery binary>", "workersDir": "<optional workers dir>" }`;
`workersDir` defaults to `${XDG_STATE_HOME:-$HOME/.local/state}/opencode/workers`.
All child processes run through `execFile` with the primary checkout
(`ctx.location.project.canonical`) as `cwd`, bounded timeouts, and no shell
interpolation.

The plugin registers three server tools through `ctx.tool.transform`; all
require a root caller (`context.agent === "orchestrator"` and `!session.parentID`)
and derive ownership from the tool context, never from model input:

- `rookery_delegate({title, brief})` allocates a task with `task add --json`,
  creates the seat workspace named after the task id with
  `ROOKERY_TASK_ASSIGN=<id> rookery create <id> --json`, creates `workersDir`
  and records `<workersDir>/<id>.md` with `task fact --report`, then creates a
  `worker` session at that directory with
  `metadata.rookery = {owner, task, workspace}` and queues the brief plus a
  generated seat-context block naming the task id, workspace, report path and
  owner session id. A partial failure keeps the task and workspace and returns
  the ids with the error.
- `rookery_send({task, message})` resolves the task's workspace from
  `rookery ls --json`, finds exactly one root worker session in that directory
  matching `metadata.rookery.task`/`workspace`, and queues the message; missing
  or ambiguous sessions refuse.
- `rookery_cleanup({task, pr})` runs `gh pr view <pr> --json state,url`, maps
  `OPEN`/`MERGED`/`CLOSED` to `open`/`merged`/`closed`, and records the fact
  with `rookery task fact <task> --pr <url> --pr-state <state>`. A missing
  `gh`, timeout, unknown state, malformed output or failed query records
  nothing and fails closed. A non-`merged` state is returned and refuses
  removal; only `merged` runs `rookery task done <task>` and
  `rookery clean --apply`, returning their outputs and blockers. It never
  passes `--force` and never calls `rm`, `workmux` or deletes directories.

The TUI part subscribes to session events through `ctx.data.listen`, reads
active sessions and their metadata through the connected server client/data,
counts active sessions whose `metadata.rookery.owner` matches the current
orchestrator root (the former workmux `{workers}` semantics), and renders
`N working` in `prompt.footer` (empty at zero, since `cli.json` hides the
session sidebar). It shares the package's metadata and counting helpers, never
shells out, and needs no extra server endpoint; if the shared-server/native
client TUI loading does not work in the Phase 2 spike, the same package goes
into the `cli.json` client plugin list as fallback.

The server part adds no session hooks, event watchers or wake logic; `rookery
review <task>` stays a read-only CLI command in the orchestrator's shell
allowlist, and there is no `rookery task pr` subcommand.

## Workspace states

A workspace is classified by the commits reachable from its `@`:

- `empty`: nothing outside the trunk carries content
- `merged`: off-trunk content is fully absorbed into the trunk
- `unpushed`: off-trunk content with no remote bookmark
- `in-flight`: off-trunk content whose bookmark is pushed (an open PR)
- `conflict`: `@` or an off-trunk commit carries a conflict

Absorption is a content test, not an ancestry test: a squash-merge lands the
same bytes under a different commit, so the draft is finished even though it is
not an ancestor of the trunk. That is what lets `rookery done` clean up after a
squash-merged PR.

The board cache is keyed on the jj operation id, the trunk commit, and the
workspace list, so a describe, push, fetch, workspace add, forget, or rename
invalidates it. Liveness, session recency, wait markers, and clean markers are
read fresh on every board; they never come from the cache.

## Tasks and cleanup

A task groups zero or more workspaces under one stable id, stored in
`ROOKERY_BASE/tasks.json`. Writes serialize on `tasks.json.lock` and replace the
document atomically, so read paths (`ls --json`, `task list --json`) take no
lock. A workspace belongs to at most one task; `task assign` refuses to move a
grouped workspace unless `--move` is given, and only an open task accepts
workspaces. A workspace with no task is still a row on the board, with
`task: null`. `rookery title` follows a rename, and every removal path drops
the workspace from its task.

A task may name one parent. Only one level is allowed: a child cannot have
children and a parent cannot have a parent, which makes cycles impossible. A
lead task and its worker tasks use this link; the board draws the workers under
the lead and derives the lead's lane from the whole subtree. `task list`
indents children; `--json` keeps one flat object per task and adds `parent`
only when the link exists. The store is version 2; a version-1 store still
reads as all roots and is upgraded on the next write. Older binaries ignore
the field but drop it when they rewrite the document, so upgrade the fleet
before creating links.

The tree is also the role model: a root task is the orchestrator, a child is a
worker, and the board labels each card from the link rather than storing a
role. A root task also records its lead seat with `rookery task lead <task>`
(the calling workspace by default). The seat is deliberately ungrouped, so
`task done` still refuses a worker and the seat is not marked for cleanup; `gc`
and `clean --apply` keep it until `rookery task release <task>`, and `task
archive` refuses while the link exists. A rename follows the link.

`task fact <task> --pr URL --pr-state open|merged|closed|unknown --report PATH`
records the three optional facts the board shows; `--clear` drops all of them,
and clearing `--pr` clears its state. They are not part of the lifecycle and a
store without them reads the same. `ls --tasks` renders the task-first lanes
over the tree, and `ls --tasks --json` is the task-first read model; the
workspace-first `ls --json` keeps its contract. The task-first document is
version 2: a card gains `pr_state` and `orchestrator`, each root gains
`cleanup_eligible` and `cleanup_blockers`, and the document carries the
`exceptions` counts the audit derives.

The cleanup gate is derived, never stored. A root is eligible when its status is
`done`, no workspace in the subtree is parked, live, unpushed, in flight, or
conflicted, every recorded PR is `merged` (a recorded `closed`, `open`,
`unknown` or missing state blocks cleanup), every recorded report path exists,
and every child task is `done`. The blockers name the refusal, so the board and
a person can see what is left. The lead seat is reported separately: it never
makes the workers ineligible, and `clean --apply` keeps it until release.

`rookery why <task>` prints the gate condition by condition: the task status,
every recorded PR state, every report path, each child's status, and each
workspace's wait, live process and jj state. The failed lines are exactly the
`cleanup_blockers` from `ls --tasks --json`, because both come from one derived
pass. A worker has no gate of its own; the command names its root.

`rookery review <task>` is the read-only handoff: the task tree's statuses,
recorded PRs and states, report paths, and each workspace's state and next
commands (`jj log -r <change>`, `jj diff --stat -r <change>`, `jjpush` for
unpushed work, `gh pr view` for an in-flight PR). It never pushes, merges or
rewrites; the lead or the person runs the printed command. A caller inside a
grouped workspace is refused, as `task done` refuses a worker.

The task-first lanes are derived per root task, never stored:

- `ready`: no work has started (no workspaces, or every workspace is empty).
- `orchestrating`: a live process or unpushed work in the subtree.
- `needs_you`: a child's workspace is parked, or any workspace conflicts.
- `review`: the root's PR is recorded and nothing is live or unpushed, or at
  least one workspace is merged or in flight and nothing is live or unpushed.
- `done`: the task status is `done`.
- `stray`: a workspace with no visible task.
- `paused`: the root's own workspace is parked and no PR is recorded.

A recorded PR is the review signal: a lead that stops for review records
`task fact --pr` before it parks its own workspace, so its wait reads as
`review`; a parked task with no PR reads as `paused`. A blocked child is the
person's: the lead parks it with `rookery wait`, and the root moves to
`needs_you`. Action outranks lifecycle, so a parked worker on a done task still
shows `needs_you`. The TUI still groups its cards in the workspace-first five
lanes; the task-first lanes are the `ls --tasks` read model until the TUI moves
to them.

The task status is the lifecycle authority. `open` (the default) holds every
grouped workspace out of `gc` and out of `clean --apply`, so a worker that
finishes early cannot lose its workspace before the lead has integrated the
result. `done` is the lead's decision: `task done` marks every grouped
workspace and releases the hold, and `clean --apply` may then remove the ones
that are empty or merged. The lead seat is not marked: it stays until
`task release`, and only then can the task archive. `archived` is hidden from
the board. A done task whose last workspace is removed archives itself unless a
lead seat is still linked; an open task stays visible with zero workspaces as a
backlog item. A root with a lead seat but no workers can be finished with
`task done`, then released and archived.

`task done` refuses to run from a workspace grouped under the task: a worker
cannot finish its own task. Run it from the lead's ungrouped workspace or from
the primary checkout. The lead records that seat with `task lead <task>` from
the workspace itself, or names it explicitly. An open task that has not been
touched for
`ROOKERY_TASK_STALE_DAYS` (default 14) surfaces in `gc` output once, so a lead
that disappeared cannot hold workspaces silently; `task note` resets the
clock. Workspaces with unpushed, in-flight, or conflicted work
are still marked, but `clean --apply` keeps them and names the reason, so the
task cannot archive until that work is merged or deliberately discarded.
`task done` also refuses a task with open child tasks unless `--recursive`;
recursive marks the whole subtree and sets each member done or archived. A task
whose children are still open cannot be archived.

`rookery task note <id> <text...>` appends a decision or follow-up to the
task's durable notes; that is where a lead records a deferred follow-up instead
of leaving a workspace behind.

A conversation is an open OpenCode tab in a workspace; `Task.workspaces` is the
set of conversations a task owns, and `Task.orchestrator` is the lead seat
outside that set. The board shows one row per workspace and is the control
surface for those seats, not a second agent runtime.

`rookery clean` writes a `<workspace>.clean` marker beside the wait marker. The
mark is a person's request, not a stored state: a task's lane is always derived
from its workspaces. `rookery clean --apply` removes a marked workspace only
when it classifies as `empty` or `merged`, no process is rooted in its
directory, and it holds no unpushed, in-flight, or conflicted work. The mark is
consent for the session-age hold that `gc` otherwise applies, but never consent
to close an open task or a linked lead seat. Every removal path clears both
markers and any lead link that named the workspace.

`rookery open` focuses an existing seat through the CLI: a workspace name
resolves directly, and a task id resolves to a live grouped workspace or the
first one jj still lists. When no herdr pane runs in the workspace, `open`
starts a seat there in a new tab through the same path as `rookery herdr`; a
live workspace is still refused rather than shared with a second agent. The
verb is backend-neutral; the herdr-specific lookup stays inside the command.

`rookery rex` is the same seat without the herdr tab: it creates the workspace
and asks `rex window new` for a window in the caller's session. The target
session comes from `--session`, then `REX_BLOCK`, then the caller's rex-seat
claim, then the only running Rex session; an ambiguous claim or several
sessions refuse rather than open a window in the wrong one. `--wait` returns
only after the new pane's TUI reports its OpenCode session through the same
claim, so the caller can prompt it immediately; the block id is the command's
output. The launcher never needs the Rex client's `init.lua`, and
`rookery herdr` remains the fallback.

`rookery seat` resolves the caller through the same evidence: a live
`REX_BLOCK`, or the caller's rex-seat claim, selects the Rex block first;
otherwise the herdr agent list is matched by `OPENCODE_SESSION_ID`. The JSON
carries `source` (`rex` or `herdr`), `rex_block`, `rex_session`,
`rex_window`, `ready`, and the herdr ids when the source is herdr. The plain
output is one tab-separated line: `task`, then the herdr tab, pane and agent
status for a herdr seat, or the Rex block, agent session and readiness for a
Rex seat.

## Audit

`rookery audit [--json]` lists four derived groups and never writes task state,
a marker or a workspace:

- `stray`: a task-less workspace that is live or has unpushed work, or an idle
  task-less empty/merged workspace older than `ROOKERY_STRAY_DAYS` (default 7).
- `blocked`: a parked workspace or a conflict.
- `silent`: an open task untouched for `ROOKERY_TASK_STALE_DAYS` (default 14).
- `stale`: an idle empty/merged workspace past the gc age, excluding an open
  task's workers and a linked lead seat.

The same counts are the `exceptions` object in `ls --tasks --json`. The text
output is for a person; the JSON is for the digest or a scheduler. Rookery only
reports: the daily digest or the orchestrator decides whether to notify.

## Leads and subagents

A task with children is a lead. Its own workspace is the lead seat, and every
child is a worker; the board draws the workers indented under the lead with a
`↳` marker. The lead delegates through the `herdr-lead` protocol, not through
the board.

- One level of nesting. A lead runs at most four live workers and owns at most
  eight child tasks; simple work gets one worker. Raising either bound is a
  person's decision, not a board setting.
- A blocked worker is the person's. The lead parks the child with
  `rookery wait <child> "worker blocked: <prompt>"`, which moves the lead to
  Blocked, and unparks it after the person answers. The lead never answers a
  blocked prompt.
- A failed report is data. The lead parks the child with the failure reason or
  leaves it Active; the board never parses report files.
- Cancellation closes the child's tab and session, marks the child with `d`,
  and lets `clean --apply` refuse anything with live, unpushed, or conflicted
  work. There is no kill button on the board.
- A lead stops for review. When every report is integrated, the lead records
  the outcome and open follow-ups with `task note`, records the PR with
  `task fact --pr`, parks its own workspace with
  `rookery wait <lead> "awaiting human review: ..."`, and reports. Only after
  the person approves does it run `task done --recursive`, `clean --apply`,
  and `task archive` on the children and the lead. The lead's conversation is
  never part of that cleanup.

## Board TUI

`rookery-tui` is the one board: tasks and standalone workspaces as cards in
five derived lanes. A card carries the title, task id, workspace count,
aggregate state, session, wait/clean markers and age; the selected card
expands in place with one row per workspace. A lead task shows its subagent
tasks as indented child cards with a `↳` marker; the lead's lane is derived
from the whole subtree, so a blocked worker moves the lead to Blocked. A child
never occupies a lane of its own.

- Backlog: no workspaces anywhere in the task subtree. Active: a live or
  unpushed workspace. Review: every workspace is merged, empty, or in flight.
  Blocked: a conflict or a wait marker. To Clean: every workspace is marked.
  Archived tasks are hidden.
- At 110 columns and wider the five lanes share the width. Below that one lane
  is focused and a lane bar keeps all five counts visible. Cards are compact
  below 70 columns or when a lane is narrower than 29 columns, so the five-lane
  band keeps readable titles instead of shrinking bordered cards. The header
  counts live, session, wait, conflict and stale workspaces and the time since
  the last successful refresh.
- Keys: `h`/`l` and `Tab`/`Shift-Tab` switch lanes, `1`-`5` jump to a lane,
  `j`/`k` move between cards and child cards, `Space` expands or collapses a
  card, `Enter` opens the selected task or workspace seat, `d` marks the task
  or workspace for cleanup, `s` starts a seat for a task with no workspace,
  `n` creates a backlog task, `a` assigns an ungrouped workspace, `p` sets or
  clears the selected task's parent, `gg`/`G` jump to the first or last card,
  `Ctrl-d`/`Ctrl-u` scroll half a page, `PgDn`/`PgUp` scroll a page, `i`
  toggles the detail pane, `/` filters live, `f` cycles the filter presets,
  `o` cycles the sort, `r` refreshes, `?` opens the key help, `Esc` clears the
  filter or closes the detail pane, and `q` quits.
- The detail pane shows the selected task's parent, children, notes and
  timestamps and each workspace's state, hold, session, wait, clean marker and
  path. A selected workspace row also renders its read-only `jj log` graph
  (working-copy commit and parents, compact ids and descriptions) below the
  facts. It is a right pane at 143 columns, a bottom pane at 70x24, and a
  footer hint when neither fits.
- `/` matches titles, ids, notes, workspace names, descriptions and session
  titles. `f` cycles all, attention, live, unpushed and reclaimable; `o`
  cycles attention, title and updated. `Esc` restores the selection from before
  the filter. A no-match board says what was filtered.
- `NO_COLOR` keeps the layout and selection without foreground colors.
- It uses `rookery-core` in process: the same board read model and the same
  actions as the CLI. It never reads the task store, the jj store, or the base
  itself, and it never calls herdr or jj directly.
- The CLI's `ls --json` and `task list --json` remain the public NDJSON
  contract for other clients.
- The board refreshes every two seconds and after every action. A failed load
  keeps the last board, shows `! <error>` in the header, and `r` retries.

Install it with `programs.rookery.tui.enable = true`, or build it with
`nix build .#rookery-tui`. The client is terminal-agnostic; a herdr popup, a
zellij pane, or a plain terminal only decide where it runs.

## Liveness and GC

`rookery gc` removes empty and merged workspaces that sit idle past a gate and
have no live process. It never removes:

- a workspace with unpushed, in-flight, or conflicted work
- a workspace grouped under an open task, whatever its state
- a workspace with a process rooted in it
- a workspace with an unarchived OpenCode session updated within the session
  age window
- a parked workspace (`rookery wait`), whatever its state

An unreadable task store makes `gc` skip the pass and `clean --apply` keep every
marked workspace: unknown never means empty.

Per-project MCP and LSP daemons inherit the spawning session's cwd and outlive
it, so the process probe excludes known auxiliary binaries and accepts extra
patterns through `ROOKERY_LIVE_EXCLUDE`. A process whose command line cannot be
read counts as live; `rookery` never kills.

Deletion goes through `rip`, so a mistaken reclaim is restorable.

## Session lifecycle

`rookery gc` removes a stale directory but leaves its conversation in the agent
store. `rookery reap` prunes finished subagent transcripts: a child session
whose whole subtree has been idle longer than `ROOKERY_REAP_CHILD_AGE` (default
7 days) is exported member by member to
`${ROOKERY_SESSION_ARCHIVE:-$XDG_DATA_HOME/rookery/sessions}/<root>/`, every
export is validated as JSON, and only then is the child tree deleted through
the agent CLI. A top-level conversation is never touched by the default pass;
it is the person's review record and survives its workspace. With
`ROOKERY_AGENT_API` set, the default pass archives one whose directory is gone
through the agent service API: the conversation keeps its history but leaves
the live session list, and the reaper never writes the database the running
server owns. `--roots` is the explicit escape hatch: it exports and deletes a
top-level conversation whose directory is gone. One failed export keeps the
whole tree; a live workspace and a subdirectory of one are never touched.
`--dry-run` lists the candidates without exporting, archiving or deleting.

The reaper uses the same agent entry point as the seats: `opencode2` when
`ROOKERY_V2=1`, `opencode` otherwise, overridable with `ROOKERY_AGENT_BIN`. The
module's `gc` service runs `gc` and then `reap`; a host without the agent
database reports it and exits cleanly. Archiving reads the service password
from `${ROOKERY_AGENT_SERVICE_CONFIG:-$XDG_CONFIG_HOME/opencode/service-prod.json}`
and speaks plain HTTP to the loopback endpoint, so the core needs no HTTP
client.

## Configuration

The module options cover the base directory, workspace prefix, trunk, gc gates
and schedule, and the four lifecycle hooks. Every one maps to an environment
variable:

| option               | variable                       | default                                                                    |
| -------------------- | ------------------------------ | -------------------------------------------------------------------------- |
| `base`               | `ROOKERY_BASE`                 | sibling of the workspace, then `$XDG_DATA_HOME/ocws`, then `/tmp/opencode` |
| `workspacePrefix`    | `ROOKERY_WS_PREFIX`            | `ws-`                                                                      |
| `trunk`              | `ROOKERY_TRUNK`                | `main@origin`                                                              |
| `gc.age`             | `ROOKERY_GC_AGE`               | `86400`                                                                    |
| `gc.emptyAge`        | `ROOKERY_GC_EMPTY_AGE`         | `21600`                                                                    |
| `gc.sessionAge`      | `ROOKERY_GC_SESSION_AGE`       | `604800`                                                                   |
| `gc.reapChildAge`    | `ROOKERY_REAP_CHILD_AGE`       | `604800`                                                                   |
| `waitStaleDays`      | `ROOKERY_WAIT_STALE_DAYS`      | `14`                                                                       |
| `agentApi`           | `ROOKERY_AGENT_API`            | empty; `reap` leaves dead top-level conversations in place                 |
| `agentServiceConfig` | `ROOKERY_AGENT_SERVICE_CONFIG` | `$XDG_CONFIG_HOME/opencode/service-prod.json`                              |
| `gc.onCalendar`      |                                | `daily`                                                                    |
| `hooks.*`            | `ROOKERY_HOOK_*`               | empty                                                                      |

`gc.enable` installs a `rookery-gc` systemd user service and timer. The service
exits cleanly when `gc.repo` is absent, so a host whose checkout is optional
stays green. Consumers that already run their own GC pass should leave
`gc.enable` off and call `<finalPackage>/bin/rookery gc` themselves.

`tui.enable` installs `rookery-tui`, and `tui.package` overrides the package.
The TUI has no environment counterpart.

## Environment

- `ROOKERY_V2=1` runs the `opencode2` entry point instead of `opencode`
- `ROOKERY_AGENT_BIN` overrides the agent CLI used by seats and `reap`
- `REX_BIN` names the Rex CLI for `rookery rex` (default `rex`)
- `ROOKERY_REX_SEAT_DIR` overrides the rex-seat claim directory the launcher
  reads; it defaults to `$XDG_STATE_HOME/opencode/rex-seat`
- `ROOKERY_REAP_CHILD_AGE` (default 604800) is the idle age after which a
  child subagent transcript is pruned; top-level conversations are never
  pruned by the default pass
- `ROOKERY_SESSION_ARCHIVE` sets the `reap` export directory
- `ROOKERY_AGENT_API` (empty by default) is the loopback base URL of the
  running agent service; when set, `reap` archives a dead top-level
  conversation through it
- `ROOKERY_AGENT_SERVICE_CONFIG` overrides the service config the archive
  password is read from
- `ROOKERY_TASK_STALE_DAYS` (default 14) surfaces an open task that has not
  been touched; `task note` resets the clock
- `ROOKERY_STRAY_DAYS` (default 7) is the age after which an idle task-less
  workspace is reported as stray
- `ROOKERY_BOARD_JOBS` (default 8, clamped 1-32) bounds the board's parallel work
- `ROOKERY_LIVE_EXCLUDE` adds a `grep -E` pattern to the liveness exclusion
- `ROOKERY_HOOK_{PRE,POST}_{CREATE,DELETE}` run around create and remove, with
  `ROOKERY_TASK`, `ROOKERY_DIR`, `ROOKERY_ROOT`, and `ROOKERY_BASE` exported

The `OCWS_*` names remain accepted for one release. They are read only when the
matching `ROOKERY_*` name is unset, so set the new name when both matter.

## Migration from ocws

Version 0.2.0 renames the project from `ocws` to Rookery. The command `ocws`
stays installed as an alias to `rookery`, and the `OCWS_*` environment names
stay readable as fallbacks. The base directory default remains
`$XDG_DATA_HOME/ocws` and existing workspace directories, wait markers, the
`ls --counts` order, and the original `seat --json` fields are still present, so
an existing fleet keeps classifying and reclaiming as before.

## Development

```sh
nix develop
nix fmt
nix flake check
nix build .#rookery
nix build .#rookery-tui
nix build .#rookery-legacy
nix build .#rookery-opencode
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
node --test opencode-plugin/test.ts
bash tests/board.sh
bash tests/tasks.sh
bash tests/reap.sh
```

`tests/board.sh` builds a throwaway jj repository with a local git origin and
exercises classification, the cache, liveness, sessions, wait markers, the
prefix seam, gc, the `ocws` alias, and the `OCWS_*` fallback. It never touches a
real workspace or the user's cache.

`tests/tasks.sh` adds the task layer against the same kind of fixture and a fake
herdr: the NDJSON board, store writes and concurrent writers, maintenance across
rename and removal, cleanup marks and the sweep, seat focus, task seats, JSON
task add and headless create, the merged-only cleanup gate, and corrupt-store
handling.

`opencode-plugin/test.ts` exercises the plugin's pure command and metadata
mapping, worker-count helpers, package `./tui` export, root-orchestrator
refusal, the delegate/send/cleanup flows with a fake `rookery` and `gh`, and
cleanup refusal of non-merged or failed `gh` states.

The workspace tests cover classification, the cache key, absorption, the task
store's atomicity, the lifecycle safety checks, lane derivation, key handling,
and the `TestBackend` buffer snapshots. `checks.rookery-parity` runs the same
fixture against the v0.4.0 shell and the Rust CLI; `checks.rookery-opencode`
runs the Node plugin test.

## License

MIT. See `LICENSE`.
