use crate::board::ProcSnapshot;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::jj;
use crate::lifecycle::{self, approve_envrc};
use crate::seat::seat_name;
use crate::task::Store;
use crate::util::realpath_m;
use serde::Serialize;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default)]
pub struct RexOptions {
    pub focus: bool,
    pub session: Option<String>,
    pub wait_secs: u64,
    pub task_id: Option<String>,
    pub task: Option<String>,
    pub extra: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RexSeat {
    pub task: String,
    pub task_id: String,
    pub dir: String,
    pub label: String,
    pub rex_session: String,
    pub rex_window: String,
    pub rex_block: String,
    pub agent_session: String,
    pub ready: bool,
}

pub(crate) struct Claim {
    pub(crate) session: String,
    pub(crate) block: String,
}

/// Create the workspace and open an OpenCode window in a Rex session. The
/// workspace is created here, not by a shell inside the new pane, so the
/// caller gets a directory and a block id before the agent prompts.
pub fn launch(config: &Config, options: &RexOptions) -> Result<RexSeat> {
    let task = seat_name(
        config,
        options.task_id.as_deref(),
        options.task.as_deref(),
        "rookery rex",
    )?;
    let session = target_session(config, options.session.as_deref())?;

    let (dir, program, args) = if jj::exists(&task)? {
        let dir = realpath_m(&jj::ws_root_for(config, &task)?);
        approve_envrc(config, &dir);
        let snapshot = ProcSnapshot::scan(None);
        if snapshot.live(&dir, &config.live_exclude) {
            return Err(Error::message(format!(
                "'{task}' already has a live session in {}; refusing a second agent in the same workspace",
                dir.display()
            )));
        }
        (dir, config.agent_bin.clone(), options.extra.clone())
    } else {
        let mut warnings = Vec::new();
        let launch = lifecycle::create(
            config,
            &task,
            &options.extra,
            false,
            false,
            false,
            &mut warnings,
        )?;
        if let Some(task_id) = &options.task_id {
            let store = Store::new(&config.base);
            // `--task` is explicit: a caller's inherited ROOKERY_TASK_ASSIGN
            // must not make the grouping fail after a successful create.
            store.assign(task_id, &task, true)?;
        }
        (realpath_m(&launch.dir), launch.program, launch.args)
    };

    let value = window_new(
        config,
        &session,
        &task,
        &dir,
        &program,
        &args,
        options.focus,
    )?;
    let block = value
        .pointer("/block_ids/0")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if block.is_empty() {
        return Err(Error::message(format!(
            "rookery rex: rex did not return a block: {value}"
        )));
    }
    let window = value
        .get("window_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if window.is_empty() {
        return Err(Error::message(format!(
            "rookery rex: rex did not return a window: {value}"
        )));
    }
    let rex_session = value
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or(session.as_str())
        .to_string();

    let mut agent_session = String::new();
    let mut ready = false;
    if options.wait_secs > 0 {
        let deadline = Instant::now() + Duration::from_secs(options.wait_secs);
        loop {
            let sessions = sessions_for_block(config, block)
                .map_err(|err| Error::message(format!("rookery rex: {err}")))?;
            match sessions.as_slice() {
                [] => {}
                [session] => {
                    agent_session = session.clone();
                    ready = true;
                    break;
                }
                many => {
                    return Err(Error::message(format!(
                        "rookery rex: {} OpenCode sessions claim block {block}; inspect it before prompting",
                        many.len()
                    )));
                }
            }
            if Instant::now() >= deadline {
                return Err(Error::message(format!(
                    "rookery rex: block {block} created, but no OpenCode session reported within {}s; inspect it before prompting",
                    options.wait_secs
                )));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    Ok(RexSeat {
        task: task.clone(),
        task_id: options.task_id.clone().unwrap_or_default(),
        dir: dir.to_string_lossy().into_owned(),
        label: task,
        rex_session,
        rex_window: window.to_string(),
        rex_block: block.to_string(),
        agent_session,
        ready,
    })
}

/// Resolve the Rex session to open the window in. A tool shell has no
/// REX_BLOCK, so the rex-seat claim the TUI plugin writes is the bridge; an
/// ambiguous claim refuses rather than open a window in someone else's pane.
fn target_session(config: &Config, explicit: Option<&str>) -> Result<String> {
    if let Some(session) = explicit {
        if session.is_empty() {
            return Err(Error::usage("rookery rex: --session must not be empty"));
        }
        return Ok(session.to_string());
    }
    if let Some(block) = std::env::var("REX_BLOCK")
        .ok()
        .filter(|value| !value.is_empty())
    {
        return Ok(block);
    }
    let claims =
        read_claims(config).map_err(|err| Error::message(format!("rookery rex: {err}")))?;
    if let Some(caller) = std::env::var("OPENCODE_SESSION_ID")
        .ok()
        .filter(|value| !value.is_empty())
    {
        let mut blocks: Vec<&str> = claims
            .iter()
            .filter(|claim| claim.session == caller)
            .map(|claim| claim.block.as_str())
            .collect();
        blocks.sort_unstable();
        blocks.dedup();
        match blocks.as_slice() {
            [] => {}
            [block] => return Ok((*block).to_string()),
            many => {
                return Err(Error::message(format!(
                    "rookery rex: {} live Rex panes claim session {caller}; pass --session or run from the pane",
                    many.len()
                )));
            }
        }
    }
    let sessions = rex_sessions(config)?;
    match sessions.as_slice() {
        [session] => Ok(session.clone()),
        [] => Err(Error::message(
            "rookery rex: no Rex session is running; start Rex or pass --session",
        )),
        many => Err(Error::message(format!(
            "rookery rex: {} Rex sessions are running; pass --session",
            many.len()
        ))),
    }
}

pub(crate) fn read_claims(config: &Config) -> Result<Vec<Claim>> {
    let entries = match fs::read_dir(&config.rex_seat_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(Error::message(format!(
                "cannot read {}: {err}",
                config.rex_seat_dir.display()
            )));
        }
    };
    let mut claims = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((session, pid)) = name.rsplit_once('.') else {
            continue;
        };
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        // The pid in the name tells a live TUI from a claim it left behind;
        // the rexume wrapper deletes the stale ones, the launcher only skips.
        if !Path::new("/proc").join(pid.to_string()).exists() {
            continue;
        }
        let Ok(body) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let block = body.trim();
        if block.is_empty() {
            continue;
        }
        claims.push(Claim {
            session: session.to_string(),
            block: block.to_string(),
        });
    }
    Ok(claims)
}

pub(crate) fn sessions_for_block(config: &Config, block: &str) -> Result<Vec<String>> {
    let mut sessions: Vec<String> = read_claims(config)?
        .into_iter()
        .filter(|claim| claim.block == block)
        .map(|claim| claim.session)
        .collect();
    sessions.sort_unstable();
    sessions.dedup();
    Ok(sessions)
}

/// The blocks the Rex server still lists. A claim's pid only proves the TUI
/// process is alive; the server owns whether the pane still exists.
pub(crate) fn live_blocks(config: &Config) -> Result<Vec<String>> {
    let output = rex_output(
        config,
        &[
            "--autostart=false",
            "--timeout",
            "2s",
            "block",
            "ls",
            "--all",
            "-q",
        ],
    )?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(Error::message(format!(
            "cannot read Rex blocks: {}",
            detail.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

#[derive(Clone, Debug)]
pub(crate) struct BlockDetails {
    pub(crate) session: String,
    pub(crate) window: String,
}

/// Resolve a live block's session and window. The claim body names only the
/// block; the server is the authority for the other two ids.
pub(crate) fn block_details(config: &Config, block: &str) -> Result<BlockDetails> {
    let output = rex_output(
        config,
        &[
            "--autostart=false",
            "--timeout",
            "2s",
            "block",
            "inspect",
            block,
            "--json",
        ],
    )?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(Error::message(format!(
            "cannot inspect Rex block {block}: {}",
            detail.trim()
        )));
    }
    let value: Value = serde_json::from_slice(&output.stdout)
        .map_err(|err| Error::message(format!("cannot parse rex block inspect output: {err}")))?;
    let session = value
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let window = value
        .pointer("/block/window_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if session.is_empty() || window.is_empty() {
        return Err(Error::message(format!(
            "rex block inspect {block} returned no session and window"
        )));
    }
    Ok(BlockDetails { session, window })
}

fn rex_output(config: &Config, args: &[&str]) -> Result<Output> {
    Command::new(&config.rex_bin)
        .args(args)
        .output()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                Error::message(format!("rex binary not found: {}", config.rex_bin))
            } else {
                Error::message(format!("cannot run {}: {err}", config.rex_bin))
            }
        })
}

fn rex_sessions(config: &Config) -> Result<Vec<String>> {
    let output = Command::new(&config.rex_bin)
        .args(["--autostart=false", "session", "ls", "--json"])
        .output()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                Error::message(format!("rex binary not found: {}", config.rex_bin))
            } else {
                Error::message(format!("cannot run {}: {err}", config.rex_bin))
            }
        })?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(Error::message(format!(
            "rookery rex: cannot list Rex sessions: {}",
            detail.trim()
        )));
    }
    let value: Value = serde_json::from_slice(&output.stdout).map_err(|err| {
        Error::message(format!(
            "rookery rex: cannot parse rex session ls output: {err}"
        ))
    })?;
    Ok(value
        .get("sessions")
        .and_then(Value::as_array)
        .map(|sessions| {
            sessions
                .iter()
                .filter_map(|session| {
                    session
                        .get("session_id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default())
}

fn window_new(
    config: &Config,
    session: &str,
    label: &str,
    dir: &Path,
    program: &str,
    args: &[String],
    focus: bool,
) -> Result<Value> {
    let dir = dir.to_string_lossy();
    let mut command = Command::new(&config.rex_bin);
    command.args([
        "window",
        "new",
        label,
        "-s",
        session,
        "-c",
        dir.as_ref(),
        "--json",
    ]);
    if !focus {
        command.arg("--focus=false");
    }
    command.arg("--").arg(program).args(args);
    let output = command.output().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            Error::message(format!("rex binary not found: {}", config.rex_bin))
        } else {
            Error::message(format!("cannot run {}: {err}", config.rex_bin))
        }
    })?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(Error::message(format!(
            "rookery rex: rex window new failed: {}",
            detail.trim()
        )));
    }
    serde_json::from_slice(&output.stdout).map_err(|err| {
        Error::message(format!(
            "rookery rex: cannot parse rex window new output: {err}"
        ))
    })
}
