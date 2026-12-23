#!/usr/bin/env bash
# Fixture test for the Rookery task layer: the JSON board, the task store and
# its maintenance paths, cleanup marks, seat focus and task seats. Runs the
# command on PATH against a throwaway jj repository with a local git origin and
# fake herdr and Rex binaries; nothing touches the real fleet, cache or base.
set -euo pipefail

fail() {
	printf 'FAIL: %s\n' "$*" >&2
	exit 1
}

command -v rookery >/dev/null 2>&1 || fail "rookery not on PATH"
command -v jq >/dev/null 2>&1 || fail "jq not on PATH"
command -v jj >/dev/null 2>&1 || fail "jj not on PATH"
command -v sqlite3 >/dev/null 2>&1 || fail "sqlite3 not on PATH"

work=$(mktemp -d)
trap 'chmod -R u+w "$work" 2>/dev/null; rm -rf "$work"' EXIT
export HOME="$work/home"
export XDG_CACHE_HOME="$work/cache"
export XDG_DATA_HOME="$work/data"
export ROOKERY_BASE="$work/base"
ws_prefix="${ROOKERY_WS_PREFIX:-ws-}"
mkdir -p "$HOME" "$XDG_CACHE_HOME" "$XDG_DATA_HOME" "$ROOKERY_BASE" "$work/bin"

# A fake herdr makes the seat paths testable without a terminal: tab creation
# reports stable ids, pane run executes the command the way a real pane would,
# and focus is recorded.
bash_bin="$(command -v bash)"
cat >"$work/bin/herdr" <<EOF
#!$bash_bin
set -euo pipefail
log="\${FAKE_HERDR_LOG:-$work/herdr.log}"
case "\${1:-}" in
  agent)
    [ "\${2:-}" = "list" ] || exit 2
    if [ -n "\${FAKE_AGENT_SESSION:-}" ]; then
      printf '{"result":{"agents":[{"agent_session":{"value":"%s"},"workspace_id":"w1","tab_id":"w1:t1","pane_id":"w1:p1","agent_status":"idle"}]}}\\n' "\$FAKE_AGENT_SESSION"
    else
      printf '{"result":{"agents":[]}}\\n'
    fi
    ;;
  pane)
    case "\${2:-}" in
      list)
        printf '{"result":{"panes":[{"pane_id":"w1:p1","tab_id":"w1:t1","cwd":"%s","foreground_cwd":"%s","agent_status":"idle"}]}}\\n' "\${FAKE_PANE_CWD:-/nonexistent}" "\${FAKE_PANE_CWD:-/nonexistent}"
        ;;
      run)
        printf 'run %s\\n' "\${4:-}" >>"\$log"
        "$bash_bin" -c "\${4:-true}"
        ;;
      *) exit 2 ;;
    esac
    ;;
  tab)
    case "\${2:-}" in
      create) printf '{"result":{"root_pane":{"pane_id":"w1:p9"},"tab":{"tab_id":"w1:t9","workspace_id":"w1"}}}\\n' ;;
      focus) printf 'focus %s\\n' "\${3:-}" >>"\$log" ;;
      rename) exit 0 ;;
      *) exit 2 ;;
    esac
    ;;
  *) exit 2 ;;
esac
EOF
chmod +x "$work/bin/herdr"
printf '#!%s\nexit 0\n' "$(command -v bash)" >"$work/bin/opencode"
chmod +x "$work/bin/opencode"
export PATH="$work/bin:$PATH"
export HERDR_BIN_PATH="$work/bin/herdr"
export FAKE_HERDR_LOG="$work/herdr.log"
: >"$FAKE_HERDR_LOG"

# A git origin with a main branch, fetched into a colocated jj repository.
git init -q "$work/origin"
(
	cd "$work/origin"
	echo base >file.txt
	git add file.txt
	git -c user.name=t -c user.email=t@t commit -q -m base
	git branch -M main
)
mkdir "$work/repo"
cd "$work/repo"
jj git init --colocate . >/dev/null 2>&1
jj config set --repo user.name "rookery test" >/dev/null 2>&1
jj config set --repo user.email "rookery@example.invalid" >/dev/null 2>&1
git remote add origin "$work/origin"
jj git fetch >/dev/null 2>&1
jj bookmark track main@origin >/dev/null 2>&1

jj workspace add "$ROOKERY_BASE/${ws_prefix}alpha" --name alpha -r main@origin -m "alpha: started from main@origin" >/dev/null 2>&1
jj workspace add "$ROOKERY_BASE/${ws_prefix}beta" --name beta -r main@origin -m "beta: started from main@origin" >/dev/null 2>&1

# `help` is a word, not a task: it prints usage and creates nothing.
before=$(jj --ignore-working-copy workspace list -T 'name ++ "\n"' | wc -l)
out=$(rookery help)
after=$(jj --ignore-working-copy workspace list -T 'name ++ "\n"' | wc -l)
[ "$before" -eq "$after" ] || fail "rookery help created a workspace"
printf '%s' "$out" | grep -Fq "Usage:" || fail "rookery help did not print usage: $out"

# A recent session gives the JSON board a conversation title.
mkdir -p "$XDG_DATA_HOME/opencode"
sqlite3 "$XDG_DATA_HOME/opencode/opencode.db" \
	"create table session_v2 (directory text, title text, time_archived integer, time_updated integer);
	insert into session_v2 values ('$ROOKERY_BASE/${ws_prefix}alpha', 'Board conversation', null, $(($(date +%s) * 1000)));"

json_ok() {
	printf '%s\n' "$1" | while IFS= read -r line; do
		[ -n "$line" ] || continue
		printf '%s' "$line" | jq -e . >/dev/null || fail "invalid JSON line: $line"
	done
}

# --- the JSON board ------------------------------------------------------
board=$(rookery ls --json --refresh)
json_ok "$board"
[ "$(printf '%s\n' "$board" | wc -l)" -eq 3 ] || fail "json board is not one line per workspace: $board"
printf '%s\n' "$board" | jq -e 'select(.workspace == "alpha")' >/dev/null 2>&1 || fail "alpha missing from the json board"
alpha=$(printf '%s\n' "$board" | jq -c 'select(.workspace == "alpha")')
[ "$(printf '%s' "$alpha" | jq -r '.task')" = "null" ] || fail "unassigned workspace has a task: $alpha"
[ "$(printf '%s' "$alpha" | jq -r '.state')" = "empty" ] || fail "alpha state is not empty: $alpha"
[ "$(printf '%s' "$alpha" | jq -r '.session.title')" = "Board conversation" ] || fail "session title missing: $alpha"
[ "$(printf '%s' "$alpha" | jq -r '.wait')" = "null" ] || fail "wait is not null before parking: $alpha"
[ "$(printf '%s' "$alpha" | jq -r '.clean')" = "null" ] || fail "clean is not null before marking: $alpha"
[ "$(printf '%s' "$alpha" | jq -r '.age | type')" = "number" ] || fail "age is not a number: $alpha"
# The count contract is unchanged by the new mode.
[ "$(rookery ls --counts --refresh)" = "2 2 0 0 0 0 1 0" ] || fail "counts changed: $(rookery ls --counts --refresh)"

rookery wait alpha "blocked on review" >/dev/null
alpha=$(rookery ls --json | jq -c 'select(.workspace == "alpha")')
[ "$(printf '%s' "$alpha" | jq -r '.wait.reason')" = "blocked on review" ] || fail "wait reason missing: $alpha"
[ "$(printf '%s' "$alpha" | jq -r '.wait.age | type')" = "number" ] || fail "wait age is not a number: $alpha"
rookery go alpha >/dev/null
rookery clean alpha >/dev/null
alpha=$(rookery ls --json | jq -c 'select(.workspace == "alpha")')
[ "$(printf '%s' "$alpha" | jq -r '.clean.age | type')" = "number" ] || fail "clean mark missing from json: $alpha"
rookery clean --unmark alpha >/dev/null

