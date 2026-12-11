use crate::model::{DiffSummary, FileChange, FileChangeKind, Step, StepKind};
use crate::TimeLoopError;
use chrono::{SecondsFormat, Utc};
use std::fmt::{self, Write as _};
use std::str::FromStr;

const MAX_MARKDOWN_OUTPUT_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Markdown,
    Bash,
    Json,
}

impl fmt::Display for ExportFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExportFormat::Markdown => write!(f, "markdown"),
            ExportFormat::Bash => write!(f, "bash"),
            ExportFormat::Json => write!(f, "json"),
        }
    }
}

impl FromStr for ExportFormat {
    type Err = TimeLoopError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "md" | "markdown" => Ok(ExportFormat::Markdown),
            "sh" | "bash" => Ok(ExportFormat::Bash),
            "json" => Ok(ExportFormat::Json),
            _ => Err(TimeLoopError::Other(format!(
                "Unsupported export format '{s}'. Expected one of: markdown (md), bash (sh), json"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOptions {
    pub format: ExportFormat,
    pub branch: String,
    pub only_ok: bool,
}

pub fn export_steps(steps: &[Step], opts: &ExportOptions) -> crate::Result<String> {
    match opts.format {
        ExportFormat::Markdown => Ok(export_markdown(steps, opts)),
        ExportFormat::Bash => Ok(export_bash(steps, opts)),
        ExportFormat::Json => export_json(steps, opts),
    }
}

fn filter_general_steps(steps: &[Step], only_ok: bool) -> Vec<&Step> {
    steps
        .iter()
        .filter(|step| !only_ok || step.kind != StepKind::Run || step.exit_code == Some(0))
        .collect()
}

fn filter_bash_steps(steps: &[Step], only_ok: bool) -> Vec<&Step> {
    steps
        .iter()
        .filter(|step| {
            step.kind == StepKind::Run
                && step
                    .command
                    .as_deref()
                    .is_some_and(|c| !c.trim().is_empty())
                && (!only_ok || step.exit_code == Some(0))
        })
        .collect()
}

fn export_json(steps: &[Step], opts: &ExportOptions) -> crate::Result<String> {
    let filtered = filter_general_steps(steps, opts.only_ok);
    Ok(serde_json::to_string_pretty(&filtered)?)
}

fn export_bash(steps: &[Step], opts: &ExportOptions) -> String {
    let filtered = filter_bash_steps(steps, opts.only_ok);
    let exported_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);

    let mut out = String::new();
    out.push_str("#!/usr/bin/env bash\n");
    out.push_str("set -euo pipefail\n\n");
    let _ = writeln!(out, "# TimeLoop Runbook — branch: {}", opts.branch);
    let _ = writeln!(out, "# Exported: {exported_at}");
    let _ = writeln!(out, "# Steps: {}", filtered.len());
    if opts.only_ok {
        out.push_str("# Filter: successful runs only (exit 0)\n");
    }

    for step in filtered {
        let Some(cmd) = step.command.as_deref() else {
            continue;
        };
        let exit_str = step
            .exit_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "unknown".to_string());
        out.push('\n');
        let _ = writeln!(
            out,
            "# Step #{} (exit {}, {}ms)",
            step.id, exit_str, step.duration_ms
        );
        if let Some(tag) = step.tag.as_deref().filter(|t| !t.is_empty()) {
            let _ = writeln!(out, "# tag: {tag}");
        }
        out.push_str(cmd.trim_end_matches(&['\r', '\n'][..]));
        out.push('\n');
    }

    out
}

fn export_markdown(steps: &[Step], opts: &ExportOptions) -> String {
    let filtered = filter_general_steps(steps, opts.only_ok);
    let exported_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);

    let mut out = String::new();
    let _ = writeln!(out, "# TimeLoop Runbook — branch `{}`\n", opts.branch);
    let filter_note = if opts.only_ok {
        " | Filter: `exit_code == 0` runs only"
    } else {
        ""
    };
    let _ = writeln!(
        out,
        "Exported: `{exported_at}` | Steps: {}{filter_note}\n",
        filtered.len()
    );

    if filtered.is_empty() {
        out.push_str("_No matching steps to export._\n");
        return out;
    }

    for step in filtered {
        let heading_subject = step
            .command
            .as_deref()
            .filter(|c| !c.is_empty())
            .map(|c| format!("`{c}`"))
            .unwrap_or_else(|| step.kind.to_string());
        let tag_badge = step
            .tag
            .as_deref()
            .filter(|t| !t.is_empty())
            .map(|t| format!(" `[tag: {t}]`"))
            .unwrap_or_default();

        let _ = writeln!(out, "## Step #{} — {heading_subject}{tag_badge}\n", step.id);

        let ts = step.created_at.to_rfc3339_opts(SecondsFormat::Secs, true);
        let exit_str = step
            .exit_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "N/A".to_string());

        let _ = writeln!(out, "- **Kind:** {}", step.kind);
        let _ = writeln!(out, "- **Timestamp:** `{ts}`");
        let _ = writeln!(out, "- **Working Dir:** `{}`", step.cwd);
        let _ = writeln!(
            out,
            "- **Exit Code:** `{exit_str}` | **Duration:** `{}ms`",
            step.duration_ms
        );

        if let Some(note) = step.note.as_deref().filter(|n| !n.is_empty()) {
            let _ = writeln!(out, "- **Note:** {note}");
        }

        write_diff_markdown(&mut out, &step.diff);

        if !step.stdout.is_empty() {
            out.push('\n');
            write_output_block(&mut out, "stdout", &step.stdout, step.stdout_truncated);
        }
        if !step.stderr.is_empty() {
            out.push('\n');
            write_output_block(&mut out, "stderr", &step.stderr, step.stderr_truncated);
        }

        out.push('\n');
    }

