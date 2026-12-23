use clap::{Parser, Subcommand};
use rookery_core::audit::{self, Thresholds};
use rookery_core::board::Board;
use rookery_core::config::Config;
use rookery_core::error::{Error, Result};
use rookery_core::lifecycle::{self, Launch, Line};
use rookery_core::review;
use rookery_core::rex::{self, RexOptions};
use rookery_core::seat::{self, HerdrOptions};
use rookery_core::task::{Store, Task};
use rookery_core::util::{now_secs, realpath_m, xdg_cache};
use serde::Serialize;
use std::collections::HashSet;
use std::io::{IsTerminal, Write};
use std::os::unix::process::CommandExt;
use std::process::Command;

const USAGE: &str = "\
Usage:
  rookery <task> [-- <opencode args>...]   create a workspace and run opencode there
  rookery tab <task> [-- <opencode args>]  create a workspace in a new zellij tab
  rookery create <workspace> [--json]      create a workspace without starting an agent
  rookery herdr [--json] [--no-focus] [--workspace ID] [--wait[=SECONDS]] [--task ID] [<task>] [-- <opencode args>]
  rookery rex [--json] [--no-focus] [--session ID] [--wait[=SECONDS]] [--task ID] [<task>] [-- <opencode args>]
  rookery seat [--json]
  rookery title <text...>
  rookery ls [--counts|--board|--json] [--refresh]
  rookery ls --tasks [--json] [--refresh]  task-first lanes with roles and facts
  rookery audit [--json]                   derived stray/blocked/silent/stale exceptions
  rookery why <task>                       explain the cleanup gate for a root task
  rookery review <task>                    read-only handoff: PRs, reports, workspace commands
  rookery task add [--json] [--id ID] [--parent ID] [--notes TEXT] <title...>
  rookery task parent [--clear] <child> [<parent>]
  rookery task assign [--move] <task> <workspace>
  rookery task list [--json]
  rookery task lead <task> [workspace]
  rookery task release <task>
  rookery task done [--recursive] <task>
  rookery task note <task> <text...>
  rookery task fact <task> [--pr URL] [--pr-state STATE] [--report PATH] [--clear]
  rookery task archive <task>
  rookery clean [--current|<workspace>] [--unmark]
  rookery clean --apply
  rookery open <workspace|task>
  rookery wait <task> [reason...]
  rookery go <task>
  rookery done [--force] <task>
  rookery rm [--force] <task>
  rookery gc
  rookery reap [--dry-run] [--roots]

Environment: ROOKERY_BASE, ROOKERY_WS_PREFIX, ROOKERY_TRUNK, ROOKERY_V2,
ROOKERY_GC_AGE, ROOKERY_GC_EMPTY_AGE, ROOKERY_GC_SESSION_AGE,
ROOKERY_REAP_CHILD_AGE, ROOKERY_WAIT_STALE_DAYS, ROOKERY_TASK_STALE_DAYS,
ROOKERY_STRAY_DAYS, ROOKERY_LIVE_EXCLUDE, ROOKERY_BOARD_JOBS, ROOKERY_NO_MAINT,
ROOKERY_TASK_ASSIGN,
ROOKERY_SESSION_ARCHIVE, ROOKERY_AGENT_BIN, REX_BIN, ROOKERY_REX_SEAT_DIR,
ROOKERY_HOOK_{PRE,POST}_{CREATE,DELETE}.
The OCWS_* names are read when the ROOKERY_* name is unset.
";

