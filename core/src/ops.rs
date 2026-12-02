use crate::board::ProcSnapshot;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::jj;
use crate::lifecycle::Line;
use crate::task::{self, Store, Task};
use crate::util::{now_secs, realpath_m, task_slug, valid_task};

/// The task verbs shared by the CLI and the board, so both frontends report
/// the same ids, refusals and marker writes.
pub fn task_add(
    config: &Config,
    title: &str,
    id: Option<&str>,
    notes: &str,
    parent: Option<&str>,
) -> Result<String> {
    if title.is_empty() {
        return Err(Error::usage("rookery task add: a title is required"));
    }
    let explicit = id.is_some();
    let base = id.map(str::to_string).unwrap_or_else(|| task_slug(title));
    if base.is_empty() {
        return Err(Error::message(
            "rookery task add: the title needs a letter or digit",
        ));
    }
    if !valid_task(&base) {
        return Err(Error::invalid(format!(
            "rookery task add: invalid id '{base}' (use [A-Za-z0-9._-])"
        )));
    }
    let store = Store::new(&config.base);
    if let Some(parent) = parent {
        if !valid_task(parent) {
            return Err(Error::invalid(format!(
                "rookery task add: invalid parent '{parent}'"
            )));
        }
        if !store.is_open(parent)? {
            return Err(Error::refused(format!(
                "rookery task add: no open task named '{parent}'"
            )));
        }
    }
    if explicit && store.exists(&base)? {
        return Err(Error::invalid(format!(
            "rookery task add: task '{base}' already exists"
        )));
    }
    let mut attempt = base.clone();
    let mut number = 2;
    loop {
        if store.exists(&attempt)? {
            attempt = format!("{base}-{number}");
            number += 1;
            if number > 9 {
                return Err(Error::message(format!(
                    "rookery task add: no free id for '{base}'"
                )));
            }
            continue;
        }
        match store.add(&attempt, title, notes, parent) {
            Ok(()) => return Ok(attempt),
            Err(Error::Refused(_)) => {
                attempt = format!("{base}-{number}");
                number += 1;
                if number > 9 {
                    return Err(Error::message(format!(
                        "rookery task add: no free id for '{base}'"
                    )));
                }
            }
            Err(err) => return Err(err),
        }
    }
}

pub fn task_parent(config: &Config, child: &str, parent: Option<&str>) -> Result<String> {
    if !valid_task(child) {
        return Err(Error::invalid(format!(
            "rookery task parent: invalid task '{child}'"
        )));
    }
    if let Some(parent) = parent {
        if !valid_task(parent) {
            return Err(Error::invalid(format!(
                "rookery task parent: invalid parent '{parent}'"
            )));
        }
    }
    Store::new(&config.base).set_parent(child, parent)?;
    Ok(match parent {
        Some(parent) => format!("rookery: '{child}' is now a child of '{parent}'"),
        None => format!("rookery: '{child}' is now a root task"),
    })
}

pub fn task_assign(
    config: &Config,
    task: &str,
    workspace: &str,
    move_workspace: bool,
) -> Result<String> {
    if !valid_task(task) {
        return Err(Error::invalid(format!(
            "rookery task assign: invalid task '{task}'"
        )));
    }
    if !valid_task(workspace) {
        return Err(Error::invalid(format!(
            "rookery task assign: invalid workspace '{workspace}'"
        )));
    }
    if workspace == "default" {
        return Err(Error::message(
            "rookery task assign: the primary checkout is not a workspace to group",
        ));
    }
    if !jj::exists(workspace)? {
        return Err(Error::message(format!(
            "rookery task assign: no workspace named '{workspace}'"
        )));
    }
    Store::new(&config.base).assign(task, workspace, move_workspace)?;
    Ok(format!("rookery: '{workspace}' grouped under '{task}'"))
}

