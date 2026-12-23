use crate::audit::{self, Exceptions, Thresholds};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::jj::{self, State, WsEntry};
use crate::session::{SessionProvider, SessionRow, SqliteSessions};
use crate::task::{DONE, OPEN, Store, Task};
use crate::util::{is_writable, now_secs, realpath_m, sha256_hex};
use regex::Regex;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hold {
    Live,
    Session,
    #[default]
    Idle,
}

impl Hold {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Session => "session",
            Self::Idle => "-",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SessionInfo {
    pub title: Option<String>,
    pub updated: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WaitInfo {
    pub reason: String,
    pub age: i64,
    pub days: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CleanInfo {
    pub age: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceRow {
    pub task: Option<String>,
    pub workspace: String,
    pub path: PathBuf,
    pub state: State,
    pub hold: Hold,
    pub description: String,
    pub session: Option<SessionInfo>,
    pub wait: Option<WaitInfo>,
    pub clean: Option<CleanInfo>,
    pub age: i64,
}

#[derive(Clone, Debug, Default)]
pub struct Board {
    pub workspaces: Vec<WorkspaceRow>,
    pub tasks: Vec<Task>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub total: i64,
    pub empty: i64,
    pub merged: i64,
    pub unpushed: i64,
    pub inflight: i64,
    pub conflict: i64,
    pub stale: i64,
    pub waiting: i64,
    pub waitold: i64,
}

impl Board {
    /// One classification pass shared by every renderer. `want_meta` selects
    /// the JSON board's session titles and task join; the text modes never read
    /// the task store and query only the session directories for the hold.
    pub fn load(config: &Config, refresh: bool, want_meta: bool) -> Result<Self> {
        let workspaces = jj::workspace_list()?;
        let roots: Vec<PathBuf> = workspaces
            .iter()
            .map(|entry| realpath_m(entry.root.as_deref().unwrap_or(&config.ws_dir(&entry.name))))
            .collect();
        let board_roots: HashSet<PathBuf> = roots.iter().cloned().collect();
        let board_root_strings: HashSet<String> = roots
            .iter()
            .map(|root| root.to_string_lossy().into_owned())
            .collect();
        let main_cid = jj::trunk_commit(&config.trunk)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                Error::message(format!(
                    "rookery ls: {} not found; run 'jj git fetch' first",
                    config.trunk
                ))
            })?;
        let op_id = jj::op_id().filter(|value| !value.is_empty());
        let repo_id = config
            .repo_id
            .get_or_init(|| jj::repo_id(&config.root))
            .clone();
        let cache = BoardCache::new(&config.cache_dir, &repo_id);
        let key = cache_key(&op_id, &main_cid, &workspaces, &roots);
        let provider = SqliteSessions::new(config.session_db.clone());
        let age = config.gc_session_age;

        let (sessions, procs, states) = std::thread::scope(|scope| {
            let sessions =
                scope.spawn(|| load_sessions(&provider, want_meta, age, &board_root_strings));
            let procs = scope.spawn(|| ProcSnapshot::scan(Some(&board_roots)));
            let states =
                classify_cached(config, refresh, &workspaces, op_id.as_deref(), &key, &cache);
            (
                sessions.join().unwrap_or_default(),
                procs.join().unwrap_or_default(),
                states,
            )
        });
        let states = states?;

        let store = Store::new(&config.base);
        let task_map = if want_meta {
            store.ws_map()
        } else {
            HashMap::new()
        };
        let mut rows = Vec::new();
        let now = now_secs();
        for (index, entry) in workspaces.iter().enumerate() {
            let root = &roots[index];
            let state = states.get(&entry.name).copied().ok_or_else(|| {
                Error::message(format!(
                    "rookery: no classification for workspace '{}'",
                    entry.name
                ))
            })?;
            let live = procs.live(root, &config.live_exclude);
            let session_dir = root.to_string_lossy().into_owned();
            let hold = if live {
                Hold::Live
            } else if matches!(state, State::Empty | State::Merged)
                && sessions.dirs.contains(&session_dir)
            {
                Hold::Session
            } else {
                Hold::Idle
            };
            let session = if want_meta {
                sessions.meta.get(&session_dir).map(|row| SessionInfo {
                    title: row.title.clone(),
                    updated: row.updated,
                })
            } else {
                None
            };
            rows.push(WorkspaceRow {
                task: task_map.get(&entry.name).cloned(),
                workspace: entry.name.clone(),
                path: root.clone(),
                state,
                hold,
                description: entry.description.clone(),
                session,
                wait: read_wait(config, &entry.name, now),
                clean: read_clean(config, &entry.name, now),
                age: (now - entry.stamp).max(0),
            });
        }
        let tasks = if want_meta {
            store.read_tolerant().tasks
        } else {
            Vec::new()
        };
        Ok(Self {
            workspaces: rows,
            tasks,
        })
    }

    pub fn counts(&self, stale_days: i64) -> Counts {
        let mut counts = Counts::default();
        for row in &self.workspaces {
            if row.workspace == "default" {
                continue;
            }
            counts.total += 1;
            match row.state {
                State::Empty => counts.empty += 1,
                State::Merged => counts.merged += 1,
                State::Unpushed => counts.unpushed += 1,
                State::InFlight => counts.inflight += 1,
                State::Conflict => counts.conflict += 1,
            }
            if let Some(wait) = &row.wait {
                counts.waiting += 1;
                if wait.days >= stale_days {
                    counts.waitold += 1;
                }
            }
            if row.hold == Hold::Idle
                && row.wait.is_none()
                && matches!(row.state, State::Empty | State::Merged)
            {
                counts.stale += 1;
            }
        }
        counts
    }

    pub fn render_counts(&self, stale_days: i64) -> String {
        let counts = self.counts(stale_days);
        format!(
            "{} {} {} {} {} {} {} {}\n",
            counts.total,
            counts.empty,
            counts.merged,
            counts.unpushed,
            counts.inflight,
            counts.conflict,
            counts.stale,
            counts.waitold
        )
    }

    pub fn render_board(&self) -> String {
        let mut parked = Vec::new();
        let mut progress = Vec::new();
        let mut review = Vec::new();
        let mut conflict = Vec::new();
        let mut claimed = Vec::new();
        let mut reclaimable = Vec::new();
        for row in &self.workspaces {
            if row.workspace == "default" {
                continue;
            }
            let (_, description) = display(row);
            let line = format!("  {:<16} {}", row.workspace, description);
            if row.wait.is_some() {
                parked.push(line);
                continue;
            }
            match row.state {
                State::Unpushed => progress.push(line),
                State::InFlight => review.push(line),
                State::Conflict => conflict.push(line),
                State::Empty | State::Merged => {
                    if row.hold == Hold::Idle {
                        reclaimable.push(line);
                    } else {
                        claimed.push(line);
                    }
                }
            }
        }
        let mut out = String::from(
            "rookery board - state derived from jj plus the wait marker and recent sessions; cleanup happens only under RECLAIMABLE\n",
        );
        append_section(&mut out, "PARKED (waiting on the outside world)", &parked);
        append_section(&mut out, "IN PROGRESS (unpushed)", &progress);
        append_section(&mut out, "IN REVIEW (open PR)", &review);
        append_section(&mut out, "NEEDS YOU (conflict)", &conflict);
        append_section(&mut out, "CLAIMED (session active)", &claimed);
        append_section(
            &mut out,
            "RECLAIMABLE (gc removes once idle and unoccupied)",
            &reclaimable,
        );
        out
    }

    /// The task-first board: the seven lanes over the task tree. Roles and
    /// facts come from the task store; the text is for a terminal without the
    /// TUI.
    pub fn render_tasks(&self) -> String {
        let mut out = String::from(
            "rookery tasks - lanes over the task tree; roles and facts come from the task store\n",
        );
        for lane in self.task_lanes() {
            out.push('\n');
            out.push_str(&format!(
                "{} ({})\n",
                lane.lane.title().to_uppercase(),
                lane.tasks.len()
            ));
            if lane.tasks.is_empty() {
                out.push_str("  (empty)\n");
                continue;
            }
            for view in &lane.tasks {
                append_task(&mut out, view, 1);
            }
        }
        out
    }

    /// The task-first read model as one JSON document. The workspace-first
    /// `render_json` stays the `ls --json` contract.
    pub fn render_tasks_json(&self, base: &Path, thresholds: &Thresholds) -> String {
        let lanes = self.task_lanes_with_base(base);
        let report = audit::audit(self, now_secs(), thresholds);
        let doc = TasksDoc {
            version: 2,
            exceptions: report.counts,
            lanes: lanes
                .iter()
                .map(|lane| TasksLane {
                    lane: lane.lane.as_str(),
                    title: lane.lane.title(),
                    tasks: lane.tasks.iter().map(tasks_task).collect(),
                })
                .collect(),
        };
        match serde_json::to_string(&doc) {
            Ok(body) => format!("{body}\n"),
            Err(_) => String::new(),
        }
    }

    pub fn render_table(&self, trunk: &str, stale_days: i64) -> String {
        let counts = self.counts(stale_days);
        let mut out = String::from("Workspace states:\n");
        out.push_str(&format!(
            "  {:<18} {:<10} {:<8} {}\n",
            "NAME", "STATE", "HOLD", "DESCRIPTION"
        ));
        for row in &self.workspaces {
            let (state_display, description) = display(row);
            out.push_str(&format!(
                "  {:<18} {:<10} {:<8} {}\n",
                row.workspace,
                state_display,
                row.hold.as_str(),
                description
            ));
        }
        out.push('\n');
        out.push_str("  empty/merged: reclaimable by 'rookery gc' once idle and unoccupied\n");
        out.push_str("  HOLD:         live = process rooted here, session = recent opencode session, - = idle\n");
        out.push_str(&format!(
            "  unpushed:     commits outside {trunk} no remote bookmark tracks\n"
        ));
        out.push_str("  in-flight:    commits outside the trunk with an open PR\n");
        out.push_str("  conflict:     needs 'jj resolve'\n");
        out.push_str("  waiting:      parked with 'rookery wait'; gc keeps until 'rookery go'\n");
        out.push('\n');
        out.push_str(&format!(
            "Summary: {} empty, {} merged, {} unpushed, {} in-flight, {} conflict, {} stale, {} waiting ({} reminder)\n",
            counts.empty,
            counts.merged,
            counts.unpushed,
            counts.inflight,
            counts.conflict,
            counts.stale,
            counts.waiting,
            counts.waitold
        ));
        out
    }

    pub fn render_json(&self) -> String {
        let mut out = String::new();
        for row in &self.workspaces {
            let view = WorkspaceJson {
                task: row.task.as_deref(),
                workspace: &row.workspace,
                path: row.path.to_string_lossy().into_owned(),
                state: row.state.as_str(),
                hold: row.hold.as_str(),
                description: &row.description,
                session: row.session.as_ref(),
                wait: row.wait.as_ref().map(|wait| WaitJson {
                    reason: &wait.reason,
                    age: wait.age,
                }),
                clean: row.clean.as_ref(),
                age: row.age,
            };
            if let Ok(line) = serde_json::to_string(&view) {
                out.push_str(&line);
                out.push('\n');
            }
        }
        out
    }

    /// Every root card: tasks with no parent (or a parent the store no longer
    /// has), plus a pseudo-root for each workspace with no visible task.
    /// Children travel with their root and never occupy a lane of their own; a
    /// done task stays grouped until its last workspace is removed, and
    /// archived tasks are hidden.
    fn task_roots(&self) -> Vec<TaskView> {
        let visible: BTreeMap<&str, &Task> = self
            .tasks
            .iter()
            .filter(|task| task.status != "archived")
            .map(|task| (task.id.as_str(), task))
            .collect();
        let mut grouped: BTreeMap<String, Vec<WorkspaceRow>> = BTreeMap::new();
        let mut standalone: Vec<WorkspaceRow> = Vec::new();
        for workspace in &self.workspaces {
            if workspace.workspace == "default" {
                continue;
            }
            match workspace.task.as_deref() {
                Some(id) if visible.contains_key(id) => {
                    grouped
                        .entry(id.to_string())
                        .or_default()
                        .push(workspace.clone());
                }
                _ => standalone.push(workspace.clone()),
            }
        }
        let mut views: BTreeMap<String, TaskView> = visible
            .iter()
            .map(|(id, task)| {
                let mut workspaces = grouped.remove(*id).unwrap_or_default();
                workspaces.sort_by(|a, b| a.workspace.cmp(&b.workspace));
                (
                    (*id).to_string(),
                    TaskView {
                        id: Some((*id).to_string()),
                        title: task.title.clone(),
                        status: task.status.clone(),
                        role: None,
                        pr: task.pr.clone(),
                        pr_state: task.pr_state.clone(),
                        report: task.report.clone(),
                        orchestrator: task.orchestrator.clone(),
                        parent: task.parent.clone(),
                        workspaces,
                        children: Vec::new(),
                        cleanup_eligible: None,
                        cleanup_blockers: Vec::new(),
                    },
                )
            })
            .collect();
        let mut roots: Vec<TaskView> = Vec::new();
        let root_ids: Vec<String> = views
            .keys()
            .filter(|id| is_root(&visible, id))
            .cloned()
            .collect();
        for id in root_ids {
            let Some(mut view) = views.remove(&id) else {
                continue;
            };
            let child_ids: Vec<String> = views
                .iter()
                .filter(|(_, child)| child.parent.as_deref() == Some(id.as_str()))
                .map(|(id, _)| id.clone())
                .collect();
            for child_id in child_ids {
                if let Some(mut child) = views.remove(&child_id) {
                    child.parent = Some(id.clone());
                    child.role = Some(Role::Worker);
                    view.children.push(child);
                }
            }
            view.parent = None;
            view.role = Some(Role::Orchestrator);
            roots.push(view);
        }
        // Defensive: a hand-edited deeper or cyclic link must not hide a task.
        while let Some((_, mut view)) = views.pop_first() {
            view.parent = None;
            view.role = Some(Role::Orchestrator);
            roots.push(view);
        }
        for workspace in standalone {
            let title = if workspace.description.trim().is_empty() {
                workspace.workspace.clone()
            } else {
                workspace.description.clone()
            };
            roots.push(TaskView {
                id: None,
                title,
                status: OPEN.to_string(),
                role: None,
                pr: None,
                pr_state: None,
                report: None,
                orchestrator: None,
                parent: None,
                workspaces: vec![workspace],
                children: Vec::new(),
                cleanup_eligible: None,
                cleanup_blockers: Vec::new(),
            });
        }
        for view in &mut roots {
            view.children.sort_by(compare_views);
        }
        roots.sort_by(compare_views);
        roots
    }

    /// The TUI's five workspace-first lanes. A workspace with no visible task
    /// is its own row, and a done task stays grouped until its last workspace
    /// is removed.
    pub fn lanes(&self) -> Vec<LaneView> {
        let mut lanes: Vec<LaneView> = Lane::ALL
            .iter()
            .map(|lane| LaneView {
                lane: *lane,
                tasks: Vec::new(),
            })
            .collect();
        for view in self.task_roots() {
            let lane = derive_lane(&subtree_rows(&view));
            lanes[lane.index()].tasks.push(view);
        }
        lanes
    }

    /// The task-first board's seven lanes. A workspace with no visible task is
    /// stray work, not a task; every other root gets a lane from its subtree.
    pub fn task_lanes(&self) -> Vec<TaskLaneView> {
        self.task_lanes_inner(None)
    }

    /// The task-first lanes with the cleanup gate filled in. The base is the
    /// task store's, so a relative report fact resolves where the lead wrote
    /// it; the board itself never guesses.
    pub fn task_lanes_with_base(&self, base: &Path) -> Vec<TaskLaneView> {
        self.task_lanes_inner(Some(base))
    }

    fn task_lanes_inner(&self, base: Option<&Path>) -> Vec<TaskLaneView> {
        let mut lanes: Vec<TaskLaneView> = TaskLane::ALL
            .iter()
            .map(|lane| TaskLaneView {
                lane: *lane,
                tasks: Vec::new(),
            })
            .collect();
        for mut view in self.task_roots() {
            let lane = if view.id.is_none() {
                TaskLane::Stray
            } else {
                if let Some(base) = base {
                    let (eligible, blockers) = cleanup_status(&view, base);
                    view.cleanup_eligible = Some(eligible);
                    view.cleanup_blockers = blockers;
                }
                derive_task_lane(&view)
            };
            lanes[lane.index()].tasks.push(view);
        }
        lanes
    }

    /// Explain the cleanup gate for a visible root task. A child has no gate
    /// of its own; the error names its root.
    pub fn cleanup_explanation(&self, task: &str, base: &Path) -> Result<CleanupGate> {
        let roots = self.task_roots();
        if let Some(view) = roots.iter().find(|view| view.id.as_deref() == Some(task)) {
            return Ok(cleanup_gate(view, base));
        }
        if let Some(root) = roots.iter().find(|view| {
            view.children
                .iter()
                .any(|child| child.id.as_deref() == Some(task))
        }) {
            let root = root.id.as_deref().unwrap_or("?");
            return Err(Error::message(format!(
                "rookery why: '{task}' is a worker of '{root}'; run 'rookery why {root}'"
            )));
        }
        Err(Error::message(format!(
            "rookery why: no visible task named '{task}'"
        )))
    }
}

/// A task is a root when it has no parent, a missing or archived parent, a
/// self-link, or a parent that is itself a child. The last case turns a
/// hand-edited two-level chain into roots rather than losing either task.
fn is_root(visible: &BTreeMap<&str, &Task>, id: &str) -> bool {
    let Some(task) = visible.get(id) else {
        return false;
    };
    match task.parent.as_deref() {
        None => true,
        Some(parent) if parent == id => true,
        Some(parent) => match visible.get(parent) {
            None => true,
            Some(parent_task) => parent_task.parent.is_some(),
        },
    }
}

fn compare_views(a: &TaskView, b: &TaskView) -> std::cmp::Ordering {
    a.title
        .to_lowercase()
        .cmp(&b.title.to_lowercase())
        .then_with(|| a.title.cmp(&b.title))
        .then_with(|| a.id.cmp(&b.id))
}

fn subtree_rows(view: &TaskView) -> Vec<WorkspaceRow> {
    let mut rows = view.workspaces.clone();
    for child in &view.children {
        rows.extend(subtree_rows(child));
    }
    rows
}

/// One check behind the cleanup gate: the stable label a person reads and
/// whether the check passed. A failed label is one of the `cleanup_blockers`
/// strings, so the explanation and the flag cannot drift.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateCondition {
    pub ok: bool,
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CleanupGate {
    pub eligible: bool,
    pub conditions: Vec<GateCondition>,
}

/// The cleanup gate for one root card. It is derived, never stored: the
/// lifecycle is the lead's, the workspace states and process holds are jj's
/// and the board's, and the PR and report facts are the ones the lead
/// recorded. Every refusal names its reason so a person can act on it.
fn cleanup_gate(view: &TaskView, base: &Path) -> CleanupGate {
    let mut conditions = vec![GateCondition {
        ok: view.status == DONE,
        label: format!("status {}", view.status),
    }];
    let mut tasks = vec![view];
    tasks.extend(view.children.iter());
    for task in &tasks {
        let id = task.id.as_deref().unwrap_or("workspace");
        if task.pr.is_some() {
            let state = task.pr_state.as_deref().unwrap_or("unknown");
            conditions.push(GateCondition {
                // Only a verified MERGED PR releases the cleanup gate. A closed,
                // open, unknown or missing state keeps the work for a person.
                ok: state == "merged",
                label: format!("pr {state} ({id})"),
            });
        }
        if let Some(report) = &task.report {
            let path = Path::new(report);
            let path = if path.is_absolute() {
                path.to_path_buf()
            } else {
                base.join(path)
            };
            let exists = path.is_file();
            conditions.push(GateCondition {
                ok: exists,
                label: if exists {
                    format!("report present ({})", path.display())
                } else {
                    format!("report missing ({})", path.display())
                },
            });
        }
    }
    for child in &view.children {
        conditions.push(GateCondition {
            ok: child.status == DONE,
            label: format!(
                "child {} {}",
                child.id.as_deref().unwrap_or("workspace"),
                child.status
            ),
        });
    }
    for row in subtree_rows(view) {
        conditions.push(match &row.wait {
            Some(wait) => GateCondition {
                ok: false,
                label: format!("wait {} ({})", row.workspace, wait.reason),
            },
            None => GateCondition {
                ok: true,
                label: format!("no wait {}", row.workspace),
            },
        });
        conditions.push(GateCondition {
            ok: row.hold != Hold::Live,
            label: if row.hold == Hold::Live {
                format!("live {}", row.workspace)
            } else {
                format!("not live {}", row.workspace)
            },
        });
        conditions.push(GateCondition {
            ok: matches!(row.state, State::Empty | State::Merged),
            label: format!("{} {}", row.state.as_str(), row.workspace),
        });
    }
    // A NeedsYou lane always has a wait or conflict blocker above, so this is
    // a guard rather than a second opinion. Keep the string for the contract.
    if derive_task_lane(view) == TaskLane::NeedsYou
        && !conditions.iter().any(|condition| {
            !condition.ok
                && (condition.label.starts_with("wait ")
                    || condition.label.starts_with("conflict "))
        })
    {
        conditions.push(GateCondition {
            ok: false,
            label: "needs_you".to_string(),
        });
    }
    CleanupGate {
        eligible: conditions.iter().all(|condition| condition.ok),
        conditions,
    }
}

fn cleanup_status(view: &TaskView, base: &Path) -> (bool, Vec<String>) {
    let gate = cleanup_gate(view, base);
    let blockers = gate
        .conditions
        .iter()
        .filter(|condition| !condition.ok)
        .map(|condition| condition.label.clone())
        .collect();
    (gate.eligible, blockers)
}

fn append_section(out: &mut String, heading: &str, rows: &[String]) {
    if rows.is_empty() {
        return;
    }
    out.push('\n');
    out.push_str(&format!("  {heading}\n"));
    for row in rows {
        out.push_str(row);
        out.push('\n');
    }
}

fn append_task(out: &mut String, view: &TaskView, depth: usize) {
    let indent = "  ".repeat(depth);
    let role = view.role.map(Role::as_str).unwrap_or("workspace");
    let id = view
        .id
        .as_deref()
        .map(|id| format!("  #{id}"))
        .unwrap_or_default();
    out.push_str(&format!("{indent}{role}  {}{id}\n", view.title));
    if let Some(pr) = &view.pr {
        out.push_str(&format!("{indent}  pr {pr}\n"));
    }
    if let Some(report) = &view.report {
        out.push_str(&format!("{indent}  report {report}\n"));
    }
    for workspace in &view.workspaces {
        out.push_str(&format!(
            "{indent}  {}  {} {}\n",
            workspace.workspace,
            workspace.state.as_str(),
            workspace.hold.as_str()
        ));
    }
    for child in &view.children {
        append_task(out, child, depth + 1);
    }
}

/// The display description and state: a park overrides the state text but the
/// jj state stays visible when it is not empty.
fn display(row: &WorkspaceRow) -> (String, String) {
    if let Some(wait) = &row.wait {
        let reason = if wait.reason.is_empty() {
            "(no reason given)".to_string()
        } else {
            wait.reason.clone()
        };
        let suffix = if wait.days > 0 {
            format!(" ({}d)", wait.days)
        } else {
            String::new()
        };
        let mut description = format!("parked: {reason}{suffix}");
        if row.state != State::Empty {
            description.push_str(&format!(" [jj: {}]", row.state.as_str()));
        }
        return ("waiting".to_string(), description);
    }
    let description = if row.description.is_empty() {
        "(no description set)".to_string()
    } else {
        row.description.clone()
    };
    (row.state.as_str().to_string(), description)
}

fn read_wait(config: &Config, workspace: &str, now: i64) -> Option<WaitInfo> {
    let body = std::fs::read_to_string(config.wait_marker(workspace)).ok()?;
    let mut lines = body.lines();
    let reason = lines.next().unwrap_or_default().to_string();
    let created = lines
        .next()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(0);
    let age = now - created;
    Some(WaitInfo {
        reason,
        age,
        days: age / 86400,
    })
}

fn read_clean(config: &Config, workspace: &str, now: i64) -> Option<CleanInfo> {
    let body = std::fs::read_to_string(config.clean_marker(workspace)).ok()?;
    let created = body
        .lines()
        .next()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(now);
    Some(CleanInfo { age: now - created })
}

#[derive(Default)]
struct SessionSet {
    dirs: HashSet<String>,
    meta: HashMap<String, SessionRow>,
}

fn load_sessions(
    provider: &dyn SessionProvider,
    want_meta: bool,
    age: i64,
    roots: &HashSet<String>,
) -> SessionSet {
    let mut set = SessionSet::default();
    if want_meta {
        for row in provider.recent_meta(age) {
            if roots.contains(&row.directory) {
                set.dirs.insert(row.directory.clone());
                set.meta.insert(row.directory.clone(), row);
            }
        }
    } else {
        for directory in provider.recent_dirs(age) {
            if roots.contains(&directory) {
                set.dirs.insert(directory);
            }
        }
    }
    set
}

#[derive(Default)]
pub struct ProcSnapshot {
    pids_by_dir: HashMap<PathBuf, Vec<u32>>,
}

impl ProcSnapshot {
    /// One /proc pass, indexed under every ancestor for gc or under the
    /// deepest workspace root for the board. An unreadable cwd is invisible,
    /// exactly as find's silent empty target is.
    pub fn scan(filter: Option<&HashSet<PathBuf>>) -> Self {
        let mut snapshot = Self::default();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return snapshot;
        };
        for entry in entries.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(cwd) = std::fs::read_link(entry.path().join("cwd")) else {
                continue;
            };
            match filter {
                Some(roots) => {
                    let mut deepest: Option<&PathBuf> = None;
                    for root in roots {
                        if cwd.starts_with(root)
                            && deepest.is_none_or(|current| {
                                root.as_os_str().len() > current.as_os_str().len()
                            })
                        {
                            deepest = Some(root);
                        }
                    }
                    if let Some(root) = deepest {
                        snapshot
                            .pids_by_dir
                            .entry(root.clone())
                            .or_default()
                            .push(pid);
                    }
                }
                None => {
                    let mut dir = Some(cwd.as_path());
                    while let Some(current) = dir {
                        if current != Path::new("/") {
                            snapshot
                                .pids_by_dir
                                .entry(current.to_path_buf())
                                .or_default()
                                .push(pid);
                        }
                        dir = current.parent();
                    }
                }
            }
        }
        snapshot
    }