#[derive(Parser)]
#[command(
    name = "rookery",
    version,
    about = "A rookery of jj workspaces for coding agents",
    disable_help_subcommand = true,
    allow_external_subcommands = true
)]
struct Cli {
    /// Run the opencode2 entry point instead of opencode.
    #[arg(long = "v2", global = true)]
    v2: bool,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a workspace without launching an agent.
    Create {
        workspace: String,
        #[arg(long)]
        json: bool,
    },
    /// Create a workspace in a new zellij tab.
    Tab {
        #[arg(required = true)]
        task: String,
        #[arg(last = true)]
        extra: Vec<String>,
    },
    /// Start an agent seat in a new herdr tab.
    Herdr {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        no_focus: bool,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(
            long,
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "180"
        )]
        wait: Option<u64>,
        #[arg(long)]
        task: Option<String>,
        task_name: Option<String>,
        #[arg(last = true)]
        extra: Vec<String>,
    },
    /// Create a workspace and open it in a Rex window.
    Rex {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        no_focus: bool,
        #[arg(long)]
        session: Option<String>,
        #[arg(
            long,
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "180"
        )]
        wait: Option<u64>,
        #[arg(long)]
        task: Option<String>,
        task_name: Option<String>,
        #[arg(last = true)]
        extra: Vec<String>,
    },
    /// Print the calling agent's Rex block or herdr workspace, tab and pane.
    Seat {
        #[arg(long)]
        json: bool,
    },
    /// Claim the current seat from the session title.
    Title {
        #[arg(required = true, trailing_var_arg = true)]
        text: Vec<String>,
    },
    /// Classify every workspace.
    #[command(alias = "list")]
    Ls {
        #[arg(long)]
        counts: bool,
        #[arg(long)]
        board: bool,
        /// Render the task-first lanes over the task tree; combine with --json
        /// for the task-first read model.
        #[arg(long)]
        tasks: bool,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        refresh: bool,
    },
    /// Derive the stray, blocked, silent and stale exceptions without writing.
    Audit {
        #[arg(long)]
        json: bool,
    },
    /// Explain the cleanup gate for a root task.
    Why { task: String },
    /// Print the read-only review handoff for a task.
    Review { task: String },
    /// Group workspaces under a stable task id.
    Task {
        #[command(subcommand)]
        command: TaskCmd,
    },
    /// Mark or sweep a workspace for cleanup.
    Clean {
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        unmark: bool,
        #[arg(long)]
        current: bool,
        target: Option<String>,
    },
    /// Focus a workspace's seat, starting one in a new tab when none runs.
    Open { target: String },
    /// Park a workspace so gc keeps it.
    Wait {
        task: String,
        #[arg(trailing_var_arg = true)]
        reason: Vec<String>,
    },
    /// Release a parked workspace.
    Go { task: String },
    /// Remove a finished workspace.
    Done {
        #[arg(long)]
        force: bool,
        task: String,
    },
    /// Remove a workspace.
    #[command(alias = "forget")]
    Rm {
        #[arg(long)]
        force: bool,
        task: String,
    },
    /// Reclaim empty and merged workspaces past the age gate.
    Gc,
    /// Prune child subagent transcripts; with --roots, also export and delete
    /// top-level conversations whose workspace is gone.
    Reap {
        #[arg(long)]
        dry_run: bool,
        /// Also delete dead top-level conversations. Never the default.
        #[arg(long)]
        roots: bool,
    },
    #[command(external_subcommand)]
    External(Vec<String>),
}

