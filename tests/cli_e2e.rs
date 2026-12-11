use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn epoch(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_epoch"))
        .current_dir(cwd)
        .env("NO_COLOR", "1")
        .args(args)
        .output()
        .expect("failed to execute epoch binary")
}

fn stdout_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn init_run_status_log_show_diff_and_exit_code_propagation() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::write(root.join("app.txt"), "v0\n").unwrap();

    // 1. epoch init
    let init_out = epoch(root, &["init"]);
    assert!(
        init_out.status.success(),
        "init failed: {}",
        stderr_str(&init_out)
    );
    let init_stdout = stdout_str(&init_out);
    assert!(init_stdout.contains("#0"));
    assert!(init_stdout.contains("main"));
    assert!(root.join(".epoch/state.json").is_file());

    // 2. epoch run with `--` and hyphenated args
    let ls_out = epoch(root, &["run", "--tag", "list", "--", "ls", "-la"]);
    assert!(ls_out.status.success(), "run ls -la failed");
    assert!(stdout_str(&ls_out).contains("app.txt"));

    // 3. epoch run passing `-- --nocapture` to child command
    let passthrough_out = epoch(root, &["run", "echo", "cargo-arg", "--", "--nocapture"]);
    assert!(passthrough_out.status.success());
    assert_eq!(
        stdout_str(&passthrough_out).trim(),
        "cargo-arg -- --nocapture"
    );

    // 4. epoch run --shell modifying workspace (exit 0)
    let mod_out = epoch(
        root,
        &[
            "run",
            "--shell",
            "--tag",
            "build-v1",
            "--",
            "echo v1 > app.txt && echo added > new.txt",
        ],
    );
    assert!(mod_out.status.success());
    assert!(stderr_str(&mod_out).contains("#3"));
    assert!(stderr_str(&mod_out).contains("ok"));

    // 5. Non-zero exit code propagation without duplicate `error:` noise
    let fail_out = epoch(
        root,
        &[
            "run",
            "--shell",
            "--",
            "echo failing-stderr 1>&2 && exit 42",
        ],
    );
    assert_eq!(fail_out.status.code(), Some(42));
    let fail_stderr = stderr_str(&fail_out);
    assert!(fail_stderr.contains("failing-stderr"));
    assert!(fail_stderr.contains("exit 42"));
    assert!(!fail_stderr.contains("error:"));

    // 6. Unrecorded live change visible in `status` and `diff`
    fs::write(root.join("app.txt"), "v1-dirty\n").unwrap();
    fs::write(root.join("untracked.txt"), "extra\n").unwrap();

    let status_out = epoch(root, &["status"]);
    assert!(status_out.status.success());
    let status_text = stdout_str(&status_out);
    assert!(status_text.contains("main"));
    assert!(status_text.contains("#4"));
    assert!(status_text.contains("app.txt"));
    assert!(status_text.contains("untracked.txt"));

    // `diff` (HEAD vs live)
    let diff_live = epoch(root, &["diff"]);
    assert!(diff_live.status.success());
    let diff_live_text = stdout_str(&diff_live);
    assert!(diff_live_text.contains("-v1"));
    assert!(diff_live_text.contains("+v1-dirty"));
    assert!(diff_live_text.contains("+extra"));

    // `diff <from> <to>` (#0 vs #3)
    let diff_steps = epoch(root, &["diff", "#0", "#3"]);
    assert!(diff_steps.status.success());
    let diff_steps_text = stdout_str(&diff_steps);
    assert!(diff_steps_text.contains("-v0"));
    assert!(diff_steps_text.contains("+v1"));
    assert!(diff_steps_text.contains("new.txt"));

    // `log` with --limit and --grep
    let log_all = epoch(root, &["log"]);
    assert!(log_all.status.success());
    let log_text = stdout_str(&log_all);
    assert!(log_text.contains("#4"));
    assert!(log_text.contains("ERR 42"));
    assert!(log_text.contains("[build-v1]"));

    let log_grep = epoch(root, &["log", "--grep", "build-v1", "--limit", "1"]);
    assert!(log_grep.status.success());
    let grep_text = stdout_str(&log_grep);
    assert!(grep_text.contains("#3"));
    assert!(!grep_text.contains("#4"));

    // `show` with default, --output, and --diff
    let show_both = epoch(root, &["show", "#4"]);
    assert!(show_both.status.success());
    assert!(stdout_str(&show_both).contains("failing-stderr"));

    let show_out_only = epoch(root, &["show", "build-v1", "--output"]);
    assert!(show_out_only.status.success());
    let out_only_text = stdout_str(&show_out_only);
    assert!(out_only_text.contains("#3"));
    assert!(!out_only_text.contains("@@"));

    let show_diff_only = epoch(root, &["show", "build-v1", "--diff"]);
    assert!(show_diff_only.status.success());
    let diff_only_text = stdout_str(&show_diff_only);
    assert!(diff_only_text.contains("+v1"));
    assert!(diff_only_text.contains("new.txt"));
}