# --- the task store ------------------------------------------------------
[ ! -f "$ROOKERY_BASE/tasks.json" ] || fail "a read created the task store"
[ -z "$(rookery task list)" ] || fail "fresh store lists tasks"
rookery task add "Board task" >/dev/null
rookery task add "Board task" >/dev/null
tasks=$(rookery task list --json)
json_ok "$tasks"
[ "$(printf '%s\n' "$tasks" | jq -s 'length')" -eq 2 ] || fail "duplicate title did not suffix: $tasks"
printf '%s\n' "$tasks" | jq -e 'select(.id == "board-task" and .status == "open" and (.workspaces | length) == 0)' >/dev/null 2>&1 || fail "board-task shape is wrong: $tasks"
printf '%s\n' "$tasks" | jq -e 'select(.id == "board-task-2")' >/dev/null 2>&1 || fail "second id is not suffixed: $tasks"
[ "$(jq -r '.version' "$ROOKERY_BASE/tasks.json")" = "2" ] || fail "store version was not upgraded"
[ "$(jq -r '.tasks | length' "$ROOKERY_BASE/tasks.json")" -eq 2 ] || fail "store document is not the task list"

rookery task assign board-task alpha >/dev/null
[ "$(rookery ls --json | jq -r 'select(.workspace == "alpha") | .task')" = "board-task" ] || fail "assignment is not on the board"
if rookery task assign board-task-2 alpha 2>/dev/null; then fail "reassigning without --move succeeded"; fi
rookery task assign --move board-task-2 alpha >/dev/null
[ "$(rookery ls --json | jq -r 'select(.workspace == "alpha") | .task')" = "board-task-2" ] || fail "--move did not move the workspace"
if rookery task assign board-task missing 2>/dev/null; then fail "assigning a missing workspace succeeded"; fi
if rookery task assign missing alpha --move 2>/dev/null; then fail "assigning to a missing task succeeded"; fi
if rookery task assign board-task default 2>/dev/null; then fail "assigning the primary checkout succeeded"; fi

# A claim renames the workspace; the grouping must follow it.
jj workspace add "$ROOKERY_BASE/${ws_prefix}t-1234" --name t-1234 -r main@origin -m "t-1234: started from main@origin" >/dev/null 2>&1
rookery task assign board-task t-1234 >/dev/null
(
	cd "$ROOKERY_BASE/${ws_prefix}t-1234"
	rookery title "Renamed seat" >/dev/null
)
jj --ignore-working-copy workspace list -T 'name ++ "\n"' | grep -qx "renamed-seat" || fail "title did not rename the workspace"
[ "$(jq -r '.tasks[] | select(.id == "board-task") | .workspaces[]' "$ROOKERY_BASE/tasks.json")" = "renamed-seat" ] || fail "the store kept the pre-rename name"

# Removal drops the row; the marker paths share rip_workspace.
rookery rm --force renamed-seat >/dev/null
if jq -e '.tasks[] | select(.workspaces | index("renamed-seat"))' "$ROOKERY_BASE/tasks.json" >/dev/null 2>&1; then
	fail "the store kept a removed workspace"
fi

# Concurrent writers serialize on the lock and never leave invalid JSON.
for i in 1 2 3 4 5 6 7 8; do
	rookery task add "Parallel $i" >/dev/null &
done
wait
jq -e . "$ROOKERY_BASE/tasks.json" >/dev/null || fail "concurrent adds corrupted the store"
[ "$(rookery task list --json | jq -s '[.[] | select(.id | startswith("parallel"))] | length')" -eq 8 ] || fail "concurrent adds lost tasks"

# Archive only an empty task; done only a task with workspaces.
rookery task add "Archivable" >/dev/null
rookery task archive archivable >/dev/null
printf '%s\n' "$(rookery task list --json)" | jq -e 'select(.id == "archivable" and .status == "archived")' >/dev/null 2>&1 || fail "archive did not mark the task"
if rookery task archive board-task-2 2>/dev/null; then fail "archiving a task with workspaces succeeded"; fi
if rookery task "done" archivable 2>/dev/null; then fail "task done on an empty task succeeded"; fi
rookery task "done" board-task-2 >/dev/null
[ -f "$ROOKERY_BASE/alpha.clean" ] || fail "task done did not mark the workspace"
[ ! -f "$ROOKERY_BASE/beta.clean" ] || fail "task done marked a workspace outside the task"

# --- parent tasks --------------------------------------------------------
rookery task add --id epic "Epic" >/dev/null
rookery task add --id leaf --parent epic "Leaf" >/dev/null
printf '%s\n' "$(rookery task list --json)" | jq -e 'select(.id == "leaf" and .parent == "epic")' >/dev/null 2>&1 || fail "parent was not stored"
printf '%s\n' "$(rookery task list --json)" | jq -e 'select(.id == "epic" and (has("parent") | not))' >/dev/null 2>&1 || fail "a root task grew a parent field"
rookery task list | grep -Eq '^    leaf +open' || fail "task list did not indent the child"
if rookery task add --id deep --parent leaf "Deep" 2>/dev/null; then fail "a two-level parent link was accepted"; fi
if rookery task parent epic leaf 2>/dev/null; then fail "a parent was made a child of its child"; fi
if rookery task parent leaf leaf 2>/dev/null; then fail "a task was made its own parent"; fi
if rookery task parent leaf missing 2>/dev/null; then fail "a missing parent was accepted"; fi

# Facts are additive task fields the board renders; roles follow the tree.
rookery task fact leaf --pr https://example.invalid/pr/9 --report reports/leaf.md >/dev/null
printf '%s\n' "$(rookery task list --json)" | jq -e 'select(.id == "leaf" and .pr == "https://example.invalid/pr/9" and .report == "reports/leaf.md")' >/dev/null 2>&1 || fail "task fact did not store"
out=$(rookery ls --tasks)
printf '%s' "$out" | grep -Fq "orchestrator  Epic" || fail "task-first board did not label the root an orchestrator: $out"
printf '%s' "$out" | grep -Fq "worker  Leaf" || fail "task-first board did not label the child a worker: $out"
printf '%s' "$out" | grep -Fq "pr https://example.invalid/pr/9" || fail "task-first board did not show the PR"
rookery ls --tasks --json | jq -e '[.lanes[].tasks[] | select(.id == "epic" and .role == "orchestrator")] | length == 1' >/dev/null 2>&1 || fail "task-first JSON did not carry the orchestrator role"
rookery ls --tasks --json | jq -e '[.lanes[].tasks[] | select(.id == "epic")][0].children[0] | select(.id == "leaf" and .role == "worker" and .report == "reports/leaf.md")' >/dev/null 2>&1 || fail "task-first JSON did not carry the worker facts"
[ "$(rookery ls --tasks --json | jq -r '[.lanes[].lane] | join(",")')" = "ready,orchestrating,needs_you,review,done,stray,paused" ] || fail "task-first lane vocabulary changed: $(rookery ls --tasks --json | jq -r '[.lanes[].lane] | join(",")')"
rookery ls --tasks --json | jq -e '[.lanes[] | select(.lane == "ready") | .tasks[] | select(.id == "epic")] | length == 1' >/dev/null 2>&1 || fail "a task with no work is not ready"
printf '%s' "$out" | grep -Fq "NEEDS YOU (" || fail "task-first text lost the needs-you heading: $out"
if rookery ls --tasks --board 2>/dev/null; then fail "--tasks accepted --board"; fi
if rookery task fact leaf --clear --pr x 2>/dev/null; then fail "--clear accepted a fact"; fi
rookery task fact leaf --clear >/dev/null
printf '%s\n' "$(rookery task list --json)" | jq -e 'select(.id == "leaf" and (has("pr") | not) and (has("report") | not))' >/dev/null 2>&1 || fail "--clear did not drop the facts"