#[derive(Subcommand)]
enum TaskCmd {
    Add {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        parent: Option<String>,
        #[arg(long)]
        notes: Option<String>,
        #[arg(required = true, trailing_var_arg = true)]
        title: Vec<String>,
    },
    Parent {
        #[arg(long)]
        clear: bool,
        child: String,
        parent: Option<String>,
    },
    Assign {
        #[arg(long = "move")]
        move_workspace: bool,
        task: String,
        workspace: String,
    },
    List {
        #[arg(long)]
        json: bool,
    },
    Lead {
        task: String,
        workspace: Option<String>,
    },
    Release {
        task: String,
    },
    Done {
        #[arg(long)]
        recursive: bool,
        task: String,
    },
    Note {
        task: String,
        #[arg(required = true, trailing_var_arg = true)]
        text: Vec<String>,
    },
    Fact {
        task: String,
        #[arg(long)]
        pr: Option<String>,
        #[arg(long = "pr-state")]
        pr_state: Option<String>,
        #[arg(long)]
        report: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    Archive {
        task: String,
    },
}

fn main() -> std::process::ExitCode {
    // Rust ignores SIGPIPE by default, so a consumer that closes the pipe
    // turns the next print! into a panic and a core dump. Restore the default
    // disposition so a closed pipeline ends the CLI normally.
    // SAFETY: the disposition is process-global and is set before any threads
    // or output paths start.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            std::process::ExitCode::from(err.exit_code() as u8)
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    // `allow_external_subcommands` turns any unknown word into a task name, so
    // `rookery help` used to create a workspace named help before it could say
    // anything. Handle it before Config::load, which needs a jj repository.
    if let Some(Cmd::External(args)) = &cli.command {
        if args.first().map(String::as_str) == Some("help") {
            print!("{USAGE}");
            return Ok(());
        }
    }
    if cli.command.is_none() {
        eprint!("{USAGE}");
        std::process::exit(2);
    }
    let config = Config::load(cli.v2)?;
    let mut warnings: Vec<String> = Vec::new();
    match cli.command.expect("checked above") {
        Cmd::Create { workspace, json } => {
            let launch =
                lifecycle::create(&config, &workspace, &[], false, false, json, &mut warnings);
            print_warnings(&warnings);
            let launch = launch?;
            let dir = realpath_m(&launch.dir);
            if json {
                print_json(&CreateJson {
                    workspace: &workspace,
                    dir: dir.to_string_lossy().into_owned(),
                })?;
            } else {
                println!(
                    "rookery: workspace '{workspace}' created at {}",
                    dir.display()
                );
            }
            Ok(())
        }
        Cmd::Tab { task, extra } => {
            let launch =
                lifecycle::create(&config, &task, &extra, true, true, false, &mut warnings)?;
            print_warnings(&warnings);
            launch_process(launch)
        }
        Cmd::External(args) => {
            let (task, extra) = external_args(&args)?;
            let launch =
                lifecycle::create(&config, &task, &extra, false, true, false, &mut warnings)?;
            print_warnings(&warnings);
            launch_process(launch)
        }
        Cmd::Herdr {
            json,
            no_focus,
            workspace,
            wait,
            task,
            task_name,
            extra,
        } => {
            let options = HerdrOptions {
                focus: !no_focus,
                workspace,
                wait_secs: wait.unwrap_or(0),
                task_id: task,
                task: task_name,
                extra,
            };
            match seat::herdr(&config, &options) {
                Ok(seat) => {
                    if json {
                        print_json(&seat)?;
                    }
                    Ok(())
                }
                Err(err) => herdr_fail(err),
            }
        }
        Cmd::Rex {
            json,
            no_focus,
            session,
            wait,
            task,
            task_name,
            extra,
        } => {
            let options = RexOptions {
                focus: !no_focus,
                session,
                wait_secs: wait.unwrap_or(0),
                task_id: task,
                task: task_name,
                extra,
            };
            let seat = rex::launch(&config, &options)?;
            if json {
                print_json(&seat)?;
            } else {
                println!("{}", seat.rex_block);
            }
            Ok(())
        }
        Cmd::Seat { json } => {
            let info = seat::seat(&config)?;
            if json {
                print_json(&info)
            } else if info.source == "rex" {
                println!(
                    "{}\t{}\t{}\t{}",
                    info.task, info.rex_block, info.agent_session, info.ready
                );
                Ok(())
            } else {
                println!(
                    "{}\t{}\t{}\t{}",
                    info.task, info.herdr_tab, info.herdr_pane, info.agent_status
                );
                Ok(())
            }
        }
        Cmd::Title { text } => {
            let text = text.join(" ");
            if let Some(message) = seat::title(&config, &text, &mut warnings)? {
                println!("{message}");
            }
            print_warnings(&warnings);
            Ok(())
        }
        Cmd::Ls {
            counts,
            board,
            tasks,
            json,
            refresh,
        } => {
            if tasks {
                if counts || board {
                    return Err(Error::usage(
                        "rookery ls: --tasks takes neither --counts nor --board",
                    ));
                }
                let board = Board::load(&config, refresh, true)?;
                if json {
                    print!(
                        "{}",
                        board.render_tasks_json(&config.base, &Thresholds::from_config(&config))
                    );
                } else {
                    print!("{}", board.render_tasks());
                }
                return Ok(());
            }
            let mode = if counts {
                0
            } else if board {
                1
            } else if json {
                2
            } else {
                3
            };
            if mode == 3 {
                let output = rookery_core::jj::run_in(None, &["workspace", "list"], true)?;
                if !output.status.success() {
                    let detail = String::from_utf8_lossy(&output.stderr);
                    return Err(Error::message(format!(
                        "rookery: cannot list jj workspaces: {}",
                        detail.trim()
                    )));
                }
                std::io::stdout()
                    .write_all(&output.stdout)
                    .map_err(|err| Error::message(format!("rookery: {err}")))?;
                println!();
            }
            let want_meta = mode == 2;
            let board = Board::load(&config, refresh, want_meta)?;
            match mode {
                0 => print!("{}", board.render_counts(config.wait_stale_days)),
                1 => print!("{}", board.render_board()),
                2 => print!("{}", board.render_json()),
                _ => print!(
                    "{}",
                    board.render_table(&config.trunk, config.wait_stale_days)
                ),
            }
            Ok(())
        }
        Cmd::Audit { json } => {
            let board = Board::load(&config, true, true)?;
            let thresholds = Thresholds::from_config(&config);
            let report = audit::audit(&board, now_secs(), &thresholds);
            if json {
                print_json(&report)?;
            } else {
                print!("{}", audit::render_text(&report));
            }
            Ok(())
        }
        Cmd::Why { task } => {
            let board = Board::load(&config, true, true)?;
            let gate = board.cleanup_explanation(&task, &config.base)?;
            println!(
                "rookery why {task}: {}",
                if gate.eligible {
                    "cleanup eligible"
                } else {
                    "cleanup blocked"
                }
            );
            for condition in &gate.conditions {
                println!(
                    "  {} {}",
                    if condition.ok { "PASS" } else { "FAIL" },
                    condition.label
                );
            }
            Ok(())
        }
        Cmd::Review { task } => {
            print!("{}", review::review(&config, &task)?);
            Ok(())
        }
        Cmd::Task { command } => run_task(&config, command),
        Cmd::Clean {
            apply,
            unmark,
            current,
            target,
        } => {
            if apply {
                if unmark || current || target.is_some() {
                    return Err(Error::usage(
                        "rookery clean: --apply takes no workspace or flag",
                    ));
                }
                let lines = lifecycle::clean_apply(&config, &mut warnings)?;
                print_lines(&lines);
                print_warnings(&warnings);
                return Ok(());
            }
            if current && target.is_some() {
                return Err(Error::usage("rookery clean: --current takes no workspace"));
            }
            let target = if current {
                None
            } else {
                Some(target.ok_or_else(|| Error::usage("rookery clean: a workspace is required"))?)
            };
            let message = lifecycle::clean_mark(&config, target.as_deref(), unmark, current)?;
            println!("{message}");
            print_warnings(&warnings);
            Ok(())
        }
        Cmd::Open { target } => {
            let message = seat::open(&config, &target)?;
            println!("{message}");
            Ok(())
        }
        Cmd::Wait { task, reason } => {
            let message = lifecycle::wait(&config, &task, &reason.join(" "))?;
            println!("{message}");
            Ok(())
        }
        Cmd::Go { task } => {
            let message = lifecycle::go(&config, &task)?;
            println!("{message}");
            Ok(())
        }
        Cmd::Done { force, task } => {
            let message = lifecycle::done(&config, &task, force, &mut warnings)?;
            println!("{message}");
            print_warnings(&warnings);
            Ok(())
        }
        Cmd::Rm { force, task } => {
            let message = lifecycle::rm(&config, &task, force, &mut warnings)?;
            println!("{message}");
            print_warnings(&warnings);
            Ok(())
        }
        Cmd::Gc => {
            let lines = lifecycle::gc(&config, true, &mut warnings)?;
            print_lines(&lines);
            print_warnings(&warnings);
            Ok(())
        }
        Cmd::Reap { dry_run, roots } => {
            let lines = lifecycle::reap(&config, dry_run, roots)?;
            print_lines(&lines);
            print_warnings(&warnings);
            Ok(())
        }
    }
}

fn run_task(config: &Config, command: TaskCmd) -> Result<()> {
    let store = Store::new(&config.base);
    match command {
        TaskCmd::Add {
            json,
            id,
            parent,
            notes,
            title,
        } => {
            let title = title.join(" ");
            let id = rookery_core::ops::task_add(
                config,
                &title,
                id.as_deref(),
                notes.as_deref().unwrap_or(""),
                parent.as_deref(),
            )?;
            if json {
                print_json(&TaskAddedJson {
                    id: &id,
                    parent: parent.as_deref(),
                })?;
            } else {
                println!("rookery: task '{id}' added ({title})");
            }
            Ok(())
        }
        TaskCmd::Parent {
            clear,
            child,
            parent,
        } => {
            let parent = match (clear, parent) {
                (true, None) => None,
                (false, Some(parent)) => Some(parent),
                (true, Some(_)) => {
                    return Err(Error::usage("rookery task parent: --clear takes no parent"));
                }
                (false, None) => {
                    return Err(Error::usage(
                        "rookery task parent: a parent is required (or --clear)",
                    ));
                }
            };
            let message = rookery_core::ops::task_parent(config, &child, parent.as_deref())?;
            println!("{message}");
            Ok(())
        }
        TaskCmd::Assign {
            move_workspace,
            task,
            workspace,
        } => {
            let message =
                rookery_core::ops::task_assign(config, &task, &workspace, move_workspace)?;
            println!("{message}");
            Ok(())
        }
        TaskCmd::List { json } => {
            let store = store.read()?;
            if json {
                for task in &store.tasks {
                    println!("{}", serde_json::to_string(task).unwrap_or_default());
                }
            } else {
                let mut printed: HashSet<&str> = HashSet::new();
                let roots: Vec<&Task> = store
                    .tasks
                    .iter()
                    .filter(|task| {
                        task.parent.as_deref().is_none_or(|parent| {
                            !store.tasks.iter().any(|entry| entry.id == parent)
                        })
                    })
                    .collect();
                for root in roots {
                    print_task(root, 0);
                    printed.insert(root.id.as_str());
                    for child in store
                        .tasks
                        .iter()
                        .filter(|task| task.parent.as_deref() == Some(root.id.as_str()))
                    {
                        print_task(child, 2);
                        printed.insert(child.id.as_str());
                    }
                }
                // A hand-edited deeper or cyclic link must not hide a task.
                for task in &store.tasks {
                    if printed.insert(task.id.as_str()) {
                        print_task(task, 0);
                    }
                }
            }
            Ok(())
        }
        TaskCmd::Lead { task, workspace } => {
            let message = rookery_core::ops::task_lead(config, &task, workspace.as_deref())?;
            println!("{message}");
            Ok(())
        }
        TaskCmd::Release { task } => {
            let message = rookery_core::ops::task_release(config, &task)?;
            println!("{message}");
            Ok(())
        }
        TaskCmd::Done { recursive, task } => {
            let lines = rookery_core::ops::task_done(config, &task, recursive)?;
            print_lines(&lines);
            Ok(())
        }
        TaskCmd::Note { task, text } => {
            let message = rookery_core::ops::task_note(config, &task, &text.join(" "))?;
            println!("{message}");
            Ok(())
        }
        TaskCmd::Fact {
            task,
            pr,
            pr_state,
            report,
            clear,
        } => {
            if clear && (pr.is_some() || report.is_some() || pr_state.is_some()) {
                return Err(Error::usage("rookery task fact: --clear takes no fact"));
            }
            let message = rookery_core::ops::task_fact(
                config,
                &task,
                pr.as_deref(),
                report.as_deref(),
                pr_state.as_deref(),
                clear,
            )?;
            println!("{message}");
            Ok(())
        }
        TaskCmd::Archive { task } => {
            store.archive(&task)?;
            println!("rookery: task '{task}' archived");
            Ok(())
        }
    }
}

fn external_args(args: &[String]) -> Result<(String, Vec<String>)> {
    let Some((task, rest)) = args.split_first() else {
        return Err(Error::usage("rookery: a task is required"));
    };
    if rest.is_empty() {
        return Ok((task.clone(), Vec::new()));
    }
    if rest[0] == "--" {
        return Ok((task.clone(), rest[1..].to_vec()));
    }
    Err(Error::usage(format!(
        "rookery: unexpected argument '{}'",
        rest[0]
    )))
}

fn launch_process(launch: Launch) -> Result<()> {
    if launch.zellij {
        if std::env::var_os("ZELLIJ_SESSION_NAME").is_none() {
            return Err(Error::message(
                "rookery: 'tab' must run inside a zellij session",
            ));
        }
        let mut command = Command::new("zellij");
        command
            .args([
                "action",
                "new-tab",
                "--name",
                &launch.name,
                "--cwd",
                &launch.dir.to_string_lossy(),
                "--",
                &launch.program,
            ])
            .args(&launch.args);
        let status = command
            .status()
            .map_err(|err| Error::message(format!("rookery: cannot run zellij: {err}")))?;
        if !status.success() {
            return Err(Error::message("rookery: zellij could not create the tab"));
        }
        return Ok(());
    }
    std::env::set_current_dir(&launch.dir).map_err(|err| {
        Error::message(format!(
            "rookery: cannot enter '{}': {err}",
            launch.dir.display()
        ))
    })?;
    let err = Command::new(&launch.program).args(&launch.args).exec();
    Err(Error::message(format!(
        "rookery: cannot run {}: {err}",
        launch.program
    )))
}

fn print_task(task: &Task, indent: usize) {
    println!(
        "  {:indent$}{:<24} {:<8} {} {}",
        "",
        task.id,
        task.status,
        task.workspaces.len(),
        task.title,
        indent = indent
    );
}

fn print_lines(lines: &[Line]) {
    for line in lines {
        if line.stderr {
            eprintln!("{}", line.text);
        } else {
            println!("{}", line.text);
        }
    }
}

#[derive(Serialize)]
struct CreateJson<'a> {
    workspace: &'a str,
    dir: String,
}

