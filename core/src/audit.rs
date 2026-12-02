use crate::board::{Board, Hold, WorkspaceRow};
use crate::config::Config;
use crate::jj::State;
use crate::task::OPEN;
use crate::util::touched_since;
use serde::Serialize;
use std::collections::HashSet;

/// The configured windows the audit derives its exceptions from.
#[derive(Clone, Copy, Debug)]
pub struct Thresholds {
    pub stray_days: i64,
    pub task_stale_days: i64,
    pub gc_age: i64,
    pub gc_empty_age: i64,
}

impl Thresholds {
    pub fn from_config(config: &Config) -> Self {
        Self {
            stray_days: config.stray_days,
            task_stale_days: config.task_stale_days,
            gc_age: config.gc_age,
            gc_empty_age: config.gc_empty_age,
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Exceptions {
    pub stray: usize,
    pub blocked: usize,
    pub silent: usize,
    pub stale: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AuditWorkspace {
    pub workspace: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    pub state: String,
    pub hold: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub age: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AuditTask {
    pub task: String,
    pub title: String,
    pub age_days: i64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Audit {
    pub counts: Exceptions,
    pub stray: Vec<AuditWorkspace>,
    pub blocked: Vec<AuditWorkspace>,
    pub silent: Vec<AuditTask>,
    pub stale: Vec<AuditWorkspace>,
}

/// Derive the four exception groups from the board. This is a read model: it
/// never writes a marker or the task store, and the sweep remains the only
/// path that removes a workspace.
pub fn audit(board: &Board, now: i64, thresholds: &Thresholds) -> Audit {
    let open_tasks: HashSet<&str> = board
        .tasks
        .iter()
        .filter(|task| task.status == OPEN)
        .map(|task| task.id.as_str())
        .collect();
    let lead_seats: HashSet<&str> = board
        .tasks
        .iter()
        .filter(|task| task.status != "archived")
        .filter_map(|task| task.orchestrator.as_deref())
        .collect();
    let stray_age = thresholds.stray_days.max(0) * 86_400;
    let task_stale_age = thresholds.task_stale_days.max(0) * 86_400;
    let gc_age = thresholds.gc_age.max(0);
    let gc_empty_age = thresholds.gc_empty_age.max(0);

    let mut report = Audit::default();
    for row in &board.workspaces {
        if row.workspace == "default" {
            continue;
        }
        // A lead seat is ungrouped, so its `task` is null on the board; it is
        // still the review record of a task and never stray work.
        let open_worker = row
            .task
            .as_deref()
            .is_some_and(|id| open_tasks.contains(id));
        let lead = lead_seats.contains(row.workspace.as_str());
        if row.wait.is_some() || row.state == State::Conflict {
            report.blocked.push(workspace(row, blocked_reason(row)));
        }
        if row.task.is_none() && row.wait.is_none() && !lead {
            let abandoned = row.hold == Hold::Idle
                && matches!(row.state, State::Empty | State::Merged)
                && row.age >= stray_age;
            let reason = if row.hold == Hold::Live {
                Some("live".to_string())
            } else if row.state == State::Unpushed {
                Some("unpushed".to_string())
            } else if abandoned {
                Some("no task".to_string())
            } else {
                None
            };
            if let Some(reason) = reason {
                report.stray.push(workspace(row, Some(reason)));
            }
        }
        if !open_worker
            && !lead
            && row.wait.is_none()
            && row.hold == Hold::Idle
            && matches!(row.state, State::Empty | State::Merged)
        {
            let age_limit = if row.state == State::Empty && row.description.is_empty() {
                gc_empty_age
            } else {
                gc_age
            };
            // Match gc exactly: the directory tree, not the commit age, is
            // what the age window measures.
            if !touched_since(&row.path, now - age_limit) {
                report.stale.push(workspace(row, None));
            }
        }
    }
    for task in &board.tasks {
        if task.status != OPEN {
            continue;
        }
        let age = now - task.updated;
        if age >= task_stale_age {
            report.silent.push(AuditTask {
                task: task.id.clone(),
                title: task.title.clone(),
                age_days: age / 86_400,
            });
        }
    }
    report.stray.sort_by(|a, b| a.workspace.cmp(&b.workspace));
    report.blocked.sort_by(|a, b| a.workspace.cmp(&b.workspace));
    report.silent.sort_by(|a, b| a.task.cmp(&b.task));
    report.stale.sort_by(|a, b| a.workspace.cmp(&b.workspace));
    report.counts = Exceptions {
        stray: report.stray.len(),
        blocked: report.blocked.len(),
        silent: report.silent.len(),
        stale: report.stale.len(),
    };
    report
}

fn workspace(row: &WorkspaceRow, reason: Option<String>) -> AuditWorkspace {
    AuditWorkspace {
        workspace: row.workspace.clone(),
        task: row.task.clone(),
        state: row.state.as_str().to_string(),
        hold: row.hold.as_str().to_string(),
        reason,
        age: row.age,
    }
}

fn blocked_reason(row: &WorkspaceRow) -> Option<String> {
    if let Some(wait) = &row.wait {
        return Some(if wait.reason.is_empty() {
            "parked".to_string()
        } else {
            format!("parked: {}", wait.reason)
        });
    }
    (row.state == State::Conflict).then(|| "conflict".to_string())
}

pub fn render_text(report: &Audit) -> String {
    let mut out = String::from("rookery audit - derived exceptions; nothing was written\n");
    workspace_section(&mut out, "STRAY", &report.stray);
    workspace_section(&mut out, "BLOCKED", &report.blocked);
    task_section(&mut out, "SILENT", &report.silent);
    workspace_section(&mut out, "STALE", &report.stale);
    out.push_str(&format!(
        "\nSummary: {} stray, {} blocked, {} silent, {} stale\n",
        report.counts.stray, report.counts.blocked, report.counts.silent, report.counts.stale
    ));
    out
}

fn workspace_section(out: &mut String, title: &str, rows: &[AuditWorkspace]) {
    out.push_str(&format!("\n{title} ({})\n", rows.len()));
    if rows.is_empty() {
        out.push_str("  (none)\n");
        return;
    }
    for row in rows {
        let task = row
            .task
            .as_deref()
            .map(|task| format!("  task {task}"))
            .unwrap_or_default();
        let reason = row
            .reason
            .as_deref()
            .map(|reason| format!("  {reason}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "  {}  {}  {}{}{}\n",
            row.workspace, row.state, row.hold, reason, task
        ));
    }
}

fn task_section(out: &mut String, title: &str, tasks: &[AuditTask]) {
    out.push_str(&format!("\n{title} ({})\n", tasks.len()));
    if tasks.is_empty() {
        out.push_str("  (none)\n");
        return;
    }
    for task in tasks {
        out.push_str(&format!(
            "  {}  {}  {}d\n",
            task.task, task.title, task.age_days
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::WaitInfo;
    use crate::task::Task;
    use std::time::{Duration, SystemTime};

    fn row(workspace: &str, state: State, hold: Hold, age: i64) -> WorkspaceRow {
        WorkspaceRow {
            workspace: workspace.to_string(),
            state,
            hold,
            age,
            ..WorkspaceRow::default()
        }
    }

    fn old_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("work");
        std::fs::write(&file, "x").unwrap();
        let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(old)
            .unwrap();
        std::fs::File::open(dir.path())
            .unwrap()
            .set_modified(old)
            .unwrap();
        dir
    }

    fn task(id: &str, status: &str, updated: i64) -> Task {
        Task {
            id: id.to_string(),
            title: id.to_string(),
            status: status.to_string(),
            updated,
            ..Task::default()
        }
    }

    #[test]
    fn audit_derives_each_group_and_skips_the_held_ones() {
        let now = crate::util::now_secs();
        let thresholds = Thresholds {
            stray_days: 7,
            task_stale_days: 14,
            gc_age: 86_400,
            gc_empty_age: 21_600,
        };
        let old_tree = old_dir();
        let old_path = old_tree.path().to_path_buf();
        let fresh_tree = tempfile::tempdir().unwrap();
        let fresh_path = fresh_tree.path().to_path_buf();
        std::fs::write(fresh_path.join("work"), "x").unwrap();
        let live = row("live", State::Empty, Hold::Live, 0);
        let unpushed = row("unpushed", State::Unpushed, Hold::Idle, 0);
        let mut old = row("old", State::Empty, Hold::Idle, 8 * 86_400);
        old.path = old_path.clone();
        let mut fresh = row("fresh", State::Empty, Hold::Idle, 3_600);
        fresh.path = fresh_path;
        let mut parked = row("parked", State::Empty, Hold::Idle, 0);
        parked.wait = Some(WaitInfo {
            reason: "review".to_string(),
            ..WaitInfo::default()
        });
        let conflict = row("conflict", State::Conflict, Hold::Idle, 0);
        let mut stale = row("stale", State::Merged, Hold::Idle, 2 * 86_400);
        stale.path = old_path.clone();
        let mut open_worker = row("open-worker", State::Empty, Hold::Idle, 8 * 86_400);
        open_worker.task = Some("open".to_string());
        let mut lead = row("lead", State::Empty, Hold::Idle, 8 * 86_400);
        lead.task = None;
        let mut done_worker = row("done-worker", State::Empty, Hold::Idle, 2 * 86_400);
        done_worker.task = Some("done-task".to_string());
        done_worker.path = old_path;
        let default = row("default", State::Empty, Hold::Idle, 8 * 86_400);
        let mut lead_task = task("lead-task", "done", now);
        lead_task.orchestrator = Some("lead".to_string());
        let report = audit(
            &Board {
                workspaces: vec![
                    live,
                    unpushed,
                    old,
                    fresh,
                    parked,
                    conflict,
                    stale,
                    open_worker,
                    lead,
                    done_worker,
                    default,
                ],
                tasks: vec![
                    task("open", "open", now - 15 * 86_400),
                    lead_task,
                    task("done-task", "done", now),
                ],
            },
            now,
            &thresholds,
        );

        assert_eq!(report.counts.stray, 3);
        assert_eq!(report.counts.blocked, 2);
        assert_eq!(report.counts.silent, 1);
        // `old` is also a sweep candidate; the groups overlap by design.
        assert_eq!(report.counts.stale, 3);
        assert_eq!(
            report
                .stray
                .iter()
                .map(|row| row.workspace.as_str())
                .collect::<Vec<_>>(),
            ["live", "old", "unpushed"]
        );
        assert_eq!(report.stray[0].reason.as_deref(), Some("live"));
        assert_eq!(report.stray[1].reason.as_deref(), Some("no task"));
        assert_eq!(report.stray[2].reason.as_deref(), Some("unpushed"));
        assert_eq!(report.blocked[0].workspace, "conflict");
        assert_eq!(report.blocked[0].reason.as_deref(), Some("conflict"));
        assert_eq!(report.blocked[1].workspace, "parked");
        assert_eq!(report.blocked[1].reason.as_deref(), Some("parked: review"));
        assert_eq!(report.silent[0].task, "open");
        assert_eq!(report.silent[0].age_days, 15);
        assert!(
            !report
                .stale
                .iter()
                .any(|row| row.workspace == "open-worker" || row.workspace == "lead")
        );
        assert!(!report.stray.iter().any(|row| row.workspace == "fresh"
            || row.workspace == "default"
            || row.workspace == "lead"));
    }
}