    pub fn live(&self, dir: &Path, exclude: &Regex) -> bool {
        let Some(pids) = self.pids_by_dir.get(dir) else {
            return false;
        };
        for pid in pids {
            let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
                // The command line cannot be read; rookery never kills, so the
                // workspace counts as occupied.
                return true;
            };
            let command = raw
                .split(|byte| *byte == 0)
                .map(|part| String::from_utf8_lossy(part))
                .collect::<Vec<_>>()
                .join(" ");
            if exclude.is_match(&command) {
                continue;
            }
            return true;
        }
        false
    }
}

struct BoardCache {
    file: PathBuf,
    lock: PathBuf,
}

impl BoardCache {
    fn new(dir: &Path, repo_id: &str) -> Self {
        Self {
            file: dir.join(format!("board-{repo_id}")),
            lock: dir.join(format!("board-{repo_id}.lock")),
        }
    }

    fn load(&self, key: &str, names: &[&str]) -> Option<HashMap<String, State>> {
        let body = std::fs::read_to_string(&self.file).ok()?;
        let mut lines = body.lines();
        if lines.next()? != format!("v1 {key}") {
            return None;
        }
        let mut states = HashMap::new();
        for line in lines {
            if line.is_empty() {
                continue;
            }
            let (name, state) = line.split_once('\t')?;
            states.insert(name.to_string(), State::parse(state)?);
        }
        for name in names {
            states.get(*name)?;
        }
        Some(states)
    }