if rookery task archive epic 2>/dev/null; then fail "archiving a parent with an open child succeeded"; fi
rookery task parent --clear leaf >/dev/null
printf '%s\n' "$(rookery task list --json)" | jq -e 'select(.id == "leaf" and (has("parent") | not))' >/dev/null 2>&1 || fail "--clear did not make a root"
rookery task parent leaf epic >/dev/null
rookery task archive leaf >/dev/null
rookery task archive epic >/dev/null

# --- JSON task add and headless create ------------------------------------
out=$(rookery task add --json "JSON task")
json_ok "$out"
[ "$(printf '%s\n' "$out" | wc -l)" -eq 1 ] || fail "task add --json printed more than one line: $out"
printf '%s' "$out" | jq -e '.id == "json-task" and .parent == null' >/dev/null 2>&1 || fail "task add --json root shape is wrong: $out"
out=$(rookery task add --json --parent json-task "JSON child")
json_ok "$out"
printf '%s' "$out" | jq -e '.id == "json-child" and .parent == "json-task"' >/dev/null 2>&1 || fail "task add --json parent shape is wrong: $out"
rookery task list | grep -Eq '^    json-child +open' || fail "task add --json changed the human task list"
rookery task archive json-child >/dev/null
rookery task archive json-task >/dev/null

mkdir -p "$work/noagent-bin"
cat >"$work/noagent-bin/opencode" <<EOF
#!$bash_bin
printf 'launched\n' >>"$work/noagent.log"
EOF
chmod +x "$work/noagent-bin/opencode"
hook_marker="$work/create-hook-ran"
pre_hook="printf 'pre\n' >'$hook_marker'"
post_hook="printf 'post\n' >>'$hook_marker'; printf 'hook stdout\n'"
rookery task add --id create-task "Create task" >/dev/null
out=$(PATH="$work/noagent-bin:$PATH" \
	ROOKERY_TASK_ASSIGN=create-task \
	ROOKERY_HOOK_PRE_CREATE="$pre_hook" \
	ROOKERY_HOOK_POST_CREATE="$post_hook" \
	rookery create create-ws --json 2>"$work/create.err")
