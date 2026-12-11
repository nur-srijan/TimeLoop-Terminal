use std::io::IsTerminal;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use epoch_cli::export::{export_steps, ExportFormat, ExportOptions};
use epoch_cli::model::{DiffSummary, FileChangeKind, Step, StepKind};
use epoch_cli::snapshot::FileDiff;
use epoch_cli::{EpochStore, Result};

#[derive(Parser)]
#[command(
    name = "epoch",
    version,
    about = "Command-scoped workspace time-travel, instant undo, and ephemeral branching"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Initialize .epoch/ in the current directory and capture baseline step #0
    Init,

    /// Execute a command, capturing before/after workspace snapshots and output
    #[command(visible_alias = "r")]
    Run {
        /// Optional tag label for this step
        #[arg(long)]
        tag: Option<String>,

        /// Run command through the system shell (sh -c / cmd /C)
        #[arg(long)]
        shell: bool,

        /// Disable automatic secret redaction in captured stdout/stderr
        #[arg(long)]
        no_redact: bool,

        /// Command and arguments to execute
        #[arg(
            required = true,
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "CMD"
        )]
        cmd: Vec<String>,
    },

    /// Record a manual workspace snapshot
    #[command(visible_alias = "chk")]
    Checkpoint {
        /// Optional note describing this checkpoint
        #[arg(short, long)]
        message: Option<String>,

        /// Optional tag label for this checkpoint
        #[arg(long)]
        tag: Option<String>,
    },

    /// Show active branch, HEAD, blob storage stats, and unrecorded workspace changes
    #[command(visible_alias = "s")]
    Status,

    /// Show step history
    #[command(visible_alias = "l")]
    Log {
        /// Show history for a specific branch
        #[arg(short, long)]
        branch: Option<String>,

        /// Show all recorded steps across all branches
        #[arg(short, long)]
        all: bool,

        /// Limit number of steps displayed
        #[arg(short = 'n', long)]
        limit: Option<usize>,

        /// Filter steps case-insensitively by command, note, tag, output, or changed path
        #[arg(long)]
        grep: Option<String>,
    },

    /// Inspect a step's metadata, output, and diff
    Show {
        /// Step reference (HEAD, HEAD~N, HEAD^, #N, N, branch, or tag)
        #[arg(value_name = "REF")]
        reference: String,

        /// Show command stdout/stderr only (omit diff)
        #[arg(long)]
        output: bool,

        /// Show unified diff only (omit stdout/stderr)
        #[arg(long)]
        diff: bool,
    },

    /// Show unified diff between snapshots or live workspace
    #[command(visible_alias = "d")]
    Diff {
        /// Source step reference (defaults to HEAD)
        from: Option<String>,

        /// Target step reference (defaults to live workspace)
        to: Option<String>,
    },

    /// Restore workspace to the state before HEAD and move HEAD back
    #[command(visible_alias = "u")]
    Undo {
        /// Preview changes without modifying workspace or HEAD
        #[arg(long)]
        dry_run: bool,

        /// Discard unrecorded workspace changes without creating a safety checkpoint
        #[arg(long)]
        force: bool,
    },

    /// Restore workspace to a target step (or pre-step state with --before)
    Rewind {
        /// Target step reference (HEAD, HEAD~N, HEAD^, #N, N, branch, or tag)
        #[arg(value_name = "REF")]
        reference: String,

        /// Restore the pre-execution snapshot of the target step
        #[arg(long)]
        before: bool,

        /// Preview changes without modifying workspace or HEAD
        #[arg(long)]
        dry_run: bool,

        /// Discard unrecorded workspace changes without creating a safety checkpoint
        #[arg(long)]
        force: bool,
    },

    /// List, create, or delete timeline branches
    Branch {
        /// Name of the branch to create (lists branches if omitted)
        name: Option<String>,

        /// Create branch at a specific step reference instead of HEAD
        #[arg(long = "at", value_name = "REF", requires = "name")]
        at: Option<String>,

        /// Switch to the newly created branch
        #[arg(short = 's', long, requires = "name")]
        switch: bool,

        /// Delete an inactive branch
        #[arg(
            short = 'd',
            long = "delete",
            value_name = "NAME",
            conflicts_with_all = ["name", "at", "switch"]
        )]
        delete: Option<String>,
    },

    /// Switch to another branch and restore its workspace files
    #[command(visible_alias = "co")]
    Checkout {
        /// Branch name to switch to
        branch: String,

        /// Preview changes without switching branch or modifying files
        #[arg(long)]
        dry_run: bool,

        /// Discard unrecorded workspace changes without creating a safety checkpoint
        #[arg(long)]
        force: bool,
    },

    /// Export branch history as Markdown, shell script, or JSON
    Export {
        /// Output format: md, sh, or json
        #[arg(short, long, default_value = "md", value_name = "FORMAT")]
        format: ExportFormat,

        /// Branch to export (defaults to active branch)
        #[arg(short, long)]
        branch: Option<String>,

        /// Include only successful run commands (exit code 0)
        #[arg(long)]
        only_ok: bool,

        /// Write output to a file instead of stdout
        #[arg(short = 'o', long = "output", value_name = "FILE")]
        output: Option<PathBuf>,
    },

    /// Launch the interactive terminal UI
    Ui,

    /// Prune unreferenced object blobs from .epoch/objects
    Gc,
}

