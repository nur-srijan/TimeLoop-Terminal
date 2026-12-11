# TimeLoop Terminal

> A CLI that lets you rewind, replay, and branch your coding sessions.

[![CI](https://github.com/nur-srijan/TimeLoop-Terminal/actions/workflows/ci.yml/badge.svg)](https://github.com/nur-srijan/TimeLoop-Terminal/actions/workflows/ci.yml)
[![Rust-Clippy](https://github.com/nur-srijan/TimeLoop-Terminal/actions/workflows/rust-clippy.yml/badge.svg)](https://github.com/nur-srijan/TimeLoop-Terminal/actions/workflows/rust-clippy.yml)
[![Release](https://github.com/nur-srijan/TimeLoop-Terminal/actions/workflows/release.yml/badge.svg)](https://github.com/nur-srijan/TimeLoop-Terminal/actions/workflows/release.yml)

`timeloop` wraps command execution in content-addressed workspace snapshots stored under `.timeloop/`. Every run captures pre/post file state, stdout/stderr (with secret redaction), exit code, and timing so you can inspect diffs, undo steps, rewind to any point, branch timelines, and export runbooks.

## Install

```bash
cargo install --path .
```

## Quick Start

```bash
# Initialize .timeloop/ in the current workspace (creates step #0)
timeloop init

# Run commands with automatic before/after snapshots (auto-initializes if needed)
timeloop run --tag baseline -- cargo test
timeloop run --shell "echo 'v2' > config.txt && make build"

# Inspect status, history, step output, and diffs
timeloop status
timeloop log --limit 10
timeloop show HEAD
timeloop diff HEAD~1 HEAD

# Undo last step or rewind to any step / tag / branch
timeloop undo
timeloop rewind #2 --before --dry-run
timeloop rewind baseline

# Branch & switch timelines
timeloop branch experiment --switch
timeloop checkout main

# Launch interactive TUI
timeloop ui
```

## Commands

| Command | Description |
| --- | --- |
| `timeloop init` | Initialize `.timeloop/` and record baseline step `#0` |
| `timeloop run [--tag <t>] [--shell] [--no-redact] [--] <cmd...>` | Execute a command, capture snapshots/output, and propagate its exit code |
| `timeloop checkpoint [-m <msg>] [--tag <t>]` | Record a manual workspace snapshot |
| `timeloop status` | Show active branch, `HEAD`, blob stats, and unrecorded workspace changes |
| `timeloop log [--branch <b>] [--all] [-n <limit>] [--grep <q>]` | List step history with exit badges, durations, tags, and diff counts |
| `timeloop show <ref> [--output] [--diff]` | Show step metadata, stdout/stderr, and colorized unified diff |
| `timeloop diff [from] [to]` | Show unified diff (`HEAD` vs live, `<from>` vs live, or `<from>` vs `<to>`) |
| `timeloop undo [--dry-run] [--force]` | Restore `HEAD` pre-snapshot and move `HEAD` back |
| `timeloop rewind <ref> [--before] [--dry-run] [--force]` | Restore workspace to `<ref>` (or its pre-execution snapshot with `--before`) |
| `timeloop branch [name] [--at <ref>] [-s\|--switch] [-d\|--delete <name>]` | List, create, or delete timeline branches |
| `timeloop checkout <branch> [--dry-run] [--force]` | Switch active branch and restore its workspace files |
| `timeloop export [-f md\|sh\|json] [-b <branch>] [--only-ok] [-o <file>]` | Export branch history as Markdown, Bash runbook, or JSON |
| `timeloop ui` | Open the interactive terminal UI |
| `timeloop gc` | Prune unreferenced object blobs from `.timeloop/objects` |

## References & Safety

- **Step references:** `HEAD`, `HEAD^`, `HEAD~N`, `#N`, `N`, `<branch>`, or `<tag>` (resolves to the latest step with that tag).
- **Safety checkpoints:** `undo`, `rewind`, and `checkout` automatically save unrecorded workspace edits as a `SafetyCheckpoint` step before modifying files (unless `--force` or `--dry-run` is passed).
- **Ignores & Redaction:** Respects `.gitignore`, `.git/info/exclude`, `.timeloopignore`, and built-in excludes (`.timeloop`, `.git`, `target`, `node_modules`, `.venv`, `__pycache__`, `.DS_Store`). Secret patterns and sensitive env values are redacted from captured output by default (`--no-redact` disables).
- **Colors:** ANSI colors are enabled when stdout/stderr is a TTY and `NO_COLOR` is unset.

## License

MIT — see [LICENSE](LICENSE).
