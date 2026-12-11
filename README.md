# Epoch

> Command-scoped workspace time-travel, instant undo, and ephemeral branching.

[![CI](https://github.com/nur-srijan/TimeLoop-Terminal/actions/workflows/ci.yml/badge.svg)](https://github.com/nur-srijan/TimeLoop-Terminal/actions/workflows/ci.yml)
[![Rust-Clippy](https://github.com/nur-srijan/TimeLoop-Terminal/actions/workflows/rust-clippy.yml/badge.svg)](https://github.com/nur-srijan/TimeLoop-Terminal/actions/workflows/rust-clippy.yml)
[![Release](https://github.com/nur-srijan/TimeLoop-Terminal/actions/workflows/release.yml/badge.svg)](https://github.com/nur-srijan/TimeLoop-Terminal/actions/workflows/release.yml)

`epoch` wraps command execution in content-addressed workspace snapshots stored under `.epoch/`. Every run captures pre/post file state, stdout/stderr (with secret redaction), exit code, and timing so you can inspect diffs, undo steps, rewind to any point, branch timelines, and export runbooks.

## Install

```bash
cargo install --path .
```

## Quick Start

```bash
# Initialize .epoch/ in the current workspace (creates step #0)
epoch init

# Run commands with automatic before/after snapshots (auto-initializes if needed)
epoch run --tag baseline -- cargo test
epoch r --shell "echo 'v2' > config.txt && make build"

# Inspect status, history, step output, and diffs
epoch status
epoch log --limit 10
epoch show HEAD
epoch diff HEAD~1 HEAD

# Undo last step or rewind to any step / tag / branch
epoch undo
epoch rewind #2 --before --dry-run
epoch rewind baseline

# Branch & switch timelines
epoch branch experiment --switch
epoch co main

# Launch interactive TUI
epoch ui
```

## Commands

| Command | Aliases | Description |
| --- | --- | --- |
| `epoch init` | | Initialize `.epoch/` and record baseline step `#0` |
| `epoch run [--tag <t>] [--shell] [--no-redact] [--] <cmd...>` | `r` | Execute a command, capture snapshots/output, and propagate its exit code |
| `epoch checkpoint [-m <msg>] [--tag <t>]` | `chk` | Record a manual workspace snapshot |
| `epoch status` | `s` | Show active branch, `HEAD`, blob stats, and unrecorded workspace changes |
| `epoch log [--branch <b>] [--all] [-n <limit>] [--grep <q>]` | `l` | List step history with exit badges, durations, tags, and diff counts |
| `epoch show <ref> [--output] [--diff]` | | Show step metadata, stdout/stderr, and colorized unified diff |
| `epoch diff [from] [to]` | `d` | Show unified diff (`HEAD` vs live, `<from>` vs live, or `<from>` vs `<to>`) |
| `epoch undo [--dry-run] [--force]` | `u` | Restore `HEAD` pre-snapshot and move `HEAD` back |
| `epoch rewind <ref> [--before] [--dry-run] [--force]` | | Restore workspace to `<ref>` (or its pre-execution snapshot with `--before`) |
| `epoch branch [name] [--at <ref>] [-s\|--switch] [-d\|--delete <name>]` | | List, create, or delete timeline branches |
| `epoch checkout <branch> [--dry-run] [--force]` | `co` | Switch active branch and restore its workspace files |
| `epoch export [-f md\|sh\|json] [-b <branch>] [--only-ok] [-o <file>]` | | Export branch history as Markdown, Bash runbook, or JSON |
| `epoch ui` | | Open the interactive terminal UI |
| `epoch gc` | | Prune unreferenced object blobs from `.epoch/objects` |

## References & Safety

- **Step references:** `HEAD`, `HEAD^`, `HEAD~N`, `#N`, `N`, `<branch>`, or `<tag>` (resolves to the latest step with that tag).
- **Safety checkpoints:** `undo`, `rewind`, and `checkout` automatically save unrecorded workspace edits as a `SafetyCheckpoint` step before modifying files (unless `--force` or `--dry-run` is passed).
- **Ignores & Redaction:** Respects `.gitignore`, `.git/info/exclude`, `.epochignore`, and built-in excludes (`.epoch`, `.git`, `target`, `node_modules`, `.venv`, `__pycache__`, `.DS_Store`). Secret patterns and sensitive env values are redacted from captured output by default (`--no-redact` disables).
- **Colors:** ANSI colors are enabled when stdout/stderr is a TTY and `NO_COLOR` is unset.

## License

MIT — see [LICENSE](LICENSE).