pub fn task_done(config: &Config, task: &str, recursive: bool) -> Result<Vec<Line>> {
    let store = Store::new(&config.base);
    let state = store.read()?;
    let Some(target) = state.tasks.iter().find(|entry| entry.id == task) else {
        return Err(Error::message(format!(
            "rookery task done: no task named '{task}'"
        )));
    };
    if target.status == task::ARCHIVED {
        return Err(Error::message(format!(
            "rookery task done: '{task}' is archived"
        )));
    }
    let children: Vec<&Task> = state
        .tasks
        .iter()
        .filter(|entry| entry.parent.as_deref() == Some(task) && entry.status != task::ARCHIVED)
        .collect();
    if !children.is_empty() && !recursive {
        return Err(Error::refused(format!(
            "rookery task done: '{task}' has open child tasks; use --recursive or finish them first"
        )));
    }
    let mut subtree = vec![target];
    subtree.extend(children);
    // A root with a recorded lead seat has work even before its first worker:
    // the seat is the person's review record and the task still needs the
    // done-then-release path.
    if subtree.iter().all(|entry| entry.workspaces.is_empty()) && target.orchestrator.is_none() {
        return Err(Error::message(format!(
            "rookery task done: '{task}' has no workspaces; use 'rookery task archive {task}'"
        )));
    }
    // The lead owns the lifecycle decision. A worker runs inside one of the
    // task's workspaces, so it cannot declare the whole task finished.
    if let Some(current) = jj::workspace_at_cwd(config)? {
        if subtree.iter().any(|entry| {
            entry
                .workspaces
                .iter()
                .any(|workspace| workspace == &current)
        }) {
            return Err(Error::refused(format!(
                "rookery task done: '{current}' is grouped under '{task}'; a worker cannot finish its own task. Run this from the lead's ungrouped workspace."
            )));
        }
    }

    let mut lines = Vec::new();
    for entry in &subtree {
        let mut present = Vec::new();
        for workspace in &entry.workspaces {
            if !jj::exists(workspace)? {
                lines.push(Line {
                    stderr: true,
                    text: format!("rookery: dropping '{workspace}' (no such workspace)"),
                });
                continue;
            }
            present.push(workspace.clone());
            match jj::state(config, workspace, None) {
                Ok((state, _)) if state.has_work() => lines.push(Line {
                    stderr: true,
                    text: format!(
                        "rookery: '{workspace}' has {}; clean --apply will keep it until that is resolved",
                        state.as_str()
                    ),
                }),
                Err(_) => lines.push(Line {
                    stderr: true,
                    text: format!(
                        "rookery: cannot classify '{workspace}'; clean --apply will decide"
                    ),
                }),
                _ => {}
            }
            let marker = config.clean_marker(workspace);
            std::fs::write(&marker, format!("{}\n", now_secs())).map_err(|err| {
                Error::message(format!("rookery: cannot mark '{workspace}': {err}"))
            })?;
            lines.push(Line {
                stderr: false,
                text: format!("rookery: '{workspace}' marked for cleanup"),
            });
        }
        for workspace in entry
            .workspaces
            .iter()
            .filter(|workspace| !present.contains(workspace))
        {
            store.drop_ws(workspace)?;
        }
        // A root with a recorded lead seat is finished, never archived: the
        // person releases the seat after closing the lead conversation.
        let has_lead = entry.id == task && target.orchestrator.is_some();
        if present.is_empty() && !(entry.id == task && subtree.len() > 1) && !has_lead {
            store.set_status(&entry.id, task::ARCHIVED)?;
            lines.push(Line {
                stderr: false,
                text: format!(
                    "rookery: task '{}' archived (no workspaces remain)",
                    entry.id
                ),
            });
        } else {
            store.set_status(&entry.id, task::DONE)?;
            lines.push(Line {
                stderr: false,
                text: format!("rookery: task '{}' is done", entry.id),
            });
        }
    }
    if target.workspaces.is_empty() {
        let _ = store.archive_if_empty_done(task)?;
    }
    lines.push(Line {
        stderr: false,
        text: format!(
            "rookery: task '{task}' is done; run 'rookery clean --apply' to reclaim its workspaces"
        ),
    });
    if let Some(lead) = &target.orchestrator {
        lines.push(Line {
            stderr: false,
            text: format!(
                "rookery: task '{task}' keeps its lead seat '{lead}'; after reviewing the conversation, run 'rookery task release {task}' and 'rookery task archive {task}'"
            ),
        });
    }
    Ok(lines)
}