    out
}

fn write_diff_markdown(out: &mut String, diff: &DiffSummary) {
    let _ = writeln!(
        out,
        "- **Diff:** `+{} ~{} -{}`",
        diff.added, diff.modified, diff.deleted
    );
    for change in &diff.changes {
        let _ = writeln!(out, "  - {}", format_file_change(change));
    }
}

fn format_file_change(change: &FileChange) -> String {
    let symbol = match change.kind {
        FileChangeKind::Added => "+",
        FileChangeKind::Modified => "~",
        FileChangeKind::Deleted => "-",
    };
    let size_part = match (change.kind, change.old_size, change.new_size) {
        (FileChangeKind::Added, _, Some(new_sz)) => format!(", {new_sz}B"),
        (FileChangeKind::Deleted, Some(old_sz), _) => format!(", {old_sz}B"),
        (FileChangeKind::Modified, Some(old_sz), Some(new_sz)) => {
            format!(", {old_sz}B -> {new_sz}B")
        }
        _ => String::new(),
    };
    let binary_part = if change.binary { ", binary" } else { "" };
    format!(
        "`{symbol}` `{}` ({}{}{})",
        change.path, change.kind, size_part, binary_part
    )
}

fn write_output_block(out: &mut String, label: &str, content: &str, already_truncated: bool) {
    let (snippet, md_truncated) = truncate_utf8(content, MAX_MARKDOWN_OUTPUT_BYTES);
    let truncated = already_truncated || md_truncated;
    let fence = choose_fence(snippet);

    if truncated {
        let _ = writeln!(out, "**{label}** _(truncated)_:\n");
    } else {
        let _ = writeln!(out, "**{label}:**\n");
    }

    let _ = writeln!(out, "{fence}text");
    out.push_str(snippet);
    if !snippet.ends_with('\n') {
        out.push('\n');
    }
    if md_truncated {
        let omitted = content.len().saturating_sub(snippet.len());
        let _ = writeln!(
            out,
            "... [truncated {omitted} bytes for runbook readability]"
        );
    }
    let _ = writeln!(out, "{fence}");
}

