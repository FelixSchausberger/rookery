use crate::error::{Error, Result};
use crate::util::{home, is_writable, xdg_cache, xdg_config, xdg_data, xdg_state};
use regex::Regex;
use std::env;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// The pre-rename names are read only when the new name is empty. The wrapper
/// pinning `ROOKERY_*` defaults therefore wins over an inherited `OCWS_*`.
const FALLBACK: &[&str] = &[
    "BASE",
    "WS_PREFIX",
    "TRUNK",
    "V2",
    "GC_AGE",
    "GC_EMPTY_AGE",
    "GC_SESSION_AGE",
    "WAIT_STALE_DAYS",
    "LIVE_EXCLUDE",
    "BOARD_JOBS",
    "NO_MAINT",
    "HOOK_PRE_CREATE",
    "HOOK_POST_CREATE",
    "HOOK_PRE_DELETE",
    "HOOK_POST_DELETE",
];

// Per-project LSP and MCP daemons inherit the spawning session's cwd and
// outlive it. The fleet's nixd wrapper and mcp-language-server do not carry
// the `-wrapped` suffix the original pattern assumed, so they are listed
// explicitly; a workspace held only by one of them is idle.
const DEFAULT_LIVE_EXCLUDE: &str = r"(^|/)[^ ]*(mcp-[a-z0-9._-]+-wrapped|mcp-language-server|nix-language-server|nixd(-attrset-eval)?)[^ ]*";

#[derive(Clone, Debug, Default)]
pub struct Hooks {
    pub pre_create: String,
    pub post_create: String,
    pub pre_delete: String,
    pub post_delete: String,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub root: PathBuf,
    pub base: PathBuf,
    pub ws_prefix: String,
    pub trunk: String,
    pub v2: bool,
    pub gc_age: i64,
    pub gc_empty_age: i64,
    pub gc_session_age: i64,
    /// Child subagent transcripts older than this are pruned by `reap`.
    /// Top-level conversations are never pruned automatically.
    pub reap_child_age: i64,
    pub wait_stale_days: i64,
    pub task_stale_days: i64,
    /// A task-less workspace older than this is a stray in the audit.
    pub stray_days: i64,
    pub live_exclude: Regex,
    pub board_jobs: usize,
    pub no_maint: bool,
    pub task_assign: Option<String>,
    pub hooks: Hooks,
    pub session_db: PathBuf,
    /// Where `reap` writes a conversation export before deleting it.
    pub session_archive: PathBuf,
    /// The agent CLI that owns the session database; overridable for V2.
    pub agent_bin: String,
    /// Base URL of the running agent service API. Unset leaves a dead
    /// top-level conversation in the database; set, `reap` archives it.
    pub agent_api: Option<String>,
    /// Service config written by the agent server, holding the API password.
    pub agent_service_config: PathBuf,
    pub cache_dir: PathBuf,
    /// The board cache's repository identity. Computed on the first board read
    /// and shared by every clone, so a long-lived TUI does not re-run
    /// `jj config path` on each refresh.
    pub repo_id: Arc<OnceLock<String>>,
    pub herdr_bin: String,
    /// The Rex CLI the Rex launcher drives. The fleet's Rookery wrapper names
    /// the package path when the agent tool shell PATH does not.
    pub rex_bin: String,
    /// The rex-seat claim directory the TUI plugin writes and the rexume
    /// wrapper reads, so the launcher can map a session to its live pane.
    pub rex_seat_dir: PathBuf,
    /// The CLI the herdr pane re-enters to create a seat. The CLI itself uses
    /// its own executable; the TUI wrapper points this at the configured CLI.
    pub rookery_bin: PathBuf,
}