#[test]
fn undo_dirty_workspace_creates_safety_checkpoint_and_recovers_via_rewind() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::write(root.join("note.txt"), "initial\n").unwrap();

    assert!(epoch(root, &["init"]).status.success());

    let run1 = epoch(
        root,
        &[
            "run",
            "--shell",
            "--",
            "echo step1 > note.txt && echo tmp > created.txt",
        ],
    );
    assert!(run1.status.success());

    // Dirty the workspace before undoing
    fs::write(root.join("note.txt"), "precious dirty edit\n").unwrap();
    fs::write(root.join("scratch.txt"), "do not lose me\n").unwrap();

    let undo_out = epoch(root, &["undo"]);
    assert!(
        undo_out.status.success(),
        "undo failed: {}",
        stderr_str(&undo_out)
    );
    let undo_text = stdout_str(&undo_out);
    assert!(undo_text.contains("safety checkpoint"));

    // Workspace should be back at step #0
    assert_eq!(
        fs::read_to_string(root.join("note.txt")).unwrap(),
        "initial\n"
    );
    assert!(!root.join("created.txt").exists());
    assert!(!root.join("scratch.txt").exists());

    // Find the safety checkpoint in `log --all`
    let log_all = epoch(root, &["log", "--all"]);
    assert!(log_all.status.success());
    let log_text = stdout_str(&log_all);
    assert!(log_text.contains("SAFE"));

    let safe_id = log_text
        .lines()
        .find(|line| line.contains("SAFE"))
        .and_then(|line| {
            line.split_whitespace()
                .find(|tok| tok.starts_with('#'))
                .map(str::to_string)
        })
        .expect("safety checkpoint step id in log --all");

    // Recover dirty edits via `rewind <safety_id>`
    let recover = epoch(root, &["rewind", &safe_id, "--force"]);
    assert!(
        recover.status.success(),
        "recover failed: {}",
        stderr_str(&recover)
    );
    assert_eq!(
        fs::read_to_string(root.join("note.txt")).unwrap(),
        "precious dirty edit\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("scratch.txt")).unwrap(),
        "do not lose me\n"
    );
}

#[test]
fn branch_and_checkout_diverge_and_switch_cleanly() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::write(root.join("shared.txt"), "base\n").unwrap();

    assert!(epoch(root, &["init"]).status.success());
    assert!(epoch(
        root,
        &["checkpoint", "-m", "base checkpoint", "--tag", "base"]
    )
    .status
    .success());

    // Create branch `feature` and switch to it
    let br_create = epoch(root, &["branch", "feature", "--switch"]);
    assert!(br_create.status.success());

    let feat_run = epoch(
        root,
        &[
            "run",
            "--shell",
            "--",
            "echo feature > shared.txt && echo f > feat.txt",
        ],
    );
    assert!(feat_run.status.success());
    assert!(root.join("feat.txt").exists());

    // Switch back to `main`
    let co_main = epoch(root, &["checkout", "main"]);
    assert!(co_main.status.success());
    assert!(!root.join("feat.txt").exists());
    assert_eq!(
        fs::read_to_string(root.join("shared.txt")).unwrap(),
        "base\n"
    );

    // Advance `main` independently
    let main_run = epoch(
        root,
        &[
            "run",
            "--shell",
            "--",
            "echo main > shared.txt && echo m > main.txt",
        ],
    );
    assert!(main_run.status.success());
    assert!(root.join("main.txt").exists());

    // Switch back to `feature`
    let co_feat = epoch(root, &["checkout", "feature"]);
    assert!(co_feat.status.success());
    assert!(root.join("feat.txt").exists());
    assert!(!root.join("main.txt").exists());
    assert_eq!(
        fs::read_to_string(root.join("shared.txt")).unwrap(),
        "feature\n"
    );

    // Branch listing and deleting inactive branch
    let br_list = epoch(root, &["branch"]);
    assert!(br_list.status.success());
    let br_list_text = stdout_str(&br_list);
    assert!(br_list_text.contains("* feature"));
    assert!(br_list_text.contains("main"));

    let del_main = epoch(root, &["branch", "--delete", "main"]);
    assert!(del_main.status.success());
}