    fn store(&self, key: &str, names: &[&str], states: &HashMap<String, State>) {
        let Some(dir) = self.file.parent() else {
            return;
        };
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
        let mut body = format!("v1 {key}\n");
        for name in names {
            let Some(state) = states.get(*name) else {
                return;
            };
            body.push_str(&format!("{name}\t{}\n", state.as_str()));
        }
        let Ok(mut temp) = tempfile::NamedTempFile::new_in(dir) else {
            return;
        };
        use std::io::Write;
        if temp.write_all(body.as_bytes()).is_err() {
            return;
        }
        let _ = temp.persist(&self.file);
    }

    /// Two popups classify at once at most; after two seconds the caller
    /// classifies without the lock and the atomic rename makes the duplicate
    /// write harmless.
    fn lock(&self) -> Option<File> {
        let dir = self.file.parent()?;
        if std::fs::create_dir_all(dir).is_err() || !is_writable(dir) {
            return None;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&self.lock)
            .ok()?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if result == 0 {
                return Some(file);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn cache_key(
    op_id: &Option<String>,
    main_cid: &str,
    workspaces: &[WsEntry],
    roots: &[PathBuf],
) -> String {
    let mut body = format!(
        "op {}\nmain {}\n",
        op_id.as_deref().unwrap_or_default(),
        main_cid
    );
    for (index, entry) in workspaces.iter().enumerate() {
        body.push_str(&format!(
            "ws {}\t{}\t{}\n",
            entry.name,
            roots[index].to_string_lossy(),
            entry.target
        ));
    }
    sha256_hex(&body)
}

fn classify_cached(
    config: &Config,
    refresh: bool,
    workspaces: &[WsEntry],
    op_id: Option<&str>,
    key: &str,
    cache: &BoardCache,
) -> Result<HashMap<String, State>> {
    let names: Vec<&str> = workspaces.iter().map(|entry| entry.name.as_str()).collect();
    if !refresh && op_id.is_some() {
        if let Some(states) = cache.load(key, &names) {
            return Ok(states);
        }
    }
    if op_id.is_some() {
        if let Some(_lock) = cache.lock() {
            if !refresh {
                if let Some(states) = cache.load(key, &names) {
                    return Ok(states);
                }
            }
            let (states, ok) = classify(config, workspaces)?;
            if ok {
                cache.store(key, &names, &states);
            }
            return Ok(states);
        }
    }
    Ok(classify(config, workspaces)?.0)
}

fn classify(config: &Config, workspaces: &[WsEntry]) -> Result<(HashMap<String, State>, bool)> {
    let fleet = jj::board_scan(&config.trunk, config.board_jobs)?;
    let mut states = HashMap::new();
    let mut ok = true;
    for entry in workspaces {
        let target = if entry.target.is_empty() {
            None
        } else {
            Some(entry.target.as_str())
        };
        let Some((state, good)) = fleet.state_for(&entry.name, target) else {
            return Err(Error::message(format!(
                "rookery: cannot classify workspace '{}'",
                entry.name
            )));
        };
        states.insert(entry.name.clone(), state);
        ok = ok && good;
    }
    Ok((states, ok))
}

#[derive(Serialize)]
struct WorkspaceJson<'a> {
    task: Option<&'a str>,
    workspace: &'a str,
    path: String,
    state: &'static str,
    hold: &'static str,
    description: &'a str,
    session: Option<&'a SessionInfo>,
    wait: Option<WaitJson<'a>>,
    clean: Option<&'a CleanInfo>,
    age: i64,
}

#[derive(Serialize)]
struct WaitJson<'a> {
    reason: &'a str,
    age: i64,
}

#[derive(Serialize)]
struct TasksDoc<'a> {
    version: u32,
    exceptions: Exceptions,
    lanes: Vec<TasksLane<'a>>,
}