#[derive(Serialize)]
struct TaskAddedJson<'a> {
    id: &'a str,
    parent: Option<&'a str>,
}

fn print_warnings(warnings: &[String]) {
    for warning in warnings {
        eprintln!("{warning}");
    }
}

fn print_json<T: Serialize>(value: &T) -> Result<()> {
    match serde_json::to_string(value) {
        Ok(body) => {
            println!("{body}");
            Ok(())
        }
        Err(err) => Err(Error::message(format!(
            "rookery: cannot render JSON: {err}"
        ))),
    }
}

fn herdr_fail(err: Error) -> ! {
    if matches!(&err, Error::Invalid(_) | Error::Usage(_)) {
        eprintln!("{err}");
        std::process::exit(err.exit_code());
    }
    let text = err.to_string();
    let text = text.strip_prefix("rookery herdr: ").unwrap_or(&text);
    let message = format!("rookery herdr: {text}");
    if std::io::stdin().is_terminal() {
        eprintln!("{message}");
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
    } else {
        let dir = xdg_cache("rookery");
        let _ = std::fs::create_dir_all(&dir);
        let line = format!("{} {message}\n", now_secs());
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("seat.log"))
            .and_then(|mut file| file.write_all(line.as_bytes()));
    }
    std::process::exit(1);
}