#[test]
fn rewind_before_and_dry_run() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::write(root.join("file.txt"), "zero\n").unwrap();

    assert!(epoch(root, &["init"]).status.success());
    assert!(epoch(
        root,
        &[
            "run",
            "--shell",
            "--",
            "echo one > file.txt && echo a > a.txt"
        ]
    )
    .status
    .success());
    assert!(epoch(
        root,
        &[
            "run",
            "--shell",
            "--",
            "echo two > file.txt && echo b > b.txt"
        ]
    )
    .status
    .success());

    // Dry run before #2 must not modify files or HEAD
    let dry = epoch(root, &["rewind", "#2", "--before", "--dry-run"]);
    assert!(dry.status.success());
    assert!(stdout_str(&dry).contains("[dry-run]"));
    assert_eq!(fs::read_to_string(root.join("file.txt")).unwrap(), "two\n");
    assert!(root.join("b.txt").exists());

    // Real rewind --before #2 restores pre-snapshot of #2 (state after #1)
    let real = epoch(root, &["rewind", "#2", "--before"]);
    assert!(real.status.success());
    assert_eq!(fs::read_to_string(root.join("file.txt")).unwrap(), "one\n");
    assert!(root.join("a.txt").exists());
    assert!(!root.join("b.txt").exists());

    let status = epoch(root, &["status"]);
    assert!(stdout_str(&status).contains("HEAD: #1"));
}

#[test]
fn export_formats_md_sh_json_with_only_ok() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();

    assert!(epoch(root, &["init"]).status.success());
    assert!(epoch(
        root,
        &["run", "--shell", "--tag", "ok-step", "--", "echo good"]
    )
    .status
    .success());
    let fail = epoch(root, &["run", "--shell", "--", "echo bad && exit 3"]);
    assert_eq!(fail.status.code(), Some(3));

    // Markdown to stdout
    let md_out = epoch(root, &["export", "--format", "md", "--only-ok"]);
    assert!(md_out.status.success());
    let md_text = stdout_str(&md_out);
    assert!(md_text.contains("# Epoch Runbook"));
    assert!(md_text.contains("echo good"));
    assert!(!md_text.contains("echo bad"));

    // Bash to file via -o
    let sh_path = root.join("out/runbook.sh");
    let sh_out = epoch(
        root,
        &[
            "export",
            "--format",
            "sh",
            "--only-ok",
            "-o",
            sh_path.to_str().unwrap(),
        ],
    );
    assert!(sh_out.status.success());
    let sh_text = fs::read_to_string(&sh_path).unwrap();
    assert!(sh_text.starts_with("#!/usr/bin/env bash"));
    assert!(sh_text.contains("echo good"));
    assert!(!sh_text.contains("echo bad"));

    // JSON to stdout
    let json_out = epoch(root, &["export", "--format", "json"]);
    assert!(json_out.status.success());
    let parsed: serde_json::Value = serde_json::from_str(&stdout_str(&json_out)).unwrap();
    let arr = parsed.as_array().expect("json array");
    assert_eq!(arr.len(), 3);
}

#[test]
fn gc_prunes_unreferenced_blobs() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::write(root.join("tracked.txt"), "keep me\n").unwrap();

    assert!(epoch(root, &["init"]).status.success());

    // Create an unreferenced blob directly in .epoch/objects
    let orphan_dir = root.join(".epoch/objects/de");
    fs::create_dir_all(&orphan_dir).unwrap();
    let orphan_blob =
        orphan_dir.join("adbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefde");
    fs::write(&orphan_blob, b"unreferenced-payload").unwrap();

    let gc_out = epoch(root, &["gc"]);
    assert!(
        gc_out.status.success(),
        "gc failed: {}",
        stderr_str(&gc_out)
    );
    let gc_text = stdout_str(&gc_out);
    assert!(gc_text.contains("pruned 1 "));
    assert!(gc_text.contains("20 B"));
    assert!(!orphan_blob.exists());
}