impl Config {
    pub fn load(v2_flag: bool) -> Result<Self> {
        apply_fallbacks();
        let root = crate::jj::workspace_root()?;
        let base = resolve_base(&root)?;
        let live_exclude = build_live_exclude();
        let v2 = v2_flag || env_nonempty("ROOKERY_V2").as_deref() == Some("1");
        Ok(Self {
            root,
            base,
            ws_prefix: env_nonempty("ROOKERY_WS_PREFIX").unwrap_or_else(|| "ws-".to_string()),
            trunk: env_nonempty("ROOKERY_TRUNK").unwrap_or_else(|| "main@origin".to_string()),
            v2,
            gc_age: env_i64("ROOKERY_GC_AGE", 86400),
            gc_empty_age: env_i64("ROOKERY_GC_EMPTY_AGE", 21600),
            gc_session_age: env_i64("ROOKERY_GC_SESSION_AGE", 604800),
            reap_child_age: env_i64("ROOKERY_REAP_CHILD_AGE", 604800),
            wait_stale_days: env_i64("ROOKERY_WAIT_STALE_DAYS", 14),
            task_stale_days: env_i64("ROOKERY_TASK_STALE_DAYS", 14),
            stray_days: env_i64("ROOKERY_STRAY_DAYS", 7),
            live_exclude,
            board_jobs: board_jobs(),
            no_maint: env_nonempty("ROOKERY_NO_MAINT").as_deref() == Some("1"),
            task_assign: env_nonempty("ROOKERY_TASK_ASSIGN"),
            hooks: Hooks {
                pre_create: env_nonempty("ROOKERY_HOOK_PRE_CREATE").unwrap_or_default(),
                post_create: env_nonempty("ROOKERY_HOOK_POST_CREATE").unwrap_or_default(),
                pre_delete: env_nonempty("ROOKERY_HOOK_PRE_DELETE").unwrap_or_default(),
                post_delete: env_nonempty("ROOKERY_HOOK_POST_DELETE").unwrap_or_default(),
            },
            session_db: xdg_data("opencode").join("opencode.db"),
            session_archive: env_nonempty("ROOKERY_SESSION_ARCHIVE")
                .map(PathBuf::from)
                .unwrap_or_else(|| xdg_data("rookery").join("sessions")),
            agent_bin: env_nonempty("ROOKERY_AGENT_BIN")
                .unwrap_or_else(|| if v2 { "opencode2" } else { "opencode" }.to_string()),
            agent_api: env_nonempty("ROOKERY_AGENT_API"),
            agent_service_config: env_nonempty("ROOKERY_AGENT_SERVICE_CONFIG")
                .map(PathBuf::from)
                .unwrap_or_else(|| xdg_config("opencode").join("service-prod.json")),
            cache_dir: xdg_cache("rookery"),
            repo_id: Arc::new(OnceLock::new()),
            herdr_bin: env_nonempty("HERDR_BIN_PATH").unwrap_or_else(|| "herdr".to_string()),
            rex_bin: env_nonempty("REX_BIN").unwrap_or_else(|| "rex".to_string()),
            rex_seat_dir: env_nonempty("ROOKERY_REX_SEAT_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| xdg_state("opencode").join("rex-seat")),
            rookery_bin: env_nonempty("ROOKERY_BIN")
                .map(PathBuf::from)
                .or_else(|| std::env::current_exe().ok())
                .unwrap_or_else(|| PathBuf::from("rookery")),
        })
    }

    pub fn ws_dir(&self, task: &str) -> PathBuf {
        self.base.join(format!("{}{task}", self.ws_prefix))
    }

    pub fn wait_marker(&self, workspace: &str) -> PathBuf {
        self.base.join(format!("{workspace}.wait"))
    }

    pub fn clean_marker(&self, workspace: &str) -> PathBuf {
        self.base.join(format!("{workspace}.clean"))
    }
}

fn apply_fallbacks() {
    for name in FALLBACK {
        let new = format!("ROOKERY_{name}");
        let old = format!("OCWS_{name}");
        if env_nonempty(&new).is_some() {
            continue;
        }
        if let Some(value) = env_nonempty(&old) {
            // Edition 2021: set_var is safe here and the process is before threads.
            env::set_var(new, value);
        }
    }
}

fn env_nonempty(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}

fn env_i64(name: &str, default: i64) -> i64 {
    env_nonempty(name)
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn board_jobs() -> usize {
    let mut jobs = env_nonempty("ROOKERY_BOARD_JOBS")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(8);
    if jobs < 1 {
        jobs = 8;
    }
    jobs.min(32)
}

fn build_live_exclude() -> Regex {
    let pattern = match env_nonempty("ROOKERY_LIVE_EXCLUDE") {
        Some(extra) => format!("{DEFAULT_LIVE_EXCLUDE}|{extra}"),
        None => DEFAULT_LIVE_EXCLUDE.to_string(),
    };
    Regex::new(&pattern).unwrap_or_else(|_| Regex::new(DEFAULT_LIVE_EXCLUDE).unwrap())
}

fn resolve_base(root: &Path) -> Result<PathBuf> {
    let configured = env_nonempty("ROOKERY_BASE");
    let mut base = match configured {
        Some(value) => PathBuf::from(value),
        None => {
            let candidate = root
                .parent()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/"));
            if is_writable(&candidate) {
                candidate
            } else {
                let fallback = xdg_data("ocws");
                std::fs::create_dir_all(&fallback).map_err(|err| {
                    Error::message(format!(
                        "rookery: cannot create the base directory '{}': {err}",
                        fallback.display()
                    ))
                })?;
                fallback
            }
        }
    };
    if !is_writable(&base) {
        base = PathBuf::from("/tmp/opencode");
    }
    std::fs::create_dir_all(&base).map_err(|err| {
        Error::message(format!(
            "rookery: cannot create the base directory '{}': {err}",
            base.display()
        ))
    })?;
    Ok(base)
}

/// Only used by tests and the CLI help; the process home is the same one the
/// shell defaults to.
#[allow(dead_code)]
pub fn home_dir() -> PathBuf {
    home()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auxiliary_agent_daemons_are_excluded_from_liveness() {
        let pattern = Regex::new(DEFAULT_LIVE_EXCLUDE).unwrap();
        for command in [
            "/nix/store/abc-nixd/bin/nixd",
            "nixd-attrset-eval",
            "/nix/store/abc-mcp-language-server/bin/mcp-language-server --workspace .",
            "/nix/store/abc-nix-language-server/bin/nix-language-server",
            "/nix/store/abc-mcp-nixos-wrapped/bin/mcp-nixos-wrapped",
        ] {
            assert!(pattern.is_match(command), "not excluded: {command}");
        }
        for command in ["opencode", "sleep 30", "/per/etc/nixos"] {
            assert!(!pattern.is_match(command), "wrongly excluded: {command}");
        }
    }
}