json_ok "$out"
[ "$(printf '%s\n' "$out" | wc -l)" -eq 1 ] || fail "create --json printed more than one line: $out"
printf '%s' "$out" | jq -e '.workspace == "create-ws"' >/dev/null 2>&1 || fail "create --json workspace is wrong: $out"
create_dir=$(printf '%s' "$out" | jq -r '.dir')
case "$create_dir" in
/*) ;;
*) fail "create --json dir is not absolute: $out" ;;
esac
[ "$create_dir" = "$(realpath -m "$ROOKERY_BASE/${ws_prefix}create-ws")" ] || fail "create --json dir is wrong: $out"
[ -d "$create_dir" ] || fail "create --json did not create the workspace directory: $out"
jj --ignore-working-copy workspace list -T 'name ++ "\n"' | grep -qx "create-ws" || fail "create --json did not add a jj workspace"
[ ! -e "$work/noagent.log" ] || fail "create --json launched an agent"
grep -Fq "hook stdout" "$work/create.err" || fail "create --json lost hook output on stderr: $(cat "$work/create.err")"
[ "$(cat "$hook_marker" 2>/dev/null || true)" = "$(printf 'pre\npost')" ] || fail "create --json did not run both create hooks"
printf '%s\n' "$(rookery task list --json)" | jq -e 'select(.id == "create-task" and (.workspaces | index("create-ws") != null))' >/dev/null 2>&1 || fail "create --json did not honor ROOKERY_TASK_ASSIGN"

if out=$(rookery create create-ws --json 2>"$work/create-existing.err"); then
	fail "create --json accepted an existing workspace"
fi
[ -z "$out" ] || fail "create --json printed stdout on refusal: $out"
grep -Fq "already exists" "$work/create-existing.err" || fail "create --json did not report the existing workspace: $(cat "$work/create-existing.err")"
mkdir -p "$ROOKERY_BASE/${ws_prefix}occupied"
if out=$(rookery create occupied --json 2>"$work/create-dir.err"); then
	fail "create --json accepted an existing directory"
fi
[ -z "$out" ] || fail "create --json printed stdout on directory refusal: $out"
grep -Fq "path already exists" "$work/create-dir.err" || fail "create --json did not report the existing directory: $(cat "$work/create-dir.err")"
rmdir "$ROOKERY_BASE/${ws_prefix}occupied"

rookery rm --force create-ws >/dev/null
rookery task archive create-task >/dev/null

# Recursive done marks the whole subtree; plain done refuses a lead.
rookery task add --id lead-task "Lead task" >/dev/null
rookery task add --id worker-task --parent lead-task "Worker task" >/dev/null
rookery task assign worker-task beta >/dev/null
if rookery task "done" lead-task 2>/dev/null; then fail "task done ignored an open child"; fi
rookery task "done" --recursive lead-task >/dev/null
[ -f "$ROOKERY_BASE/beta.clean" ] || fail "recursive task done missed the child workspace"
rookery task assign --move board-task beta >/dev/null

# --- cleanup -------------------------------------------------------------
# beta is not part of board-task-2; mark it and give it work that forbids
# removal.
rookery clean beta >/dev/null
(
	cd "$ROOKERY_BASE/${ws_prefix}beta"
	echo beta >b.txt
	jj describe -m "beta: work" >/dev/null 2>&1
)
out=$(rookery clean --apply)
printf '%s' "$out" | grep -Fq "keeping 'beta' (task 'board-task' open)" || fail "clean --apply removed an open task's workspace: $out"
[ -d "$ROOKERY_BASE/${ws_prefix}beta" ] || fail "clean --apply removed beta"
[ -d "$ROOKERY_BASE/${ws_prefix}alpha" ] && fail "clean --apply kept a marked, merged workspace"
printf '%s\n' "$(rookery task list --json)" | jq -e 'select(.id == "board-task-2" and .status == "archived")' >/dev/null 2>&1 || fail "a done task whose last workspace was removed did not archive"

# A live process also protects a marked empty workspace.
jj workspace add "$ROOKERY_BASE/${ws_prefix}gamma" --name gamma -r main@origin -m "gamma: started from main@origin" >/dev/null 2>&1
rookery clean gamma >/dev/null
(
	cd "$ROOKERY_BASE/${ws_prefix}gamma"
	exec sleep 30
) &
sleeper=$!
sleep 0.3
out=$(rookery clean --apply)
printf '%s' "$out" | grep -Fq "keeping 'gamma' (live process)" || fail "clean --apply ignored a live process: $out"
kill "$sleeper" 2>/dev/null || true
wait "$sleeper" 2>/dev/null || true
out=$(rookery clean --apply)
printf '%s' "$out" | grep -Fq "removed 'gamma'" || fail "clean --apply did not remove the idle workspace: $out"
[ ! -d "$ROOKERY_BASE/${ws_prefix}gamma" ] || fail "gamma survived the sweep"
[ ! -f "$ROOKERY_BASE/gamma.clean" ] || fail "the clean marker survived removal"

# A parked workspace outranks the cleanup mark, like every gc gate.
jj workspace add "$ROOKERY_BASE/${ws_prefix}delta" --name delta -r main@origin -m "delta: started from main@origin" >/dev/null 2>&1
rookery wait delta "external blocker" >/dev/null
rookery clean delta >/dev/null
out=$(rookery clean --apply)
printf '%s' "$out" | grep -Fq "keeping 'delta' (parked)" || fail "clean --apply ignored the wait marker: $out"
[ -d "$ROOKERY_BASE/${ws_prefix}delta" ] || fail "clean --apply removed a parked workspace"
rookery go delta >/dev/null
out=$(rookery clean --apply)
printf '%s' "$out" | grep -Fq "removed 'delta'" || fail "clean --apply did not remove delta after go: $out"

# --current resolves from inside the workspace and refuses the primary.
(
	cd "$ROOKERY_BASE/${ws_prefix}beta"
	rookery clean --current >/dev/null
	[ -f "$ROOKERY_BASE/beta.clean" ] || fail "clean --current did not mark beta"
	rookery clean --unmark --current >/dev/null
	[ ! -f "$ROOKERY_BASE/beta.clean" ] || fail "clean --unmark --current kept the marker"
)
if (cd "$work/repo" && rookery clean --current 2>/dev/null); then fail "clean --current accepted the primary checkout"; fi

# --- seats ---------------------------------------------------------------
export FAKE_PANE_CWD="$ROOKERY_BASE/${ws_prefix}beta"
rookery open beta | grep -Fq "opened 'beta'" || fail "open did not report the workspace"
grep -Fqx "focus w1:t1" "$FAKE_HERDR_LOG" || fail "open did not focus the pane's tab"
rookery task assign board-task beta >/dev/null
rookery open board-task | grep -Fq "opened 'beta'" || fail "open by task did not resolve beta"

# With no pane in the workspace, open starts a seat in a new tab and reuses the
# existing workspace instead of creating another one.
export FAKE_PANE_CWD=/nonexistent
: >"$FAKE_HERDR_LOG"
out=$(rookery open beta)
printf '%s' "$out" | grep -Fq "opened 'beta' in a new tab" || fail "open did not start a seat: $out"
grep -Fqx "run cd $ROOKERY_BASE/${ws_prefix}beta && exec opencode" "$FAKE_HERDR_LOG" || fail "open did not run the agent in the workspace: $(cat "$FAKE_HERDR_LOG")"
if grep -q '^focus ' "$FAKE_HERDR_LOG"; then fail "open focused a tab while starting a seat"; fi
if jj --ignore-working-copy workspace list -T 'name ++ "\n"' | grep -qx "beta-2"; then fail "open created a second workspace"; fi

# A task target resolves and starts the same way.
: >"$FAKE_HERDR_LOG"
out=$(rookery open board-task)
printf '%s' "$out" | grep -Fq "opened 'beta' in a new tab" || fail "open by task did not start beta: $out"
grep -Fqx "run cd $ROOKERY_BASE/${ws_prefix}beta && exec opencode" "$FAKE_HERDR_LOG" || fail "open by task ran in the wrong workspace: $(cat "$FAKE_HERDR_LOG")"

# A live workspace still refuses a second agent.
(
	cd "$ROOKERY_BASE/${ws_prefix}beta"
	exec sleep 30
) &
sleeper=$!
sleep 0.3
: >"$FAKE_HERDR_LOG"
if out=$(rookery open beta 2>&1); then fail "open started an agent in a live workspace"; fi
printf '%s' "$out" | grep -Fq "already has a live session" || fail "open did not report the live workspace: $out"
[ ! -s "$FAKE_HERDR_LOG" ] || fail "open started a pane in a live workspace: $(cat "$FAKE_HERDR_LOG")"
kill "$sleeper" 2>/dev/null || true
wait "$sleeper" 2>/dev/null || true

if rookery open missing 2>/dev/null; then fail "open accepted an unknown name"; fi
if rookery open default 2>/dev/null; then fail "open accepted the primary checkout"; fi

# herdr --task starts a new workspace and assigns it.
seat=$(rookery herdr --task board-task --json)
[ "$(printf '%s' "$seat" | jq -r '.task_id')" = "board-task" ] || fail "herdr --task did not report the task: $seat"
ws=$(printf '%s' "$seat" | jq -r '.task')
[ "$ws" = "board-task" ] || fail "herdr --task picked an unexpected workspace name: $seat"
names=$(jj --ignore-working-copy workspace list -T 'name ++ "\n"' 2>&1)
printf '%s\n' "$names" | grep -qx "board-task" || fail "herdr --task did not create the workspace (cwd=$PWD root=$(jj workspace root 2>&1), names=$names)"
printf '%s\n' "$(jq -r '.tasks[] | select(.id == "board-task") | .workspaces[]' "$ROOKERY_BASE/tasks.json")" | grep -qx "board-task" || fail "herdr --task did not assign the workspace"
seat2=$(rookery herdr --task board-task --json)
[ "$(printf '%s' "$seat2" | jq -r '.task')" = "board-task-2" ] || fail "a second seat did not suffix: $seat2"
if rookery herdr --task missing 2>/dev/null; then fail "herdr --task accepted an unknown task"; fi
if rookery herdr --task archivable 2>/dev/null; then fail "herdr --task accepted an archived task"; fi

# --- task lifecycle ------------------------------------------------------
# An open task holds its workspaces out of gc and out of the cleanup sweep,
# even after a worker marks itself. Only `task done` by an ungrouped caller
# releases them, and the last removal archives the task.
jj workspace add "$ROOKERY_BASE/${ws_prefix}epsilon" --name epsilon -r main@origin -m "epsilon: started from main@origin" >/dev/null 2>&1
rookery task add --id lifecycle "Lifecycle" >/dev/null
rookery task assign lifecycle epsilon >/dev/null
rookery task note lifecycle "decision: keep the daemon" >/dev/null
printf '%s\n' "$(rookery task list --json)" | jq -e 'select(.id == "lifecycle" and (.notes | contains("decision: keep the daemon")))' >/dev/null 2>&1 || fail "task note did not persist"
if (cd "$ROOKERY_BASE/${ws_prefix}epsilon" && rookery task "done" lifecycle 2>/dev/null); then
	fail "a grouped worker finished its own task"
fi
rookery clean epsilon >/dev/null
out=$(rookery clean --apply)
printf '%s' "$out" | grep -Fq "keeping 'epsilon' (task 'lifecycle' open)" || fail "clean --apply ignored the open task: $out"
[ -d "$ROOKERY_BASE/${ws_prefix}epsilon" ] || fail "clean --apply removed an open task workspace"
touch -d "2 days ago" "$ROOKERY_BASE/${ws_prefix}epsilon"
out=$(rookery gc)
printf '%s' "$out" | grep -Fq "keeping 'epsilon' (task 'lifecycle' open)" || fail "gc reclaimed an open task workspace: $out"
[ -d "$ROOKERY_BASE/${ws_prefix}epsilon" ] || fail "gc removed an open task workspace"
tmp=$(mktemp)
jq '.tasks |= map(if .id == "lifecycle" then .updated = 1 else . end)' "$ROOKERY_BASE/tasks.json" >"$tmp"
mv "$tmp" "$ROOKERY_BASE/tasks.json"
out=$(rookery gc)
printf '%s' "$out" | grep -Fq "task 'lifecycle' has been open" || fail "gc did not nudge a stale open task: $out"
rookery task "done" lifecycle >/dev/null
printf '%s\n' "$(rookery task list --json)" | jq -e 'select(.id == "lifecycle" and .status == "done")' >/dev/null 2>&1 || fail "task done did not set the status"
out=$(rookery clean --apply)
printf '%s' "$out" | grep -Fq "removed 'epsilon'" || fail "clean --apply did not release a done task workspace: $out"
printf '%s\n' "$(rookery task list --json)" | jq -e 'select(.id == "lifecycle" and .status == "archived")' >/dev/null 2>&1 || fail "the last workspace removal did not archive the task"

# A done task with real work stays visible: clean --apply keeps the workspace
# and archive refuses until the work is resolved or deliberately discarded.
jj workspace add "$ROOKERY_BASE/${ws_prefix}zeta" --name zeta -r main@origin -m "zeta: started from main@origin" >/dev/null 2>&1
rookery task add --id lifecycle-work "Lifecycle work" >/dev/null
rookery task assign lifecycle-work zeta >/dev/null
(
	cd "$ROOKERY_BASE/${ws_prefix}zeta"
	echo work >z.txt
	jj describe -m "zeta: work" >/dev/null 2>&1
)
rookery task "done" lifecycle-work >/dev/null
out=$(rookery clean --apply)
printf '%s' "$out" | grep -Fq "keeping 'zeta' (unpushed)" || fail "clean --apply removed a done task's unpushed work: $out"
if rookery task archive lifecycle-work 2>/dev/null; then fail "archive accepted a done task with a workspace"; fi
rookery rm --force zeta >/dev/null
printf '%s\n' "$(rookery task list --json)" | jq -e 'select(.id == "lifecycle-work" and .status == "archived")' >/dev/null 2>&1 || fail "discarding the last workspace did not archive the done task"

# A corrupt store is reported by its owners and never rewritten by a read.
jj workspace add "$ROOKERY_BASE/${ws_prefix}eta" --name eta -r main@origin -m "eta: started from main@origin" >/dev/null 2>&1
printf 'garbage\n' >"$ROOKERY_BASE/tasks.json"
out=$(rookery gc 2>&1)
printf '%s' "$out" | grep -Fq "task store is unreadable" || fail "gc ignored an unreadable task store: $out"
[ -d "$ROOKERY_BASE/${ws_prefix}eta" ] || fail "gc removed a workspace with an unreadable task store"
if rookery task list 2>/dev/null; then fail "task list accepted a corrupt store"; fi
rookery ls --json >/dev/null || fail "the JSON board failed on a corrupt store"
grep -qx 'garbage' "$ROOKERY_BASE/tasks.json" || fail "a read rewrote the corrupt store"

# The corrupt-store probe above deliberately leaves garbage; the cleanup-gate
# and lead-seat fixtures need a readable store.
printf '{"version":2,"tasks":[]}\n' >"$ROOKERY_BASE/tasks.json"

# --- facts and the cleanup gate -----------------------------------------
rookery task add --id facts "Facts" >/dev/null
rookery task fact facts --pr https://example.invalid/pr/3 --pr-state merged >/dev/null
printf '%s\n' "$(rookery task list --json)" | jq -e 'select(.id == "facts" and .pr_state == "merged")' >/dev/null 2>&1 || fail "pr_state was not stored"
if rookery task fact facts --pr-state bogus 2>/dev/null; then fail "an invalid PR state was accepted"; fi
rookery task add --id bare-facts "Bare facts" >/dev/null
if rookery task fact bare-facts --pr-state merged 2>/dev/null; then fail "a PR state without a PR was accepted"; fi
rookery task fact facts --pr "" >/dev/null
printf '%s\n' "$(rookery task list --json)" | jq -e 'select(.id == "facts" and (has("pr") | not) and (has("pr_state") | not))' >/dev/null 2>&1 || fail "clearing the PR left its state behind"
rookery task archive facts >/dev/null
rookery task archive bare-facts >/dev/null

mkdir -p "$work/reports"
printf 'ok\n' >"$work/reports/gate.md"
jj workspace add "$ROOKERY_BASE/${ws_prefix}gate-ws" --name gate-ws -r main@origin -m "gate-ws: started from main@origin" >/dev/null 2>&1
rookery task add --id gate "Gate" >/dev/null
rookery task assign gate gate-ws >/dev/null
rookery task fact gate --pr https://example.invalid/pr/9 --pr-state merged --report "$work/reports/gate.md" >/dev/null
rookery task "done" gate >/dev/null
gate=$(rookery ls --tasks --json | jq -c --arg id gate '[.. | objects | select(.id == $id)][0]')
[ "$(printf '%s' "$gate" | jq -r '.cleanup_eligible')" = "true" ] || fail "a fully merged, reported task is not eligible: $gate"
[ "$(printf '%s' "$gate" | jq -r '.cleanup_blockers | length')" -eq 0 ] || fail "an eligible task has blockers: $gate"

# `why` explains the same gate; its failed lines are the JSON blockers.
before=$(sha256sum "$ROOKERY_BASE/tasks.json")
why=$(rookery why gate)
after=$(sha256sum "$ROOKERY_BASE/tasks.json")
[ "$before" = "$after" ] || fail "why wrote the task store"
printf '%s' "$why" | grep -Fq "cleanup eligible" || fail "why did not report the clean gate: $why"
printf '%s' "$why" | grep -Fq "PASS status done" || fail "why missed the status: $why"
printf '%s' "$why" | grep -Fq "PASS pr merged (gate)" || fail "why missed the merged PR: $why"
printf '%s' "$why" | grep -Fq "PASS report present (" || fail "why missed the report: $why"

# An open PR refuses the gate.
rookery task fact gate --pr-state open >/dev/null
gate=$(rookery ls --tasks --json | jq -c --arg id gate '[.. | objects | select(.id == $id)][0]')
[ "$(printf '%s' "$gate" | jq -r '.cleanup_eligible')" = "false" ] || fail "an open PR stayed eligible: $gate"
[ "$(printf '%s' "$gate" | jq -r '[.cleanup_blockers[] | select(startswith("pr open"))] | length')" -eq 1 ] || fail "the open PR blocker is missing: $gate"
why=$(rookery why gate)
printf '%s' "$why" | grep -Fq "cleanup blocked" || fail "why did not report the open PR: $why"
printf '%s' "$why" | grep -Fq "FAIL pr open (gate)" || fail "why missed the open PR: $why"

# A closed PR also blocks: only merged releases cleanup.
rookery task fact gate --pr-state closed >/dev/null
gate=$(rookery ls --tasks --json | jq -c --arg id gate '[.. | objects | select(.id == $id)][0]')
[ "$(printf '%s' "$gate" | jq -r '.cleanup_eligible')" = "false" ] || fail "a closed PR stayed eligible: $gate"
[ "$(printf '%s' "$gate" | jq -r '[.cleanup_blockers[] | select(startswith("pr closed"))] | length')" -eq 1 ] || fail "the closed PR blocker is missing: $gate"
why=$(rookery why gate)
printf '%s' "$why" | grep -Fq "FAIL pr closed (gate)" || fail "why missed the closed PR: $why"
rookery task fact gate --pr-state merged >/dev/null

# A missing report refuses the gate; restoring it clears the refusal.
mv "$work/reports/gate.md" "$work/reports/gate.md.away"
gate=$(rookery ls --tasks --json | jq -c --arg id gate '[.. | objects | select(.id == $id)][0]')
[ "$(printf '%s' "$gate" | jq -r '[.cleanup_blockers[] | select(startswith("report missing"))] | length')" -eq 1 ] || fail "the missing report blocker is missing: $gate"
why=$(rookery why gate)
printf '%s' "$why" | grep -Fq "FAIL report missing (" || fail "why missed the missing report: $why"
mv "$work/reports/gate.md.away" "$work/reports/gate.md"

# Unpushed work refuses the gate.
jj workspace add "$ROOKERY_BASE/${ws_prefix}gate-work" --name gate-work -r main@origin -m "gate-work: started from main@origin" >/dev/null 2>&1
(
	cd "$ROOKERY_BASE/${ws_prefix}gate-work"
	echo work >g.txt
	jj describe -m "gate-work: work" >/dev/null 2>&1
)
rookery task add --id gate-work "Gate work" >/dev/null
rookery task assign gate-work gate-work >/dev/null
rookery task "done" gate-work >/dev/null
gatework=$(rookery ls --tasks --json | jq -c --arg id gate-work '[.. | objects | select(.id == $id)][0]')
[ "$(printf '%s' "$gatework" | jq -r '[.cleanup_blockers[] | select(startswith("unpushed"))] | length')" -eq 1 ] || fail "the unpushed blocker is missing: $gatework"
why=$(rookery why gate-work)
printf '%s' "$why" | grep -Fq "FAIL unpushed gate-work" || fail "why missed the unpushed workspace: $why"

# A parked worker refuses the gate.
rookery wait gate-work "external review" >/dev/null
gatework=$(rookery ls --tasks --json | jq -c --arg id gate-work '[.. | objects | select(.id == $id)][0]')
[ "$(printf '%s' "$gatework" | jq -r '[.cleanup_blockers[] | select(startswith("wait "))] | length')" -eq 1 ] || fail "the wait blocker is missing: $gatework"
why=$(rookery why gate-work)
printf '%s' "$why" | grep -Fq "FAIL wait gate-work (external review)" || fail "why missed the wait: $why"
rookery go gate-work >/dev/null

# A child task has no gate of its own; the command names its root.
rookery task add --id why-parent "Why parent" >/dev/null
rookery task add --id why-child --parent why-parent "Why child" >/dev/null
if out=$(rookery why why-child 2>&1); then fail "why explained a worker"; fi
printf '%s' "$out" | grep -Fq "worker of 'why-parent'" || fail "why did not name the worker's root: $out"
rookery task archive why-child >/dev/null
rookery task archive why-parent >/dev/null
if out=$(rookery why missing-task 2>&1); then fail "why explained a missing task"; fi
printf '%s' "$out" | grep -Fq "no visible task named 'missing-task'" || fail "why did not report the missing task: $out"

# --- review handoff ------------------------------------------------------
# A root with two workers: one merged PR with a report, one open PR with
# unpushed work. `review` prints the facts and the next command, never runs it.
rookery task add --id review-root "Review root" >/dev/null
rookery task add --id review-a --parent review-root "Review A" >/dev/null
rookery task add --id review-b --parent review-root "Review B" >/dev/null
jj workspace add "$ROOKERY_BASE/${ws_prefix}review-a" --name review-a -r main@origin -m "review-a: started from main@origin" >/dev/null 2>&1
jj workspace add "$ROOKERY_BASE/${ws_prefix}review-b" --name review-b -r main@origin -m "review-b: started from main@origin" >/dev/null 2>&1
(
	cd "$ROOKERY_BASE/${ws_prefix}review-b"
	echo work >review.txt
	jj describe -m "review-b: work" >/dev/null 2>&1
)
rookery task assign review-a review-a >/dev/null
rookery task assign review-b review-b >/dev/null
printf 'a\n' >"$work/reports/review-a.md"
rookery task fact review-a --pr https://example.invalid/pr/a --pr-state merged --report "$work/reports/review-a.md" >/dev/null
rookery task fact review-b --pr https://example.invalid/pr/b --pr-state open >/dev/null
before=$(sha256sum "$ROOKERY_BASE/tasks.json")
review=$(rookery review review-root)
after=$(sha256sum "$ROOKERY_BASE/tasks.json")
[ "$before" = "$after" ] || fail "review wrote the task store"
printf '%s' "$review" | grep -Fq "worker review-a" || fail "review missed worker a: $review"
printf '%s' "$review" | grep -Fq "worker review-b" || fail "review missed worker b: $review"
printf '%s' "$review" | grep -Fq "pr https://example.invalid/pr/a (merged)" || fail "review missed the merged PR: $review"
printf '%s' "$review" | grep -Fq "pr https://example.invalid/pr/b (open)" || fail "review missed the open PR: $review"
printf '%s' "$review" | grep -Fq "report $work/reports/review-a.md (present)" || fail "review missed the report: $review"
printf '%s' "$review" | grep -Fq "cd $ROOKERY_BASE/${ws_prefix}review-b && jjpush" || fail "review missed the landing command: $review"
printf '%s' "$review" | grep -Fq "gh pr view https://example.invalid/pr/b" || fail "review missed the PR view command: $review"
printf '%s' "$review" | grep -Fq "jj log -r " || fail "review missed the jj log command: $review"
printf '%s' "$review" | grep -Fq "jj diff --stat -r " || fail "review missed the diff command: $review"

# A worker cannot hand off the task; the lead or the person runs it.
if out=$(cd "$ROOKERY_BASE/${ws_prefix}review-a" && rookery review review-root 2>&1); then
	fail "review accepted a grouped caller"
fi
printf '%s' "$out" | grep -Fq "grouped under 'review-root'" || fail "review did not refuse the worker: $out"

# A child review names its root.
review=$(rookery review review-a)
printf '%s' "$review" | grep -Fq "worker of review-root" || fail "child review lost its root: $review"

# A closed PR still shows the gh inspect command in the review handoff.
rookery task fact review-b --pr-state closed >/dev/null
review=$(rookery review review-root)
printf '%s' "$review" | grep -Fq "pr https://example.invalid/pr/b (closed)" || fail "review missed the closed PR: $review"
printf '%s' "$review" | grep -Fq "gh pr view https://example.invalid/pr/b" || fail "review dropped gh pr view for a closed PR: $review"

# Clean up the fixture so the audit and lane assertions stay about their own.
rookery rm --force review-a >/dev/null
rookery rm --force review-b >/dev/null
rookery task archive review-a >/dev/null
rookery task archive review-b >/dev/null
rookery task archive review-root >/dev/null

# --- the lead seat -------------------------------------------------------
jj workspace add "$ROOKERY_BASE/${ws_prefix}lead-seat" --name lead-seat -r main@origin -m "lead-seat: started from main@origin" >/dev/null 2>&1
jj workspace add "$ROOKERY_BASE/${ws_prefix}lead-worker" --name lead-worker -r main@origin -m "lead-worker: started from main@origin" >/dev/null 2>&1
rookery task add --id lead-gate "Lead gate" >/dev/null
rookery task assign lead-gate lead-worker >/dev/null
if rookery task lead lead-gate 2>/dev/null; then fail "task lead accepted the primary checkout"; fi
if (cd "$ROOKERY_BASE/${ws_prefix}lead-worker" && rookery task lead lead-gate 2>/dev/null); then fail "task lead accepted a grouped workspace"; fi
(
	cd "$ROOKERY_BASE/${ws_prefix}lead-seat"
	rookery task lead lead-gate >/dev/null
)
printf '%s\n' "$(rookery task list --json)" | jq -e 'select(.id == "lead-gate" and .orchestrator == "lead-seat")' >/dev/null 2>&1 || fail "the lead seat was not stored"
if rookery task assign lead-gate lead-seat 2>/dev/null; then fail "task assign grouped the lead seat"; fi

# A rename follows the lead link.
jj workspace add "$ROOKERY_BASE/${ws_prefix}t-5678" --name t-5678 -r main@origin -m "t-5678: started from main@origin" >/dev/null 2>&1
rookery task add --id rename-lead "Rename lead" >/dev/null
(
	cd "$ROOKERY_BASE/${ws_prefix}t-5678"
	rookery task lead rename-lead >/dev/null
	rookery title "Renamed lead" >/dev/null
)
printf '%s\n' "$(rookery task list --json)" | jq -e 'select(.id == "rename-lead" and .orchestrator == "renamed-lead")' >/dev/null 2>&1 || fail "the lead link did not follow the rename"
rookery task "done" rename-lead >/dev/null
rookery task release rename-lead >/dev/null
rookery task archive rename-lead >/dev/null
rookery rm --force renamed-lead >/dev/null

# Done keeps the lead seat; clean and archive both respect it.
rookery task "done" lead-gate >/dev/null
[ -f "$ROOKERY_BASE/lead-worker.clean" ] || fail "task done did not mark the worker"
[ ! -f "$ROOKERY_BASE/lead-seat.clean" ] || fail "task done marked the lead seat"
out=$(rookery clean --apply)
printf '%s' "$out" | grep -Fq "removed 'lead-worker'" || fail "clean --apply did not release the worker: $out"
[ -d "$ROOKERY_BASE/${ws_prefix}lead-seat" ] || fail "clean --apply removed the lead seat"
if rookery task archive lead-gate 2>/dev/null; then fail "archive accepted a task with a lead seat"; fi

# A live lead seat refuses release until the person closes it.
rookery clean lead-seat >/dev/null
(
	cd "$ROOKERY_BASE/${ws_prefix}lead-seat"
	exec sleep 30
) &
sleeper=$!
sleep 0.3
if out=$(rookery task release lead-gate 2>&1); then fail "task release accepted a live lead seat"; fi
printf '%s' "$out" | grep -Fq "still active" || fail "task release did not report the live seat: $out"
kill "$sleeper" 2>/dev/null || true
wait "$sleeper" 2>/dev/null || true

out=$(rookery clean --apply)
printf '%s' "$out" | grep -Fq "keeping 'lead-seat' (task 'lead-gate' lead)" || fail "clean --apply ignored the lead seat: $out"
[ -d "$ROOKERY_BASE/${ws_prefix}lead-seat" ] || fail "clean --apply removed a marked lead seat"

rookery task release lead-gate >/dev/null
rookery task archive lead-gate >/dev/null
printf '%s\n' "$(rookery task list --json)" | jq -e 'select(.id == "lead-gate" and .status == "archived")' >/dev/null 2>&1 || fail "the released task did not archive"
out=$(rookery clean --apply)
printf '%s' "$out" | grep -Fq "removed 'lead-seat'" || fail "clean --apply kept the released lead seat: $out"

# --- the Rex launcher ----------------------------------------------------
bash_bin="$(command -v bash)"
cat >"$work/bin/rex" <<EOF
#!$bash_bin
set -euo pipefail
log="\${FAKE_REX_LOG:-$work/rex.log}"
printf '%s\n' "\$*" >>"\$log"
while [ "\${1:-}" = "--autostart=false" ] || [ "\${1:-}" = "--timeout" ]; do
  if [ "\${1:-}" = "--autostart=false" ]; then
    shift
  else
    shift 2
  fi
done
case "\${1:-}" in
  session)
    [ "\${2:-}" = "ls" ] || exit 2
    if [ -n "\${FAKE_REX_SESSIONS:-}" ]; then
      sessions="\$FAKE_REX_SESSIONS"
    else
      sessions='[{"session_id":"session:test","label":"test"}]'
    fi
    printf '{"sessions":%s}\n' "\$sessions"
    ;;
  window)
    [ "\${2:-}" = "new" ] || exit 2
    label="\${3:-}"
    printf '{"session_id":"session:test","window_id":"window:%s","block_ids":["block:%s"]}\n' "\$label" "\$label"
    if [ -z "\${FAKE_REX_NO_CLAIM:-}" ] && [ -n "\${ROOKERY_REX_SEAT_DIR:-}" ]; then
      mkdir -p "\$ROOKERY_REX_SEAT_DIR"
      printf 'block:%s\n' "\$label" >"\$ROOKERY_REX_SEAT_DIR/ses_rex_test.\${FAKE_REX_CLAIM_PID:-0}"
    fi
    ;;
  block)
    case "\${2:-}" in
      ls)
        if [ -n "\${FAKE_REX_BLOCKS:-}" ]; then
          printf '%s\n' "\$FAKE_REX_BLOCKS"
        else
          printf 'block:caller\nblock:rex-task\nblock:rex-task-2\n'
        fi
        ;;
      inspect)
        printf '{"session_id":"%s","block":{"block_id":"%s","window_id":"%s"}}\n' \
          "\${FAKE_REX_BLOCK_SESSION:-session:test}" "\${3:-}" "\${FAKE_REX_BLOCK_WINDOW:-window:test}"
        ;;
      *) exit 2 ;;
    esac
    ;;
  *) exit 2 ;;
esac
EOF
chmod +x "$work/bin/rex"

mkdir -p "$work/rex-seat"
export ROOKERY_REX_SEAT_DIR="$work/rex-seat"
export REX_BIN="$work/bin/rex"
export FAKE_REX_LOG="$work/rex.log"
export FAKE_REX_CLAIM_PID=$$
: >"$FAKE_REX_LOG"
unset REX_BLOCK OPENCODE_SESSION_ID

rookery task add --id rex-task "Rex task" >/dev/null
seat=$(rookery rex --task rex-task --json --wait=5)
[ "$(printf '%s' "$seat" | jq -r '.task')" = "rex-task" ] || fail "rex did not report the workspace: $seat"
[ "$(printf '%s' "$seat" | jq -r '.task_id')" = "rex-task" ] || fail "rex did not report the task: $seat"
[ "$(printf '%s' "$seat" | jq -r '.rex_block')" = "block:rex-task" ] || fail "rex did not return the block: $seat"
[ "$(printf '%s' "$seat" | jq -r '.agent_session')" = "ses_rex_test" ] || fail "rex did not wait for the session: $seat"
[ "$(printf '%s' "$seat" | jq -r '.ready')" = "true" ] || fail "rex did not report ready: $seat"
[ -d "$(printf '%s' "$seat" | jq -r '.dir')" ] || fail "rex reported a missing directory: $seat"
printf '%s\n' "$(jq -r '.tasks[] | select(.id == "rex-task") | .workspaces[]' "$ROOKERY_BASE/tasks.json")" | grep -qx "rex-task" || fail "rex did not assign the workspace to the task"
grep -F 'window new rex-task -s session:test' "$FAKE_REX_LOG" >/dev/null || fail "rex did not target the session: $(cat "$FAKE_REX_LOG")"
grep -F -- '-- opencode' "$FAKE_REX_LOG" >/dev/null || fail "rex did not start the agent: $(cat "$FAKE_REX_LOG")"

# A second seat suffixes the name and leaves the focus alone.
seat2=$(rookery rex --task rex-task --json --no-focus --wait=5)
[ "$(printf '%s' "$seat2" | jq -r '.task')" = "rex-task-2" ] || fail "a second rex seat did not suffix: $seat2"
grep -F 'window new rex-task-2' "$FAKE_REX_LOG" | grep -Fq -- '--focus=false' || fail "rex did not pass --focus=false: $(cat "$FAKE_REX_LOG")"

# The caller's rex-seat claim picks the live pane without REX_BLOCK.
printf 'block:caller\n' >"$work/rex-seat/ses_caller.$$"
before=$(wc -l <"$FAKE_REX_LOG")
OPENCODE_SESSION_ID=ses_caller rookery rex --task rex-task --json --wait=5 >/dev/null
tail -n +"$((before + 1))" "$FAKE_REX_LOG" | grep -Fq -- '-s block:caller' || fail "rex did not use the caller's claim"

# An explicit session wins over every claim.
before=$(wc -l <"$FAKE_REX_LOG")
rookery rex --task rex-task --session session:explicit --json --wait=5 >/dev/null
tail -n +"$((before + 1))" "$FAKE_REX_LOG" | grep -Fq -- '-s session:explicit' || fail "rex ignored --session"

# With no caller context, one Rex session is usable and several refuse.
before=$(wc -l <"$FAKE_REX_LOG")
FAKE_REX_SESSIONS='[{"session_id":"session:one"}]' rookery rex --task rex-task --json --wait=5 >/dev/null
tail -n +"$((before + 1))" "$FAKE_REX_LOG" | grep -Fq -- '-s session:one' || fail "rex did not use the only session"
if out=$(FAKE_REX_SESSIONS='[{"session_id":"session:a"},{"session_id":"session:b"}]' rookery rex --task rex-task --json 2>&1); then
	fail "rex guessed between two sessions"
fi
printf '%s' "$out" | grep -Fq "2 Rex sessions are running" || fail "rex did not refuse ambiguous sessions: $out"

# --wait fails loudly when no session reports the block.
if out=$(FAKE_REX_NO_CLAIM=1 rookery rex --task rex-task --json --wait=1 2>&1); then
	fail "rex reported ready without a claim"
fi
printf '%s' "$out" | grep -Fq "no OpenCode session reported within 1s" || fail "rex did not report the wait timeout: $out"

# A live workspace refuses a second agent.
(
	cd "$ROOKERY_BASE/${ws_prefix}rex-task"
	exec sleep 30
) &
sleeper=$!
sleep 0.3
if out=$(rookery rex rex-task --json 2>&1); then fail "rex started a second agent in a live workspace"; fi
printf '%s' "$out" | grep -Fq "already has a live session" || fail "rex did not report the live workspace: $out"
kill "$sleeper" 2>/dev/null || true
wait "$sleeper" 2>/dev/null || true

if out=$(REX_BIN=/nonexistent rookery rex --task rex-task --json 2>&1); then fail "rex accepted a missing binary"; fi
printf '%s' "$out" | grep -Fq "rex binary not found" || fail "rex did not report the missing binary: $out"

# --- seat resolution -----------------------------------------------------
# A lead resolves the same block from a Rex pane (REX_BLOCK) and from a shared-
# server tool shell (the rex-seat claim). The herdr path stays unchanged for a
# host that still runs herdr.
unset REX_BLOCK OPENCODE_SESSION_ID
printf 'block:caller\n' >"$work/rex-seat/ses_caller.$$"

seat=$(cd "$ROOKERY_BASE/${ws_prefix}rex-task" && OPENCODE_SESSION_ID=ses_caller rookery seat --json)
[ "$(printf '%s' "$seat" | jq -r '.source')" = "rex" ] || fail "seat did not resolve the Rex claim: $seat"
[ "$(printf '%s' "$seat" | jq -r '.task')" = "rex-task" ] || fail "seat reported the wrong task: $seat"
[ "$(printf '%s' "$seat" | jq -r '.rex_block')" = "block:caller" ] || fail "seat reported the wrong block: $seat"
[ "$(printf '%s' "$seat" | jq -r '.rex_session')" = "session:test" ] || fail "seat reported the wrong session: $seat"
[ "$(printf '%s' "$seat" | jq -r '.rex_window')" = "window:test" ] || fail "seat reported the wrong window: $seat"
[ "$(printf '%s' "$seat" | jq -r '.agent_session')" = "ses_caller" ] || fail "seat reported the wrong agent session: $seat"
[ "$(printf '%s' "$seat" | jq -r '.ready')" = "true" ] || fail "seat did not report ready: $seat"
[ "$(printf '%s' "$seat" | jq -r '.herdr_pane')" = "" ] || fail "the Rex seat kept a herdr pane: $seat"

# The pane itself has REX_BLOCK and no OPENCODE_SESSION_ID.
seat=$(cd "$ROOKERY_BASE/${ws_prefix}rex-task" && REX_BLOCK=block:caller rookery seat --json)
[ "$(printf '%s' "$seat" | jq -r '.source')" = "rex" ] || fail "seat ignored REX_BLOCK: $seat"
[ "$(printf '%s' "$seat" | jq -r '.rex_block')" = "block:caller" ] || fail "seat reported the wrong block from REX_BLOCK: $seat"
[ "$(printf '%s' "$seat" | jq -r '.agent_session')" = "ses_caller" ] || fail "seat lost the pane's agent session: $seat"

text=$(cd "$ROOKERY_BASE/${ws_prefix}rex-task" && OPENCODE_SESSION_ID=ses_caller rookery seat)
printf '%s' "$text" | grep -Fq $'rex-task\tblock:caller\tses_caller\ttrue' || fail "seat text output is wrong: $text"

# A dead TUI pid is not a claim; the lookup falls through to herdr.
printf 'block:caller\n' >"$work/rex-seat/ses_stale.999999"
if out=$(cd "$ROOKERY_BASE/${ws_prefix}rex-task" && OPENCODE_SESSION_ID=ses_stale rookery seat --json 2>&1); then
	fail "seat accepted a claim with a dead pid"
fi
printf '%s' "$out" | grep -Fq "no herdr agent reports opencode session ses_stale" || fail "seat did not fall through to herdr: $out"

# A live pid whose block the server no longer lists is not a seat either.
printf 'block:dead\n' >"$work/rex-seat/ses_dead.$$"
if out=$(cd "$ROOKERY_BASE/${ws_prefix}rex-task" && OPENCODE_SESSION_ID=ses_dead rookery seat --json 2>&1); then
	fail "seat accepted a dead block"
fi
printf '%s' "$out" | grep -Fq "no herdr agent reports opencode session ses_dead" || fail "seat did not ignore the dead block: $out"

# Two live blocks for one session refuse rather than guess.
sleep 30 &
two=$!
printf 'block:caller\n' >"$work/rex-seat/ses_two.$$"
printf 'block:rex-task\n' >"$work/rex-seat/ses_two.$two"
if out=$(cd "$ROOKERY_BASE/${ws_prefix}rex-task" && OPENCODE_SESSION_ID=ses_two rookery seat --json 2>&1); then
	fail "seat guessed between two live blocks"
fi
printf '%s' "$out" | grep -Fq "2 live Rex panes claim session ses_two" || fail "seat did not refuse the ambiguous claim: $out"
kill "$two" 2>/dev/null || true
wait "$two" 2>/dev/null || true

# The herdr path is unchanged for a host that still runs herdr.
seat=$(cd "$ROOKERY_BASE/${ws_prefix}rex-task" && OPENCODE_SESSION_ID=ses_herdr FAKE_AGENT_SESSION=ses_herdr rookery seat --json)
[ "$(printf '%s' "$seat" | jq -r '.source')" = "herdr" ] || fail "seat lost the herdr path: $seat"
[ "$(printf '%s' "$seat" | jq -r '.herdr_workspace')" = "w1" ] || fail "seat lost the herdr workspace: $seat"
[ "$(printf '%s' "$seat" | jq -r '.herdr_tab')" = "w1:t1" ] || fail "seat lost the herdr tab: $seat"
[ "$(printf '%s' "$seat" | jq -r '.herdr_pane')" = "w1:p1" ] || fail "seat lost the herdr pane: $seat"
[ "$(printf '%s' "$seat" | jq -r '.agent_session')" = "ses_herdr" ] || fail "seat lost the herdr session: $seat"
[ "$(printf '%s' "$seat" | jq -r '.ready')" = "true" ] || fail "seat did not report the herdr idle state as ready: $seat"
[ "$(printf '%s' "$seat" | jq -r '.rex_block')" = "" ] || fail "the herdr seat grew a Rex block: $seat"

# --- audit ---------------------------------------------------------------
jj workspace add "$ROOKERY_BASE/${ws_prefix}audit-stray" --name audit-stray -r main@origin -m "audit-stray: started from main@origin" >/dev/null 2>&1
(
	cd "$ROOKERY_BASE/${ws_prefix}audit-stray"
	echo work >a.txt
	jj describe -m "audit-stray: work" >/dev/null 2>&1
)
rookery task add --id audit-silent "Audit silent" >/dev/null
tmp=$(mktemp)
jq '.tasks |= map(if .id == "audit-silent" then .updated = 1 else . end)' "$ROOKERY_BASE/tasks.json" >"$tmp"
mv "$tmp" "$ROOKERY_BASE/tasks.json"

before=$(sha256sum "$ROOKERY_BASE/tasks.json")
report=$(rookery audit --json)
after=$(sha256sum "$ROOKERY_BASE/tasks.json")
[ "$before" = "$after" ] || fail "audit wrote the task store"
printf '%s' "$report" | jq -e --arg w audit-stray '.stray | any(.workspace == $w and .reason == "unpushed")' >/dev/null 2>&1 || fail "audit missed the stray workspace: $report"
printf '%s' "$report" | jq -e '.silent | any(.task == "audit-silent")' >/dev/null 2>&1 || fail "audit missed the silent task: $report"
printf '%s' "$report" | jq -e '.counts.stray >= 1 and .counts.silent >= 1' >/dev/null 2>&1 || fail "audit counts are wrong: $report"

exceptions=$(rookery ls --tasks --json | jq -c '.exceptions')
printf '%s' "$exceptions" | jq -e '.stray >= 1 and .silent >= 1' >/dev/null 2>&1 || fail "task-first exceptions are wrong: $exceptions"

rookery wait audit-stray "external review" >/dev/null
report=$(rookery audit --json)
printf '%s' "$report" | jq -e '.blocked | any(.workspace == "audit-stray" and (.reason | startswith("parked")))' >/dev/null 2>&1 || fail "audit missed the parked workspace: $report"
rookery go audit-stray >/dev/null

rookery audit | grep -Fq "STRAY" || fail "audit text is missing the stray header"
rookery audit | grep -Fq "SILENT" || fail "audit text is missing the silent header"

printf 'Rookery task fixture: ok\n'