#[test]
fn run_auto_inits_redacts_and_handles_edge_flags() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::write(root.join("doc.txt"), "base\n").unwrap();

    // `status` before init fails cleanly with exit 1
    let uninit = epoch(root, &["status"]);
    assert_eq!(uninit.status.code(), Some(1));
    assert!(stderr_str(&uninit).contains("epoch init"));

    // `run` without prior `init` auto-initializes .epoch/
    let secret_cmd =
        "printf 'token=%s%s\\n' ghp_ 1234567890abcdef1234567890abcdef1234 && echo v1 > doc.txt";
    let auto_run = epoch(root, &["run", "--shell", "--", secret_cmd]);
    assert!(auto_run.status.success());
    assert!(root.join(".epoch/state.json").is_file());
    assert!(stderr_str(&auto_run).contains("initialized .epoch/"));

    // Default redaction hides the GitHub token in `show #1`
    let show_redacted = epoch(root, &["show", "#1", "--output"]);
    assert!(show_redacted.status.success());
    let redacted_text = stdout_str(&show_redacted);
    assert!(!redacted_text.contains("ghp_1234567890abcdef"));
    assert!(redacted_text.contains("token=[REDACTED]"));

    // `--no-redact` preserves the token in stored output
    let no_redact = epoch(
        root,
        &[
            "run",
            "--shell",
            "--no-redact",
            "--",
            "printf 'token=%s%s\\n' ghp_ 1234567890abcdef1234567890abcdef1234 && echo v2 > doc.txt",
        ],
    );
    assert!(no_redact.status.success());
    let show_raw = epoch(root, &["show", "#2", "--output"]);
    assert!(stdout_str(&show_raw).contains("ghp_1234567890abcdef1234567890abcdef1234"));

    // `diff <from>` compares <from> against live workspace
    fs::write(root.join("doc.txt"), "live-edit\n").unwrap();
    let diff_from = epoch(root, &["diff", "#1"]);
    assert!(diff_from.status.success());
    let diff_from_text = stdout_str(&diff_from);
    assert!(diff_from_text.contains("-v1"));
    assert!(diff_from_text.contains("+live-edit"));

    // `undo --dry-run` leaves HEAD and live files untouched
    let undo_dry = epoch(root, &["undo", "--dry-run"]);
    assert!(undo_dry.status.success());
    assert!(stdout_str(&undo_dry).contains("[dry-run]"));
    assert_eq!(
        fs::read_to_string(root.join("doc.txt")).unwrap(),
        "live-edit\n"
    );

    // `undo --force` discards dirty edit without creating a safety checkpoint
    let undo_force = epoch(root, &["undo", "--force"]);
    assert!(undo_force.status.success());
    let undo_force_text = stdout_str(&undo_force);
    assert!(!undo_force_text.contains("safety checkpoint"));
    assert_eq!(fs::read_to_string(root.join("doc.txt")).unwrap(), "v1\n");

    // `branch <name> --at #0` creates branch at #0, and `export --branch` exports it
    let br_at = epoch(root, &["branch", "zero", "--at", "#0"]);
    assert!(br_at.status.success());
    assert!(stdout_str(&br_at).contains("#0"));

    // `checkout --dry-run` does not switch active branch
    let co_dry = epoch(root, &["checkout", "zero", "--dry-run"]);
    assert!(co_dry.status.success());
    assert!(stdout_str(&co_dry).contains("[dry-run]"));
    assert!(stdout_str(&epoch(root, &["status"])).contains("Branch: main"));

    let export_zero = epoch(root, &["export", "--branch", "zero", "--format", "json"]);
    assert!(export_zero.status.success());
    let parsed: serde_json::Value = serde_json::from_str(&stdout_str(&export_zero)).unwrap();
    assert_eq!(parsed.as_array().unwrap().len(), 1);
}

#[test]
fn short_subcommand_aliases_work() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::write(root.join("a.txt"), "base\n").unwrap();

    assert!(epoch(root, &["init"]).status.success());
    assert!(epoch(root, &["r", "--shell", "--", "echo next > a.txt"])
        .status
        .success());
    assert!(epoch(root, &["chk", "-m", "manual"]).status.success());
    assert!(stdout_str(&epoch(root, &["s"])).contains("HEAD: #2"));
    assert!(stdout_str(&epoch(root, &["l"])).contains("manual"));

    fs::write(root.join("a.txt"), "live\n").unwrap();
    assert!(stdout_str(&epoch(root, &["d"])).contains("+live"));

    assert!(epoch(root, &["branch", "alt"]).status.success());
    assert!(epoch(root, &["co", "alt"]).status.success());
    assert!(stdout_str(&epoch(root, &["s"])).contains("Branch: alt"));

    assert!(epoch(root, &["u"]).status.success());
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "next\n");
}