#[derive(Clone, Copy)]
struct Palette {
    enabled: bool,
}

impl Palette {
    fn stdout() -> Self {
        Self {
            enabled: std::io::stdout().is_terminal() && !no_color_set(),
        }
    }

    fn stderr() -> Self {
        Self {
            enabled: std::io::stderr().is_terminal() && !no_color_set(),
        }
    }

    fn paint(&self, code: &str, text: &str) -> String {
        if self.enabled {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    fn bold(&self, text: &str) -> String {
        self.paint("1", text)
    }

    fn dim(&self, text: &str) -> String {
        self.paint("2", text)
    }

    fn red(&self, text: &str) -> String {
        self.paint("31", text)
    }

    fn green(&self, text: &str) -> String {
        self.paint("32", text)
    }

    fn yellow(&self, text: &str) -> String {
        self.paint("33", text)
    }

    fn blue(&self, text: &str) -> String {
        self.paint("34", text)
    }

    fn magenta(&self, text: &str) -> String {
        self.paint("35", text)
    }

    fn cyan(&self, text: &str) -> String {
        self.paint("36", text)
    }
}

fn no_color_set() -> bool {
    match std::env::var_os("NO_COLOR") {
        Some(v) => !v.is_empty(),
        None => false,
    }
}

fn main() {
    let cli = Cli::parse();
    match dispatch(cli.command) {
        Ok(exit_code) => {
            if exit_code != 0 {
                std::process::exit(exit_code);
            }
        }
        Err(err) => {
            let err_pal = Palette::stderr();
            eprintln!("{} {}", err_pal.red("error:"), err);
            std::process::exit(1);
        }
    }
}

fn dispatch(command: Commands) -> Result<i32> {
    let cwd = std::env::current_dir()?;
    let pal = Palette::stdout();

    match command {
        Commands::Init => {
            let (store, step0) = EpochStore::init(&cwd)?;
            println!(
                "{} Initialized Epoch in {}",
                pal.green("✓"),
                pal.bold(&store.epoch_dir().display().to_string())
            );
            println!(
                "  Baseline step {} on branch {} (snapshot {})",
                pal.cyan(&format!("#{}", step0.id)),
                pal.bold(&step0.branch),
                pal.dim(&step0.post_snapshot)
            );
            Ok(0)
        }

        Commands::Run {
            tag,
            shell,
            no_redact,
            cmd,
        } => {
            let (mut store, created) = EpochStore::open_or_init(&cwd)?;
            let step = store.run_command(cmd, shell, &cwd, tag, no_redact)?;
            let exit_code = step.exit_code.unwrap_or(0);
            let err_pal = Palette::stderr();

            let badge = if exit_code == 0 {
                err_pal.green("ok")
            } else {
                err_pal.red(&format!("exit {exit_code}"))
            };
            let tag_part = step
                .tag
                .as_deref()
                .filter(|t| !t.is_empty())
                .map(|t| format!(" {}", err_pal.magenta(&format!("[{t}]"))))
                .unwrap_or_default();
            let init_part = if created {
                " (initialized .epoch/)"
            } else {
                ""
            };

            eprintln!(
                "{} {} {}{} ({}) {}",
                err_pal.dim("[epoch]"),
                err_pal.cyan(&format!("#{}", step.id)),
                badge,
                tag_part,
                format_duration(step.duration_ms),
                format_diff_counts(&step.diff, &err_pal)
            );
            if !init_part.is_empty() {
                eprintln!(
                    "{} {}",
                    err_pal.dim("[epoch]"),
                    err_pal.dim(init_part.trim())
                );
            }

            Ok(exit_code)
        }

        Commands::Checkpoint { message, tag } => {
            let mut store = EpochStore::open(&cwd)?;
            let step = store.checkpoint(message, tag, StepKind::Checkpoint)?;
            let tag_part = step
                .tag
                .as_deref()
                .filter(|t| !t.is_empty())
                .map(|t| format!(" {}", pal.magenta(&format!("[{t}]"))))
                .unwrap_or_default();
            let note_part = step
                .note
                .as_deref()
                .filter(|n| !n.is_empty())
                .map(|n| format!(" — {n}"))
                .unwrap_or_default();

            println!(
                "{} Recorded checkpoint {} on {}{}{} ({})",
                pal.green("✓"),
                pal.cyan(&format!("#{}", step.id)),
                pal.bold(&step.branch),
                tag_part,
                note_part,
                format_diff_counts(&step.diff, &pal)
            );
            Ok(0)
        }

        Commands::Status => {
            let store = EpochStore::open(&cwd)?;
            let status = store.status()?;
            let head_str = status
                .head_step
                .map(|id| format!("#{id}"))
                .unwrap_or_else(|| "(none)".to_string());

            println!("{} {}", pal.bold("Workspace:"), status.root.display());
            println!(
                "{} {}  {} {}",
                pal.bold("Branch:"),
                pal.cyan(&status.active_branch),
                pal.bold("HEAD:"),
                pal.bold(&head_str)
            );
            println!(
                "{} {} steps, {} branches, {} blobs ({})",
                pal.bold("Store:"),
                status.total_steps,
                status.branch_count,
                status.blob_count,
                format_bytes(status.blob_bytes)
            );

            if status.dirty_diff.is_empty() {
                println!(
                    "{} {}",
                    pal.bold("Changes:"),
                    pal.green("clean (no unrecorded changes)")
                );
            } else {
                println!(
                    "{} {}",
                    pal.bold("Changes:"),
                    format_diff_counts(&status.dirty_diff, &pal)
                );
                print_diff_changes(&status.dirty_diff, &pal);
            }
            Ok(0)
        }

        Commands::Log {
            branch,
            all,
            limit,
            grep,
        } => {
            let store = EpochStore::open(&cwd)?;
            let state = store.state()?;
            let active_head = state.branches.get(&state.active_branch).copied().flatten();
            let steps = store.log(branch.as_deref(), all, limit, grep.as_deref())?;

            if steps.is_empty() {
                println!("{}", pal.dim("No matching steps."));
                return Ok(0);
            }

            for step in &steps {
                let is_head = active_head == Some(step.id);
                let head_marker = if is_head {
                    pal.cyan("*")
                } else {
                    " ".to_string()
                };
                let id_str = pal.bold(&format!("#{:<3}", step.id));
                let badge = format_step_badge(step, &pal);
                let dur = pal.dim(&format!("{:>6}", format_duration(step.duration_ms)));
                let diff_str = format_diff_counts(&step.diff, &pal);
                let tag_str = step
                    .tag
                    .as_deref()
                    .filter(|t| !t.is_empty())
                    .map(|t| format!(" {}", pal.magenta(&format!("[{t}]"))))
                    .unwrap_or_default();
                let branch_str = if all {
                    format!(" {}", pal.dim(&format!("({})", step.branch)))
                } else {
                    String::new()
                };
                let subject = step_subject(step);
                let ts = pal.dim(&step.created_at.format("%Y-%m-%d %H:%M:%S").to_string());

                println!(
                    "{head_marker} {id_str} {badge} {dur}  {diff_str}  {ts}{branch_str}{tag_str}  {subject}"
                );
            }
            Ok(0)
        }

        Commands::Show {
            reference,
            output,
            diff,
        } => {
            let store = EpochStore::open(&cwd)?;
            let step_id = store.resolve_ref(&reference)?;
            let step = store.load_step(step_id)?;

            let show_output = output || !diff;
            let show_diff = diff || !output;

            print_step_metadata(&step, &pal);

            if show_output {
                if !step.stdout.is_empty() {
                    println!();
                    let label = if step.stdout_truncated {
                        "stdout (truncated)"
                    } else {
                        "stdout"
                    };
                    println!("{}", pal.bold(label));
                    print!("{}", step.stdout);
                    if !step.stdout.ends_with('\n') {
                        println!();
                    }
                }
                if !step.stderr.is_empty() {
                    println!();
                    let label = if step.stderr_truncated {
                        "stderr (truncated)"
                    } else {
                        "stderr"
                    };
                    println!("{}", pal.red(label));
                    print!("{}", step.stderr);
                    if !step.stderr.ends_with('\n') {
                        println!();
                    }
                }
                if step.stdout.is_empty() && step.stderr.is_empty() && output && !diff {
                    println!("\n{}", pal.dim("(no stdout/stderr output)"));
                }
            }

            if show_diff {
                let file_diffs = store.unified_diff_for_step(step_id, None)?;
                println!();
                if file_diffs.is_empty() {
                    println!("{}", pal.dim("No file changes in this step."));
                } else {
                    print_unified_diffs(&file_diffs, &pal);
                }
            }

            Ok(0)
        }

        Commands::Diff { from, to } => {
            let store = EpochStore::open(&cwd)?;
            let (summary, file_diffs) = store.diff_refs(from.as_deref(), to.as_deref())?;

            if summary.is_empty() && file_diffs.is_empty() {
                println!("{}", pal.dim("No differences."));
                return Ok(0);
            }

            println!(
                "{} {}",
                pal.bold("Diff:"),
                format_diff_counts(&summary, &pal)
            );
            println!();
            print_unified_diffs(&file_diffs, &pal);
            Ok(0)
        }

        Commands::Undo { dry_run, force } => {
            let mut store = EpochStore::open(&cwd)?;
            let outcome = store.undo(dry_run, force)?;

            if outcome.dry_run {
                println!(
                    "{} Would undo step {} -> HEAD {}",
                    pal.yellow("[dry-run]"),
                    pal.cyan(&format!("#{}", outcome.undone_step_id)),
                    format_opt_step(outcome.new_head_step_id)
                );
            } else {
                println!(
                    "{} Undid step {} (HEAD is now {})",
                    pal.green("✓"),
                    pal.cyan(&format!("#{}", outcome.undone_step_id)),
                    pal.bold(&format_opt_step(outcome.new_head_step_id))
                );
            }

            if let Some(cp_id) = outcome.safety_checkpoint_id {
                println!(
                    "{} Saved dirty workspace as safety checkpoint {} (recover with: epoch rewind #{})",
                    pal.yellow("!"),
                    pal.cyan(&format!("#{cp_id}")),
                    cp_id
                );
            }

            if outcome.applied_diff.is_empty() {
                println!("  No workspace file changes.");
            } else {
                println!(
                    "  Files: {}",
                    format_diff_counts(&outcome.applied_diff, &pal)
                );
                print_diff_changes(&outcome.applied_diff, &pal);
            }
            Ok(0)
        }

        Commands::Rewind {
            reference,
            before,
            dry_run,
            force,
        } => {
            let mut store = EpochStore::open(&cwd)?;
            let outcome = store.rewind(&reference, before, dry_run, force)?;
            let mode_note = if before { " (pre-step state)" } else { "" };

            if outcome.dry_run {
                println!(
                    "{} Would rewind to step {}{} [{}]",
                    pal.yellow("[dry-run]"),
                    pal.cyan(&format!("#{}", outcome.target_step_id)),
                    mode_note,
                    pal.dim(&outcome.target_snapshot_id)
                );
            } else {
                println!(
                    "{} Rewound to step {}{}",
                    pal.green("✓"),
                    pal.cyan(&format!("#{}", outcome.target_step_id)),
                    mode_note
                );
            }

            if let Some(cp_id) = outcome.safety_checkpoint_id {
                println!(
                    "{} Saved dirty workspace as safety checkpoint {} (recover with: epoch rewind #{})",
                    pal.yellow("!"),
                    pal.cyan(&format!("#{cp_id}")),
                    cp_id
                );
            }

            if outcome.applied_diff.is_empty() {
                println!("  No workspace file changes.");
            } else {
                println!(
                    "  Files: {}",
                    format_diff_counts(&outcome.applied_diff, &pal)
                );
                print_diff_changes(&outcome.applied_diff, &pal);
            }
            Ok(0)
        }

        Commands::Branch {
            name,
            at,
            switch,
            delete,
        } => {
            let mut store = EpochStore::open(&cwd)?;
            if let Some(del_name) = delete {
                store.delete_branch(&del_name)?;
                println!("{} Deleted branch {}", pal.green("✓"), pal.bold(&del_name));
                return Ok(0);
            }

            if let Some(branch_name) = name {
                let head = store.create_branch(&branch_name, at.as_deref(), switch)?;
                let action = if switch {
                    "Created and switched to branch"
                } else {
                    "Created branch"
                };
                println!(
                    "{} {} {} at {}",
                    pal.green("✓"),
                    action,
                    pal.cyan(&branch_name),
                    pal.bold(&format_opt_step(head))
                );
                return Ok(0);
            }

            let branches = store.list_branches()?;
            for (b_name, head, active) in branches {
                let marker = if active {
                    pal.green("*")
                } else {
                    " ".to_string()
                };
                let label = if active { pal.cyan(&b_name) } else { b_name };
                println!("{marker} {label:<20} {}", pal.dim(&format_opt_step(head)));
            }
            Ok(0)
        }

        Commands::Checkout {
            branch,
            dry_run,
            force,
        } => {
            let mut store = EpochStore::open(&cwd)?;
            let outcome = store.checkout(&branch, dry_run, force)?;

            if outcome.dry_run {
                println!(
                    "{} Would switch to branch {} at step {}",
                    pal.yellow("[dry-run]"),
                    pal.cyan(&branch),
                    pal.bold(&format!("#{}", outcome.target_step_id))
                );
            } else {
                println!(
                    "{} Switched to branch {} (HEAD {})",
                    pal.green("✓"),
                    pal.cyan(&branch),
                    pal.bold(&format!("#{}", outcome.target_step_id))
                );
            }

            if let Some(cp_id) = outcome.safety_checkpoint_id {
                println!(
                    "{} Saved dirty workspace as safety checkpoint {} (recover with: epoch rewind #{})",
                    pal.yellow("!"),
                    pal.cyan(&format!("#{cp_id}")),
                    cp_id
                );
            }

            if outcome.applied_diff.is_empty() {
                println!("  No workspace file changes.");
            } else {
                println!(
                    "  Files: {}",
                    format_diff_counts(&outcome.applied_diff, &pal)
                );
                print_diff_changes(&outcome.applied_diff, &pal);
            }
            Ok(0)
        }

        Commands::Export {
            format,
            branch,
            only_ok,
            output,
        } => {
            let store = EpochStore::open(&cwd)?;
            let state = store.state()?;
            let branch_name = branch.unwrap_or(state.active_branch);
            let steps = store.branch_history(Some(&branch_name))?;
            let rendered = export_steps(
                &steps,
                &ExportOptions {
                    format,
                    branch: branch_name.clone(),
                    only_ok,
                },
            )?;

            if let Some(out_path) = output {
                if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent)?;
                }
                let mut payload = rendered;
                if !payload.ends_with('\n') {
                    payload.push('\n');
                }
                std::fs::write(&out_path, payload.as_bytes())?;
                println!(
                    "{} Exported branch {} ({}) to {}",
                    pal.green("✓"),
                    pal.cyan(&branch_name),
                    format,
                    out_path.display()
                );
            } else {
                print!("{rendered}");
                if !rendered.ends_with('\n') {
                    println!();
                }
            }
            Ok(0)
        }

        Commands::Ui => {
            let mut store = EpochStore::open(&cwd)?;
            epoch_cli::tui::run_tui(&mut store)?;
            Ok(0)
        }

        Commands::Gc => {
            let store = EpochStore::open(&cwd)?;
            let outcome = store.gc()?;
            println!(
                "{} GC complete: pruned {} of {} blob(s), freed {}; {} blob(s) remaining ({})",
                pal.green("✓"),
                pal.bold(&outcome.deleted_blobs.to_string()),
                outcome.total_blobs_before,
                pal.cyan(&format_bytes(outcome.bytes_freed)),
                outcome.remaining_blobs,
                format_bytes(outcome.remaining_bytes)
            );
            Ok(0)
        }
    }
}