fn truncate_utf8(s: &str, max_bytes: usize) -> (&str, bool) {
    if s.len() <= max_bytes {
        return (s, false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (&s[..end], true)
}

fn choose_fence(content: &str) -> String {
    let mut max_run = 0usize;
    let mut current_run = 0usize;
    for ch in content.chars() {
        if ch == '`' {
            current_run += 1;
            if current_run > max_run {
                max_run = current_run;
            }
        } else {
            current_run = 0;
        }
    }
    "`".repeat((max_run + 1).max(3))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn sample_steps() -> Vec<Step> {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 11, 10, 0, 0).unwrap();
        let t1 = Utc.with_ymd_and_hms(2026, 12, 11, 10, 1, 0).unwrap();
        let t2 = Utc.with_ymd_and_hms(2026, 12, 11, 10, 2, 0).unwrap();
        let t3 = Utc.with_ymd_and_hms(2026, 12, 11, 10, 3, 0).unwrap();

        vec![
            Step {
                id: 0,
                parent_id: None,
                branch: "main".to_string(),
                kind: StepKind::Init,
                command: None,
                cwd: "/workspace".to_string(),
                exit_code: None,
                duration_ms: 5,
                created_at: t0,
                stdout: String::new(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                pre_snapshot: "snap-init".to_string(),
                post_snapshot: "snap-init".to_string(),
                diff: DiffSummary::default(),
                tag: None,
                note: Some("Initialized TimeLoop".to_string()),
            },
            Step {
                id: 1,
                parent_id: Some(0),
                branch: "main".to_string(),
                kind: StepKind::Run,
                command: Some("cargo test".to_string()),
                cwd: "/workspace".to_string(),
                exit_code: Some(0),
                duration_ms: 245,
                created_at: t1,
                stdout: "test result: ok. 12 passed\n".to_string(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                pre_snapshot: "snap-init".to_string(),
                post_snapshot: "snap-1".to_string(),
                diff: DiffSummary {
                    added: 1,
                    modified: 1,
                    deleted: 0,
                    changes: vec![
                        FileChange {
                            path: "src/export.rs".to_string(),
                            kind: FileChangeKind::Added,
                            old_size: None,
                            new_size: Some(420),
                            binary: false,
                        },
                        FileChange {
                            path: "src/lib.rs".to_string(),
                            kind: FileChangeKind::Modified,
                            old_size: Some(100),
                            new_size: Some(120),
                            binary: false,
                        },
                    ],
                },
                tag: Some("green-build".to_string()),
                note: None,
            },
            Step {
                id: 2,
                parent_id: Some(1),
                branch: "main".to_string(),
                kind: StepKind::Run,
                command: Some("cargo clippy -- -D warnings".to_string()),
                cwd: "/workspace".to_string(),
                exit_code: Some(101),
                duration_ms: 180,
                created_at: t2,
                stdout: String::new(),
                stderr: "error: unused variable `x`\n".to_string(),
                stdout_truncated: false,
                stderr_truncated: false,
                pre_snapshot: "snap-1".to_string(),
                post_snapshot: "snap-2".to_string(),
                diff: DiffSummary::default(),
                tag: None,
                note: None,
            },
            Step {
                id: 3,
                parent_id: Some(2),
                branch: "main".to_string(),
                kind: StepKind::Checkpoint,
                command: None,
                cwd: "/workspace".to_string(),
                exit_code: None,
                duration_ms: 12,
                created_at: t3,
                stdout: String::new(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                pre_snapshot: "snap-2".to_string(),
                post_snapshot: "snap-3".to_string(),
                diff: DiffSummary {
                    added: 0,
                    modified: 0,
                    deleted: 1,
                    changes: vec![FileChange {
                        path: "tmp.bin".to_string(),
                        kind: FileChangeKind::Deleted,
                        old_size: Some(64),
                        new_size: None,
                        binary: true,
                    }],
                },
                tag: Some("cleanup".to_string()),
                note: None,
            },
        ]
    }

    #[test]
    fn from_str_parses_all_variants_case_insensitively() {
        assert_eq!(
            "md".parse::<ExportFormat>().unwrap(),
            ExportFormat::Markdown
        );
        assert_eq!(
            "Markdown".parse::<ExportFormat>().unwrap(),
            ExportFormat::Markdown
        );
        assert_eq!(
            "  MD  ".parse::<ExportFormat>().unwrap(),
            ExportFormat::Markdown
        );

        assert_eq!("sh".parse::<ExportFormat>().unwrap(), ExportFormat::Bash);
        assert_eq!("BASH".parse::<ExportFormat>().unwrap(), ExportFormat::Bash);
        assert_eq!("Sh".parse::<ExportFormat>().unwrap(), ExportFormat::Bash);

        assert_eq!("json".parse::<ExportFormat>().unwrap(), ExportFormat::Json);
        assert_eq!("JSON".parse::<ExportFormat>().unwrap(), ExportFormat::Json);

        let err = "yaml".parse::<ExportFormat>().unwrap_err();
        assert!(err.to_string().contains("Unsupported export format"));
    }

    #[test]
    fn export_markdown_includes_structure_diffs_tags_and_output() {
        let steps = sample_steps();
        let opts = ExportOptions {
            format: ExportFormat::Markdown,
            branch: "feature/export".to_string(),
            only_ok: false,
        };

        let md = export_steps(&steps, &opts).unwrap();

        assert!(md.starts_with("# TimeLoop Runbook — branch `feature/export`\n"));
        assert!(md.contains("Steps: 4"));
        assert!(md.contains("## Step #0 — init"));
        assert!(md.contains("## Step #1 — `cargo test` `[tag: green-build]`"));
        assert!(md.contains("## Step #2 — `cargo clippy -- -D warnings`"));
        assert!(md.contains("## Step #3 — checkpoint `[tag: cleanup]`"));
        assert!(md.contains("- **Working Dir:** `/workspace`"));
        assert!(md.contains("- **Exit Code:** `0` | **Duration:** `245ms`"));
        assert!(md.contains("- **Note:** Initialized TimeLoop"));
        assert!(md.contains("- **Diff:** `+1 ~1 -0`"));
        assert!(md.contains("`+` `src/export.rs` (added, 420B)"));
        assert!(md.contains("`~` `src/lib.rs` (modified, 100B -> 120B)"));
        assert!(md.contains("`-` `tmp.bin` (deleted, 64B, binary)"));
        assert!(md.contains("**stdout:**\n\n```text\ntest result: ok. 12 passed\n```"));
        assert!(md.contains("**stderr:**\n\n```text\nerror: unused variable `x`\n```"));
    }

    #[test]
    fn export_markdown_truncates_huge_output_and_handles_backticks() {
        let mut step = sample_steps().remove(1);
        let huge = format!(
            "```rust\n{}\n```",
            "a".repeat(MAX_MARKDOWN_OUTPUT_BYTES + 500)
        );
        step.stdout = huge;

        let opts = ExportOptions {
            format: ExportFormat::Markdown,
            branch: "main".to_string(),
            only_ok: false,
        };

        let md = export_steps(&[step], &opts).unwrap();
        assert!(md.contains("**stdout** _(truncated)_:"));
        assert!(md.contains("````text"));
        assert!(md.contains("... [truncated "));
    }

    #[test]
    fn export_markdown_only_ok_filters_failed_runs_but_keeps_non_run_steps() {
        let steps = sample_steps();
        let opts = ExportOptions {
            format: ExportFormat::Markdown,
            branch: "main".to_string(),
            only_ok: true,
        };

        let md = export_steps(&steps, &opts).unwrap();
        assert!(md.contains("Steps: 3"));
        assert!(md.contains("## Step #0 — init"));
        assert!(md.contains("## Step #1 — `cargo test`"));
        assert!(!md.contains("## Step #2"));
        assert!(!md.contains("cargo clippy"));
        assert!(md.contains("## Step #3 — checkpoint"));
    }

    #[test]
    fn export_bash_emits_only_run_commands_and_respects_only_ok() {
        let steps = sample_steps();

        let all_opts = ExportOptions {
            format: ExportFormat::Bash,
            branch: "main".to_string(),
            only_ok: false,
        };
        let bash_all = export_steps(&steps, &all_opts).unwrap();
        assert!(bash_all.starts_with("#!/usr/bin/env bash\nset -euo pipefail\n"));
        assert!(bash_all.contains("# TimeLoop Runbook — branch: main"));
        assert!(bash_all.contains("# Steps: 2"));
        assert!(bash_all.contains("# Step #1 (exit 0, 245ms)\n# tag: green-build\ncargo test\n"));
        assert!(bash_all.contains("# Step #2 (exit 101, 180ms)\ncargo clippy -- -D warnings\n"));
        assert!(!bash_all.contains("Step #0"));
        assert!(!bash_all.contains("Step #3"));

        let ok_opts = ExportOptions {
            format: ExportFormat::Bash,
            branch: "main".to_string(),
            only_ok: true,
        };
        let bash_ok = export_steps(&steps, &ok_opts).unwrap();
        assert!(bash_ok.contains("# Steps: 1"));
        assert!(bash_ok.contains("cargo test\n"));
        assert!(!bash_ok.contains("cargo clippy"));
        assert!(!bash_ok.contains("Step #2"));
    }

    #[test]
    fn export_json_roundtrip_and_only_ok_filtering() {
        let steps = sample_steps();

        let all_opts = ExportOptions {
            format: ExportFormat::Json,
            branch: "main".to_string(),
            only_ok: false,
        };
        let json_all = export_steps(&steps, &all_opts).unwrap();
        let decoded_all: Vec<Step> = serde_json::from_str(&json_all).unwrap();
        assert_eq!(decoded_all, steps);

        let ok_opts = ExportOptions {
            format: ExportFormat::Json,
            branch: "main".to_string(),
            only_ok: true,
        };
        let json_ok = export_steps(&steps, &ok_opts).unwrap();
        let decoded_ok: Vec<Step> = serde_json::from_str(&json_ok).unwrap();
        assert_eq!(decoded_ok.len(), 3);
        assert_eq!(
            decoded_ok.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![0, 1, 3]
        );
    }
}