#[derive(Serialize)]
struct TasksLane<'a> {
    lane: &'static str,
    title: &'static str,
    tasks: Vec<TasksTask<'a>>,
}

#[derive(Serialize)]
struct TasksTask<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
    title: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pr: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pr_state: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    report: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    orchestrator: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cleanup_eligible: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    cleanup_blockers: Vec<&'a str>,
    workspaces: Vec<TasksWorkspace<'a>>,
    children: Vec<TasksTask<'a>>,
}

#[derive(Serialize)]
struct TasksWorkspace<'a> {
    workspace: &'a str,
    state: &'static str,
    hold: &'static str,
    description: &'a str,
}

fn tasks_task(view: &TaskView) -> TasksTask<'_> {
    TasksTask {
        id: view.id.as_deref(),
        title: &view.title,
        role: view.role.map(Role::as_str),
        pr: view.pr.as_deref(),
        pr_state: view.pr_state.as_deref(),
        report: view.report.as_deref(),
        orchestrator: view.orchestrator.as_deref(),
        cleanup_eligible: view.cleanup_eligible,
        cleanup_blockers: view.cleanup_blockers.iter().map(String::as_str).collect(),
        workspaces: view
            .workspaces
            .iter()
            .map(|workspace| TasksWorkspace {
                workspace: &workspace.workspace,
                state: workspace.state.as_str(),
                hold: workspace.hold.as_str(),
                description: &workspace.description,
            })
            .collect(),
        children: view.children.iter().map(tasks_task).collect(),
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Lane {
    #[default]
    Backlog,
    Active,
    Review,
    Blocked,
    ToClean,
}

impl Lane {
    pub const ALL: [Lane; 5] = [
        Lane::Backlog,
        Lane::Active,
        Lane::Review,
        Lane::Blocked,
        Lane::ToClean,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Lane::Backlog => "Backlog",
            Lane::Active => "Active",
            Lane::Review => "Review",
            Lane::Blocked => "Blocked",
            Lane::ToClean => "To Clean",
        }
    }

    fn index(self) -> usize {
        match self {
            Lane::Backlog => 0,
            Lane::Active => 1,
            Lane::Review => 2,
            Lane::Blocked => 3,
            Lane::ToClean => 4,
        }
    }
}