fn step_subject(step: &Step) -> String {
    if let Some(ref cmd) = step.command {
        return cmd.clone();
    }
    if let Some(ref note) = step.note {
        return note.clone();
    }
    step.kind.to_string()
}

fn format_step_badge(step: &Step, pal: &Palette) -> String {
    match step.kind {
        StepKind::Init => pal.cyan(&format!("{:<7}", "INIT")),
        StepKind::Checkpoint => pal.blue(&format!("{:<7}", "CHK")),
        StepKind::SafetyCheckpoint => pal.magenta(&format!("{:<7}", "SAFE")),
        StepKind::Run => match step.exit_code {
            Some(0) => pal.green(&format!("{:<7}", "OK")),
            Some(code) => pal.red(&format!("{:<7}", format!("ERR {code}"))),
            None => pal.dim(&format!("{:<7}", "RUN")),
        },
    }
}

fn format_diff_counts(diff: &DiffSummary, pal: &Palette) -> String {
    format!(
        "{} {} {}",
        pal.green(&format!("+{}", diff.added)),
        pal.yellow(&format!("~{}", diff.modified)),
        pal.red(&format!("-{}", diff.deleted))
    )
}

fn print_diff_changes(diff: &DiffSummary, pal: &Palette) {
    for change in &diff.changes {
        let marker = match change.kind {
            FileChangeKind::Added => pal.green("+"),
            FileChangeKind::Modified => pal.yellow("~"),
            FileChangeKind::Deleted => pal.red("-"),
        };
        let bin = if change.binary {
            format!(" {}", pal.dim("(binary)"))
        } else {
            String::new()
        };
        println!("  {marker} {}{bin}", change.path);
    }
}

