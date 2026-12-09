// The read-only review handoff: what the lead and the person need to inspect a
// task and run the next command themselves. This module never pushes, merges or
// rewrites a workspace; the printed commands are the handoff.
use crate::board::Board;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::jj::{self, State};
use crate::task::{ARCHIVED, Store, Task};
use crate::util::shell_quote;
use std::path::{Path, PathBuf};

/// Build the handoff for a task. A root includes its workers; a child reviews
/// itself and names its root. A caller inside a grouped workspace refuses, as
/// `task done` does, because only the lead or the person closes a task.
pub fn review(config: &Config, task: &str) -> Result<String> {
    let store = Store::new(&config.base);
    let state = store.read()?;
    let Some(target) = state.tasks.iter().find(|entry| entry.id == task) else {
        return Err(Error::message(format!(
            "rookery review: no task named '{task}'"
        )));
    };
    if target.status == ARCHIVED {
        return Err(Error::refused(format!(
            "rookery review: '{task}' is archived"
        )));
    }
    let mut subtree = vec![target];
    subtree.extend(
        state
            .tasks
            .iter()
            .filter(|entry| entry.parent.as_deref() == Some(task) && entry.status != ARCHIVED),
    );
    if let Some(current) = jj::workspace_at_cwd(config)? {
        if subtree.iter().any(|entry| {
            entry
                .workspaces
                .iter()
                .any(|workspace| workspace == &current)
        }) {
            return Err(Error::refused(format!(
                "rookery review: '{current}' is grouped under '{task}'; a worker cannot hand off its own task. Run this from the lead's ungrouped workspace."
            )));
        }
    }

    let board = Board::load(config, true, true)?;
    let mut out = String::new();
    let role = if target.parent.is_none() {
        "orchestrator"
    } else {
        "worker"
    };
    out.push_str(&format!(
        "rookery review {task} - {} ({role})\n",
        target.title
    ));
    for entry in &subtree {
        if entry.id == target.id {
            out.push_str(&format!("\n# {} {}\n", entry.id, entry.title));
        } else {
            out.push_str(&format!("\n# worker {} {}\n", entry.id, entry.title));
        }
        out.push_str(&format!("  status {}\n", entry.status));
        if let Some(parent) = &entry.parent {
            out.push_str(&format!("  worker of {parent}\n"));
        }
        if let Some(lead) = &entry.orchestrator {
            out.push_str(&format!("  lead {lead}\n"));
        }
        if let Some(pr) = &entry.pr {
            out.push_str(&format!(
                "  pr {pr} ({})\n",
                entry.pr_state.as_deref().unwrap_or("unknown")
            ));
        }
        if let Some(report) = &entry.report {
            let path = report_path(config, report);
            out.push_str(&format!(
                "  report {} ({})\n",
                path.display(),
                if path.is_file() { "present" } else { "missing" }
            ));
        }
        if entry.workspaces.is_empty() {
            out.push_str("  no workspaces\n");
        }
        for workspace in &entry.workspaces {
            out.push_str(&workspace_lines(&board, entry, workspace));
        }
    }
    Ok(out)
}

fn report_path(config: &Config, report: &str) -> PathBuf {
    let path = Path::new(report);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        config.base.join(path)
    }
}

fn workspace_lines(board: &Board, task: &Task, workspace: &str) -> String {
    let Some(row) = board
        .workspaces
        .iter()
        .find(|row| row.workspace == workspace)
    else {
        return format!("  workspace {workspace} is not listed by jj\n");
    };
    let dir = shell_quote(&row.path.to_string_lossy());
    let mut out = format!(
        "  workspace {}  {}  {}  {}\n",
        row.workspace,
        row.state.as_str(),
        row.hold.as_str(),
        row.path.display()
    );
    match workspace_change(&row.path) {
        Some(change) => out.push_str(&format!(
            "    cd {dir} && jj log -r {change}\n    cd {dir} && jj diff --stat -r {change}\n"
        )),
        None => out.push_str(&format!(
            "    cd {dir} && jj log\n    cd {dir} && jj diff --stat\n"
        )),
    }
    match row.state {
        State::Unpushed => out.push_str(&format!("    cd {dir} && jjpush\n")),
        State::Conflict => out.push_str(&format!("    cd {dir} && jj resolve --list\n")),
        _ => {}
    }
    if !matches!(task.pr_state.as_deref(), Some("merged") | Some("closed")) {
        if let Some(pr) = &task.pr {
            out.push_str(&format!("    gh pr view {}\n", shell_quote(pr)));
        }
    }
    out
}

fn workspace_change(dir: &Path) -> Option<String> {
    let change = jj::stdout_in(
        Some(dir),
        &["log", "--no-graph", "-r", "@", "-T", "commit_id"],
        true,
    )
    .ok()?;
    let change = change.trim();
    if change.is_empty() {
        None
    } else {
        Some(change.to_string())
    }
}