/// The task-first board's lane vocabulary. It is derived per root task from the
/// task's lifecycle and its workspace subtree, never stored.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum TaskLane {
    #[default]
    Ready,
    Orchestrating,
    NeedsYou,
    Review,
    Done,
    Stray,
    Paused,
}

impl TaskLane {
    pub const ALL: [TaskLane; 7] = [
        TaskLane::Ready,
        TaskLane::Orchestrating,
        TaskLane::NeedsYou,
        TaskLane::Review,
        TaskLane::Done,
        TaskLane::Stray,
        TaskLane::Paused,
    ];

    pub fn title(self) -> &'static str {
        match self {
            TaskLane::Ready => "Ready",
            TaskLane::Orchestrating => "Orchestrating",
            TaskLane::NeedsYou => "Needs You",
            TaskLane::Review => "Review",
            TaskLane::Done => "Done",
            TaskLane::Stray => "Stray",
            TaskLane::Paused => "Paused",
        }
    }

    /// The stable key in the task-first JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            TaskLane::Ready => "ready",
            TaskLane::Orchestrating => "orchestrating",
            TaskLane::NeedsYou => "needs_you",
            TaskLane::Review => "review",
            TaskLane::Done => "done",
            TaskLane::Stray => "stray",
            TaskLane::Paused => "paused",
        }
    }

    fn index(self) -> usize {
        match self {
            TaskLane::Ready => 0,
            TaskLane::Orchestrating => 1,
            TaskLane::NeedsYou => 2,
            TaskLane::Review => 3,
            TaskLane::Done => 4,
            TaskLane::Stray => 5,
            TaskLane::Paused => 6,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskView {
    pub id: Option<String>,
    pub title: String,
    /// The task's lifecycle status. The task-first lane needs it; a standalone
    /// workspace row reads as open.
    pub status: String,
    /// A root task owns the work and is the orchestrator; a child is a worker.
    /// A workspace row with no task has no role.
    pub role: Option<Role>,
    /// The task's PR and report facts, copied from the store for the card. A
    /// standalone workspace row has none.
    pub pr: Option<String>,
    pub pr_state: Option<String>,
    pub report: Option<String>,
    /// The ungrouped workspace that leads the root task. Children and
    /// standalone rows never carry one.
    pub orchestrator: Option<String>,
    /// Set on a child card; a root has no parent (or a link the store dropped).
    pub parent: Option<String>,
    pub workspaces: Vec<WorkspaceRow>,
    /// One level of child task cards. Lanes are derived from the whole subtree.
    pub children: Vec<TaskView>,
    /// The cleanup gate is derived per root card; children and standalone rows
    /// leave it unset.
    pub cleanup_eligible: Option<bool>,
    /// Why the gate refuses, in stable prefixes such as `wait`, `live`,
    /// `unpushed`, `pr` and `report missing`.
    pub cleanup_blockers: Vec<String>,
}

/// The task's place in the one-level tree. Roots orchestrate; children work.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Orchestrator,
    Worker,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Orchestrator => "orchestrator",
            Self::Worker => "worker",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaneView {
    pub lane: Lane,
    pub tasks: Vec<TaskView>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskLaneView {
    pub lane: TaskLane,
    pub tasks: Vec<TaskView>,
}

pub fn derive_lane(workspaces: &[WorkspaceRow]) -> Lane {
    if workspaces.is_empty() {
        return Lane::Backlog;
    }
    if workspaces.iter().all(|row| row.clean.is_some()) {
        return Lane::ToClean;
    }
    if workspaces
        .iter()
        .any(|row| row.wait.is_some() || row.state == State::Conflict)
    {
        return Lane::Blocked;
    }
    if workspaces
        .iter()
        .any(|row| row.hold == Hold::Live || row.state == State::Unpushed)
    {
        return Lane::Active;
    }
    Lane::Review
}

/// The task-first lane for a root card. Action outranks lifecycle: a parked
/// worker or a conflict is the person's even when the task is already done. A
/// recorded PR turns the root's own wait into a review stop; without one the
/// wait is a pause.
pub fn derive_task_lane(view: &TaskView) -> TaskLane {
    let rows = subtree_rows(view);
    let worker_wait = view
        .children
        .iter()
        .any(|child| child.workspaces.iter().any(|row| row.wait.is_some()));
    if worker_wait || rows.iter().any(|row| row.state == State::Conflict) {
        return TaskLane::NeedsYou;
    }
    if view.status == DONE {
        return TaskLane::Done;
    }
    let root_wait = view.workspaces.iter().any(|row| row.wait.is_some());
    let has_pr = view.pr.is_some();
    let active = rows
        .iter()
        .any(|row| row.hold == Hold::Live || row.state == State::Unpushed);
    if has_pr && (root_wait || !active) {
        return TaskLane::Review;
    }
    if root_wait {
        return TaskLane::Paused;
    }
    if active {
        return TaskLane::Orchestrating;
    }
    if rows.is_empty() || rows.iter().all(|row| row.state == State::Empty) {
        return TaskLane::Ready;
    }
    TaskLane::Review
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, state: State) -> WorkspaceRow {
        WorkspaceRow {
            workspace: name.to_string(),
            state,
            ..WorkspaceRow::default()
        }
    }

    fn task(id: &str, title: &str, workspaces: Vec<&str>) -> Task {
        Task {
            id: id.to_string(),
            title: title.to_string(),
            status: "open".to_string(),
            workspaces: workspaces.into_iter().map(str::to_string).collect(),
            ..Task::default()
        }
    }

    #[test]
    fn lane_precedence() {
        assert_eq!(derive_lane(&[]), Lane::Backlog);
        let mut live = row("a", State::Empty);
        live.hold = Hold::Live;
        assert_eq!(derive_lane(&[live]), Lane::Active);
        assert_eq!(derive_lane(&[row("a", State::Unpushed)]), Lane::Active);
        let mut parked = row("a", State::Empty);
        parked.wait = Some(WaitInfo::default());
        assert_eq!(derive_lane(&[parked]), Lane::Blocked);
        assert_eq!(derive_lane(&[row("a", State::Conflict)]), Lane::Blocked);
        assert_eq!(derive_lane(&[row("a", State::Merged)]), Lane::Review);
        let mut clean = row("a", State::Merged);
        clean.clean = Some(CleanInfo::default());
        assert_eq!(derive_lane(&[clean]), Lane::ToClean);
        let mut both = row("a", State::Merged);
        both.clean = Some(CleanInfo::default());
        both.wait = Some(WaitInfo::default());
        assert_eq!(derive_lane(&[both]), Lane::ToClean);
    }

    fn task_view(
        id: Option<&str>,
        status: &str,
        workspaces: Vec<WorkspaceRow>,
        children: Vec<TaskView>,
    ) -> TaskView {
        TaskView {
            id: id.map(str::to_string),
            title: "The task".to_string(),
            status: status.to_string(),
            role: None,
            pr: None,
            pr_state: None,
            report: None,
            orchestrator: None,
            parent: None,
            workspaces,
            children,
            cleanup_eligible: None,
            cleanup_blockers: Vec::new(),
        }
    }

    #[test]
    fn task_lanes_follow_the_subtree() {
        assert_eq!(
            derive_task_lane(&task_view(Some("t"), "open", Vec::new(), Vec::new())),
            TaskLane::Ready
        );
        assert_eq!(
            derive_task_lane(&task_view(
                Some("t"),
                "open",
                vec![row("a", State::Empty)],
                Vec::new()
            )),
            TaskLane::Ready
        );

        let mut live = row("a", State::Empty);
        live.hold = Hold::Live;
        assert_eq!(
            derive_task_lane(&task_view(Some("t"), "open", vec![live], Vec::new())),
            TaskLane::Orchestrating
        );
        assert_eq!(
            derive_task_lane(&task_view(
                Some("t"),
                "open",
                vec![row("a", State::Unpushed)],
                Vec::new()
            )),
            TaskLane::Orchestrating
        );

        let mut parked = row("a", State::Empty);
        parked.wait = Some(WaitInfo::default());
        assert_eq!(
            derive_task_lane(&task_view(Some("t"), "open", vec![parked], Vec::new())),
            TaskLane::Paused
        );

        assert_eq!(
            derive_task_lane(&task_view(
                Some("t"),
                "open",
                vec![row("a", State::Conflict)],
                Vec::new()
            )),
            TaskLane::NeedsYou
        );
        let mut parked_child = row("b", State::Merged);
        parked_child.wait = Some(WaitInfo::default());
        let child = task_view(Some("c"), "open", vec![parked_child], Vec::new());
        assert_eq!(
            derive_task_lane(&task_view(
                Some("t"),
                "open",
                vec![row("a", State::Merged)],
                vec![child]
            )),
            TaskLane::NeedsYou
        );
        let mut blocked_done = row("b", State::Merged);
        blocked_done.wait = Some(WaitInfo::default());
        let child = task_view(Some("c"), "open", vec![blocked_done], Vec::new());
        assert_eq!(
            derive_task_lane(&task_view(
                Some("t"),
                "done",
                vec![row("a", State::Merged)],
                vec![child]
            )),
            TaskLane::NeedsYou
        );

        assert_eq!(
            derive_task_lane(&task_view(
                Some("t"),
                "open",
                vec![row("a", State::Merged)],
                Vec::new()
            )),
            TaskLane::Review
        );
        assert_eq!(
            derive_task_lane(&task_view(
                Some("t"),
                "done",
                vec![row("a", State::Unpushed)],
                Vec::new()
            )),
            TaskLane::Done
        );

        let mut review = task_view(Some("t"), "open", vec![row("a", State::Merged)], Vec::new());
        review.pr = Some("https://example.invalid/pr/1".to_string());
        assert_eq!(derive_task_lane(&review), TaskLane::Review);

        // A recorded PR makes the root's own wait a review stop, not a pause.
        let mut review_wait = row("a", State::Merged);
        review_wait.wait = Some(WaitInfo::default());
        let mut review = task_view(Some("t"), "open", vec![review_wait], Vec::new());
        review.pr = Some("https://example.invalid/pr/1".to_string());
        assert_eq!(derive_task_lane(&review), TaskLane::Review);
    }

    #[test]
    fn task_lanes_keep_the_vocabulary_and_put_standalone_work_in_stray() {
        let board = Board {
            workspaces: vec![row("loose", State::Unpushed)],
            tasks: Vec::new(),
        };
        let lanes = board.task_lanes();
        let keys: Vec<&str> = lanes.iter().map(|lane| lane.lane.as_str()).collect();
        assert_eq!(
            keys,
            [
                "ready",
                "orchestrating",
                "needs_you",
                "review",
                "done",
                "stray",
                "paused"
            ]
        );
        let stray = lanes
            .iter()
            .find(|lane| lane.lane == TaskLane::Stray)
            .unwrap();
        assert_eq!(stray.tasks.len(), 1);
        assert_eq!(stray.tasks[0].id, None);
        assert!(
            lanes
                .iter()
                .filter(|lane| lane.lane != TaskLane::Stray)
                .all(|lane| lane.tasks.is_empty())
        );
    }

    #[test]
    fn a_child_travels_with_its_root_and_moves_the_root_lane() {
        let mut lead_ws = row("lead", State::Merged);
        lead_ws.task = Some("lead".to_string());
        let mut child_ws = row("child", State::Conflict);
        child_ws.task = Some("child".to_string());
        let child = Task {
            parent: Some("lead".to_string()),
            ..task("child", "The child", vec!["child"])
        };
        let board = Board {
            workspaces: vec![lead_ws, child_ws],
            tasks: vec![task("lead", "The lead", vec!["lead"]), child],
        };
        let lanes = board.lanes();
        assert_eq!(lanes.iter().map(|lane| lane.tasks.len()).sum::<usize>(), 1);
        let blocked = lanes
            .iter()
            .find(|lane| lane.lane == Lane::Blocked)
            .unwrap();
        assert_eq!(blocked.tasks.len(), 1);
        assert_eq!(blocked.tasks[0].id.as_deref(), Some("lead"));
        assert_eq!(blocked.tasks[0].children.len(), 1);
        assert_eq!(blocked.tasks[0].children[0].id.as_deref(), Some("child"));
    }

    #[test]
    fn a_child_of_a_missing_parent_becomes_a_root() {
        let mut child_ws = row("orphan", State::Unpushed);
        child_ws.task = Some("orphan".to_string());
        let board = Board {
            workspaces: vec![child_ws],
            tasks: vec![Task {
                parent: Some("gone".to_string()),
                ..task("orphan", "The orphan", vec!["orphan"])
            }],
        };
        let lanes = board.lanes();
        let active = lanes.iter().find(|lane| lane.lane == Lane::Active).unwrap();
        assert_eq!(active.tasks.len(), 1);
        assert_eq!(active.tasks[0].id.as_deref(), Some("orphan"));
    }

    #[test]
    fn lanes_group_tasks_and_keep_standalone_rows() {
        let mut grouped = row("ws-1", State::Unpushed);
        grouped.task = Some("task".to_string());
        let mut grouped2 = row("ws-2", State::Merged);
        grouped2.task = Some("task".to_string());
        let mut loose = row("loose", State::Unpushed);
        loose.description = "A loose seat".to_string();
        let board = Board {
            workspaces: vec![grouped, grouped2, loose],
            tasks: vec![task("task", "The task", vec!["ws-1", "ws-2"])],
        };
        let lanes = board.lanes();
        let active = lanes.iter().find(|lane| lane.lane == Lane::Active).unwrap();
        assert_eq!(active.tasks.len(), 2);
        let grouped = active.tasks.iter().find(|view| view.id.is_some()).unwrap();
        assert_eq!(grouped.workspaces.len(), 2);
        let loose = active.tasks.iter().find(|view| view.id.is_none()).unwrap();
        assert_eq!(loose.title, "A loose seat");
    }

    #[test]
    fn done_tasks_stay_grouped_with_their_workspaces() {
        let mut finished = row("ws-finished", State::Merged);
        finished.task = Some("finished".to_string());
        finished.clean = Some(CleanInfo::default());
        let board = Board {
            workspaces: vec![finished],
            tasks: vec![Task {
                status: "done".to_string(),
                ..task("finished", "Finished task", vec!["ws-finished"])
            }],
        };
        let lanes = board.lanes();
        let to_clean = lanes
            .iter()
            .find(|lane| lane.lane == Lane::ToClean)
            .unwrap();
        assert_eq!(to_clean.tasks.len(), 1);
        assert_eq!(to_clean.tasks[0].id.as_deref(), Some("finished"));
        assert_eq!(to_clean.tasks[0].title, "Finished task");
        assert!(lanes.iter().all(|lane| {
            lane.tasks.iter().all(|view| {
                view.id.is_some()
                    || view
                        .workspaces
                        .iter()
                        .all(|row| row.workspace != "ws-finished")
            })
        }));
    }

    #[test]
    fn roles_follow_the_tree_and_facts_reach_the_read_model() {
        let mut lead_ws = row("lead", State::Unpushed);
        lead_ws.task = Some("lead".to_string());
        let mut child_ws = row("child", State::Merged);
        child_ws.task = Some("child".to_string());
        let lead = Task {
            pr: Some("https://example.invalid/pr/2".to_string()),
            ..task("lead", "The lead", vec!["lead"])
        };
        let child = Task {
            parent: Some("lead".to_string()),
            report: Some("reports/child.md".to_string()),
            ..task("child", "The child", vec!["child"])
        };
        let board = Board {
            workspaces: vec![lead_ws, child_ws],
            tasks: vec![lead, child],
        };
        let lanes = board.lanes();
        let root = lanes
            .iter()
            .flat_map(|lane| &lane.tasks)
            .find(|view| view.id.as_deref() == Some("lead"))
            .unwrap();
        assert_eq!(root.role, Some(Role::Orchestrator));
        assert_eq!(root.pr.as_deref(), Some("https://example.invalid/pr/2"));
        assert_eq!(root.children.len(), 1);
        assert_eq!(root.children[0].role, Some(Role::Worker));
        assert_eq!(root.children[0].report.as_deref(), Some("reports/child.md"));

        let text = board.render_tasks();
        assert!(text.contains("orchestrator  The lead"));
        assert!(text.contains("pr https://example.invalid/pr/2"));
        assert!(text.contains("worker  The child"));

        let thresholds = Thresholds {
            stray_days: 7,
            task_stale_days: 14,
            gc_age: 86_400,
            gc_empty_age: 21_600,
        };
        let doc: serde_json::Value =
            serde_json::from_str(board.render_tasks_json(Path::new("."), &thresholds).trim())
                .unwrap();
        assert_eq!(doc["version"], 2);
        assert!(doc["exceptions"].is_object());
        let mut tasks = Vec::new();
        for lane in doc["lanes"].as_array().unwrap() {
            for task in lane["tasks"].as_array().unwrap() {
                tasks.push(task);
            }
        }
        let lead = tasks
            .iter()
            .find(|task| task["id"] == "lead")
            .expect("lead in the task-first JSON");
        assert_eq!(lead["role"], "orchestrator");
        assert_eq!(lead["pr"], "https://example.invalid/pr/2");
        assert_eq!(lead["children"][0]["role"], "worker");
        assert_eq!(lead["children"][0]["report"], "reports/child.md");
    }

    #[test]
    fn cleanup_gate_accepts_a_done_merged_task() {
        let view = task_view(Some("t"), "done", vec![row("a", State::Merged)], Vec::new());
        assert_eq!(cleanup_status(&view, Path::new(".")), (true, Vec::new()));
    }

    #[test]
    fn cleanup_gate_names_each_blocker() {
        let (ok, blockers) = cleanup_status(
            &task_view(Some("t"), "open", vec![row("a", State::Merged)], Vec::new()),
            Path::new("."),
        );
        assert!(!ok);
        assert!(blockers.iter().any(|blocker| blocker == "status open"));

        let mut parked = row("a", State::Merged);
        parked.wait = Some(WaitInfo {
            reason: "review".to_string(),
            ..WaitInfo::default()
        });
        let (ok, blockers) = cleanup_status(
            &task_view(Some("t"), "done", vec![parked], Vec::new()),
            Path::new("."),
        );
        assert!(!ok);
        assert!(
            blockers
                .iter()
                .any(|blocker| blocker.starts_with("wait a "))
        );

        let mut live = row("a", State::Merged);
        live.hold = Hold::Live;
        let (ok, blockers) = cleanup_status(
            &task_view(Some("t"), "done", vec![live], Vec::new()),
            Path::new("."),
        );
        assert!(!ok);
        assert!(blockers.iter().any(|blocker| blocker == "live a"));

        let (ok, blockers) = cleanup_status(
            &task_view(
                Some("t"),
                "done",
                vec![row("a", State::Unpushed)],
                Vec::new(),
            ),
            Path::new("."),
        );
        assert!(!ok);
        assert!(blockers.iter().any(|blocker| blocker == "unpushed a"));

        let (ok, blockers) = cleanup_status(
            &task_view(
                Some("t"),
                "done",
                vec![row("a", State::Conflict)],
                Vec::new(),
            ),
            Path::new("."),
        );
        assert!(!ok);
        assert!(blockers.iter().any(|blocker| blocker == "conflict a"));

        let mut child_ws = row("b", State::Merged);
        child_ws.wait = Some(WaitInfo::default());
        let child = task_view(Some("c"), "done", vec![child_ws], Vec::new());
        let (ok, blockers) = cleanup_status(
            &task_view(
                Some("t"),
                "done",
                vec![row("a", State::Merged)],
                vec![child],
            ),
            Path::new("."),
        );
        assert!(!ok);
        assert!(
            blockers
                .iter()
                .any(|blocker| blocker.starts_with("wait b "))
        );

        let open_child = task_view(Some("c"), "open", vec![row("b", State::Merged)], Vec::new());
        let (ok, blockers) = cleanup_status(
            &task_view(
                Some("t"),
                "done",
                vec![row("a", State::Merged)],
                vec![open_child],
            ),
            Path::new("."),
        );
        assert!(!ok);
        assert!(blockers.iter().any(|blocker| blocker == "child c open"));

        let mut pr = task_view(Some("t"), "done", vec![row("a", State::Merged)], Vec::new());
        pr.pr = Some("https://example.invalid/pr/1".to_string());
        let (ok, blockers) = cleanup_status(&pr, Path::new("."));
        assert!(!ok);
        assert!(
            blockers
                .iter()
                .any(|blocker| blocker.starts_with("pr unknown"))
        );
        pr.pr_state = Some("open".to_string());
        let (ok, blockers) = cleanup_status(&pr, Path::new("."));
        assert!(!ok);
        assert!(
            blockers
                .iter()
                .any(|blocker| blocker.starts_with("pr open"))
        );
        pr.pr_state = Some("unknown".to_string());
        let (ok, blockers) = cleanup_status(&pr, Path::new("."));
        assert!(!ok);
        assert!(
            blockers
                .iter()
                .any(|blocker| blocker.starts_with("pr unknown"))
        );
        pr.pr_state = Some("closed".to_string());
        let (ok, blockers) = cleanup_status(&pr, Path::new("."));
        assert!(!ok);
        assert!(
            blockers
                .iter()
                .any(|blocker| blocker.starts_with("pr closed"))
        );
        pr.pr_state = Some("merged".to_string());
        assert_eq!(cleanup_status(&pr, Path::new(".")), (true, Vec::new()));
    }

    #[test]
    fn cleanup_gate_resolves_reports_against_the_base() {
        let dir = tempfile::tempdir().unwrap();
        let reports = dir.path().join("reports");
        std::fs::create_dir_all(&reports).unwrap();
        std::fs::write(reports.join("root.md"), "ok\n").unwrap();

        let mut view = task_view(Some("t"), "done", vec![row("a", State::Merged)], Vec::new());
        view.report = Some("reports/root.md".to_string());
        assert_eq!(cleanup_status(&view, dir.path()), (true, Vec::new()));

        view.report = Some("reports/missing.md".to_string());
        let (ok, blockers) = cleanup_status(&view, dir.path());
        assert!(!ok);
        assert!(blockers.iter().any(|blocker| {
            blocker.starts_with("report missing") && blocker.contains("missing.md")
        }));

        view.report = Some(reports.join("root.md").to_string_lossy().into_owned());
        assert_eq!(cleanup_status(&view, dir.path()), (true, Vec::new()));
    }

    #[test]
    fn a_standalone_workspace_has_no_role_or_facts() {
        let board = Board {
            workspaces: vec![row("loose", State::Unpushed)],
            tasks: Vec::new(),
        };
        let lanes = board.lanes();
        let task = lanes.iter().flat_map(|lane| &lane.tasks).next().unwrap();
        assert_eq!(task.role, None);
        assert_eq!(task.pr, None);
        assert_eq!(task.report, None);
    }

    #[test]
    fn archived_tasks_are_hidden_and_primary_is_not_a_seat() {
        let board = Board {
            workspaces: vec![row("default", State::Empty)],
            tasks: vec![
                task("backlog", "Backlog task", vec![]),
                Task {
                    status: "archived".to_string(),
                    ..task("done", "Done task", vec![])
                },
            ],
        };
        let lanes = board.lanes();
        let backlog = lanes
            .iter()
            .find(|lane| lane.lane == Lane::Backlog)
            .unwrap();
        assert_eq!(backlog.tasks.len(), 1);
        assert!(
            lanes
                .iter()
                .all(|lane| lane.tasks.iter().all(|view| view.title != "Done task"))
        );
        assert!(lanes.iter().all(|lane| {
            lane.tasks
                .iter()
                .all(|view| view.workspaces.iter().all(|row| row.workspace != "default"))
        }));
    }

    #[test]
    fn counts_match_the_shell_semantics() {
        let mut alpha = row("alpha", State::Empty);
        alpha.hold = Hold::Session;
        let beta = row("beta", State::Empty);
        let mut parked = row("parked", State::Unpushed);
        parked.wait = Some(WaitInfo {
            reason: "blocked".to_string(),
            age: 86400 * 15,
            days: 15,
        });
        let board = Board {
            workspaces: vec![row("default", State::Empty), alpha, beta, parked],
            tasks: Vec::new(),
        };
        let counts = board.counts(14);
        assert_eq!(counts.total, 3);
        assert_eq!(counts.empty, 2);
        assert_eq!(counts.unpushed, 1);
        assert_eq!(counts.stale, 1);
        assert_eq!(counts.waiting, 1);
        assert_eq!(counts.waitold, 1);
        assert_eq!(board.render_counts(14), "3 2 0 1 0 0 1 1\n");
    }
}