fn print_step_metadata(step: &Step, pal: &Palette) {
    println!(
        "{} {}  {} {}  {} {}",
        pal.bold("Step:"),
        pal.cyan(&format!("#{}", step.id)),
        pal.bold("Branch:"),
        pal.cyan(&step.branch),
        pal.bold("Kind:"),
        step.kind
    );
    if let Some(ref cmd) = step.command {
        println!("{} {}", pal.bold("Command:"), cmd);
    }
    if let Some(ref note) = step.note {
        println!("{} {}", pal.bold("Note:"), note);
    }
    if let Some(ref tag) = step.tag {
        println!("{} {}", pal.bold("Tag:"), pal.magenta(tag));
    }
    let exit_str = step
        .exit_code
        .map(|c| {
            if c == 0 {
                pal.green("0")
            } else {
                pal.red(&c.to_string())
            }
        })
        .unwrap_or_else(|| pal.dim("N/A"));
    println!(
        "{} {}  {} {}  {} {}",
        pal.bold("Exit:"),
        exit_str,
        pal.bold("Duration:"),
        format_duration(step.duration_ms),
        pal.bold("Diff:"),
        format_diff_counts(&step.diff, pal)
    );
    println!(
        "{} {}  {} {}",
        pal.bold("Time:"),
        step.created_at.to_rfc3339(),
        pal.bold("Cwd:"),
        step.cwd
    );
}