/// Record the ungrouped workspace that leads a root task. The caller owns the
/// jj checks; the store owns the structural ones.
pub fn task_lead(config: &Config, task: &str, workspace: Option<&str>) -> Result<String> {
    if !valid_task(task) {
        return Err(Error::invalid(format!(
            "rookery task lead: invalid task '{task}'"
        )));
    }
    let store = Store::new(&config.base);
    let Some(entry) = store.task(task)? else {
        return Err(Error::refused(format!(
            "rookery task lead: no task named '{task}'"
        )));
    };
    if entry.status == task::ARCHIVED {
        return Err(Error::refused(format!(
            "rookery task lead: task '{task}' is archived"
        )));
    }
    if entry.parent.is_some() {
        return Err(Error::refused(format!(
            "rookery task lead: task '{task}' is a child; only a root task has a lead seat"
        )));
    }
    let workspace = match workspace {
        Some(workspace) => workspace.to_string(),
        None => jj::workspace_at_cwd(config)?.ok_or_else(|| {
            Error::message(
                "rookery task lead: not inside a registered workspace; pass the workspace explicitly",
            )
        })?,
    };
    if !valid_task(&workspace) {
        return Err(Error::invalid(format!(
            "rookery task lead: invalid workspace '{workspace}'"
        )));
    }
    if workspace == "default" {
        return Err(Error::message(
            "rookery task lead: the primary checkout is not a seat",
        ));
    }
    if !jj::exists(&workspace)? {
        return Err(Error::message(format!(
            "rookery task lead: no workspace named '{workspace}'"
        )));
    }
    store.set_orchestrator(task, Some(&workspace))?;
    Ok(format!("rookery: task '{task}' lead seat is '{workspace}'"))
}

/// Release the lead seat so the task can be archived and the workspace swept.
/// A live process holds it: the person closes the lead conversation first.
pub fn task_release(config: &Config, task: &str) -> Result<String> {
    if !valid_task(task) {
        return Err(Error::invalid(format!(
            "rookery task release: invalid task '{task}'"
        )));
    }
    let store = Store::new(&config.base);
    let Some(entry) = store.task(task)? else {
        return Err(Error::refused(format!(
            "rookery task release: no task named '{task}'"
        )));
    };
    let Some(workspace) = entry.orchestrator.clone() else {
        return Err(Error::message(format!(
            "rookery task release: task '{task}' has no lead seat"
        )));
    };
    if jj::exists(&workspace)? {
        if entry.status == task::OPEN {
            return Err(Error::refused(format!(
                "rookery task release: task '{task}' is still open; finish it with 'rookery task done {task}' first"
            )));
        }
        let dir = realpath_m(&jj::ws_root_for(config, &workspace)?);
        let snapshot = ProcSnapshot::scan(None);
        if snapshot.live(&dir, &config.live_exclude) {
            return Err(Error::message(format!(
                "rookery task release: a process is still active in the lead workspace '{workspace}'; close the lead conversation first"
            )));
        }
    }
    store.set_orchestrator(task, None)?;
    Ok(format!(
        "rookery: task '{task}' lead seat released (was '{workspace}')"
    ))
}

pub fn task_note(config: &Config, task: &str, text: &str) -> Result<String> {
    let text = text.trim();
    if text.is_empty() {
        return Err(Error::usage("rookery task note: text is required"));
    }
    Store::new(&config.base).note(task, text)?;
    Ok(format!("rookery: task '{task}' note added"))
}

/// Record the board facts a worker task carries. `--clear` drops all of them;
/// a flag with an empty value clears that one fact. The lifecycle is not
/// touched.
pub fn task_fact(
    config: &Config,
    task: &str,
    pr: Option<&str>,
    report: Option<&str>,
    pr_state: Option<&str>,
    clear: bool,
) -> Result<String> {
    let store = Store::new(&config.base);
    if clear {
        if pr.is_some() || report.is_some() || pr_state.is_some() {
            return Err(Error::usage("rookery task fact: --clear takes no fact"));
        }
        store.clear_facts(task)?;
        return Ok(format!("rookery: task '{task}' facts cleared"));
    }
    if pr.is_none() && report.is_none() && pr_state.is_none() {
        return Err(Error::usage(
            "rookery task fact: --pr, --report, --pr-state or --clear is required",
        ));
    }
    if let Some(state) = pr_state {
        if !matches!(state, "open" | "merged" | "closed" | "unknown") {
            return Err(Error::invalid(format!(
                "rookery task fact: invalid PR state '{state}' (use open, merged, closed or unknown)"
            )));
        }
        if pr == Some("") {
            return Err(Error::usage(
                "rookery task fact: --pr-state takes a PR; do not clear --pr in the same call",
            ));
        }
    }
    store.set_facts(task, pr, report, pr_state)?;
    Ok(format!("rookery: task '{task}' facts updated"))
}