fn print_unified_diffs(file_diffs: &[FileDiff], pal: &Palette) {
    for (idx, file_diff) in file_diffs.iter().enumerate() {
        if idx > 0 {
            println!();
        }
        let kind_badge = match file_diff.kind {
            FileChangeKind::Added => pal.green("added"),
            FileChangeKind::Modified => pal.yellow("modified"),
            FileChangeKind::Deleted => pal.red("deleted"),
        };
        println!(
            "{} {} ({})",
            pal.bold("file:"),
            pal.bold(&file_diff.path),
            kind_badge
        );

        if file_diff.binary {
            println!("{}", pal.yellow(file_diff.unified.trim_end()));
            continue;
        }

        for line in file_diff.unified.lines() {
            if line.starts_with("--- ") || line.starts_with("+++ ") {
                println!("{}", pal.bold(line));
            } else if line.starts_with("@@") {
                println!("{}", pal.cyan(line));
            } else if line.starts_with('+') {
                println!("{}", pal.green(line));
            } else if line.starts_with('-') {
                println!("{}", pal.red(line));
            } else {
                println!("{line}");
            }
        }
    }
}

fn format_opt_step(id: Option<u64>) -> String {
    id.map(|n| format!("#{n}"))
        .unwrap_or_else(|| "(none)".to_string())
}

fn format_duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.2}s", ms as f64 / 1000.0)
    } else {
        let mins = ms / 60_000;
        let secs = (ms % 60_000) as f64 / 1000.0;
        format!("{mins}m{secs:.1}s")
    }
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MIB {
        format!("{:.1} KiB", b / KIB)
    } else if b < GIB {
        format!("{:.1} MiB", b / MIB)
    } else {
        format!("{:.2} GiB", b / GIB)
    }
}
