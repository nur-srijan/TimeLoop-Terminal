use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

pub const DEFAULT_MAX_FILE_SIZE_BYTES: u64 = 25 * 1024 * 1024;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
pub const REPO_STATE_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RepoConfig {
    pub max_file_size_bytes: u64,
    pub max_output_bytes: usize,
    pub redact_secrets: bool,
}

impl Default for RepoConfig {
    fn default() -> Self {
        Self {
            max_file_size_bytes: DEFAULT_MAX_FILE_SIZE_BYTES,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            redact_secrets: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RepoState {
    pub version: u32,
    pub active_branch: String,
    pub next_step_id: u64,
    pub branches: BTreeMap<String, Option<u64>>,
    #[serde(default)]
    pub config: RepoConfig,
}

impl Default for RepoState {
    fn default() -> Self {
        let mut branches = BTreeMap::new();
        branches.insert("main".to_string(), None);
        Self {
            version: REPO_STATE_VERSION,
            active_branch: "main".to_string(),
            next_step_id: 0,
            branches,
            config: RepoConfig::default(),
        }
    }
}

impl RepoState {
    pub fn new() -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileEntry {
    pub sha256: Option<String>,
    pub size: u64,
    pub mode: Option<u32>,
    pub symlink_target: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Snapshot {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub files: BTreeMap<String, FileEntry>,
    #[serde(default)]
    pub skipped_large_files: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum StepKind {
    Init,
    Run,
    Checkpoint,
    SafetyCheckpoint,
}

impl fmt::Display for StepKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StepKind::Init => write!(f, "init"),
            StepKind::Run => write!(f, "run"),
            StepKind::Checkpoint => write!(f, "checkpoint"),
            StepKind::SafetyCheckpoint => write!(f, "safety-checkpoint"),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum FileChangeKind {
    Added,
    Modified,
    Deleted,
}

impl fmt::Display for FileChangeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FileChangeKind::Added => write!(f, "added"),
            FileChangeKind::Modified => write!(f, "modified"),
            FileChangeKind::Deleted => write!(f, "deleted"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileChange {
    pub path: String,
    pub kind: FileChangeKind,
    pub old_size: Option<u64>,
    pub new_size: Option<u64>,
    pub binary: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiffSummary {
    pub added: usize,
    pub modified: usize,
    pub deleted: usize,
    #[serde(default)]
    pub changes: Vec<FileChange>,
}

impl DiffSummary {
    pub fn total_changes(&self) -> usize {
        self.added + self.modified + self.deleted
    }

    pub fn is_empty(&self) -> bool {
        self.total_changes() == 0 && self.changes.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Step {
    pub id: u64,
    pub parent_id: Option<u64>,
    pub branch: String,
    pub kind: StepKind,
    pub command: Option<String>,
    pub cwd: String,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub created_at: DateTime<Utc>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub pre_snapshot: String,
    pub post_snapshot: String,
    pub diff: DiffSummary,
    pub tag: Option<String>,
    pub note: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_config_defaults() {
        let cfg = RepoConfig::default();
        assert_eq!(cfg.max_file_size_bytes, 25 * 1024 * 1024);
        assert_eq!(cfg.max_output_bytes, 2 * 1024 * 1024);
        assert!(cfg.redact_secrets);
    }

    #[test]
    fn repo_state_roundtrip() {
        let state = RepoState::default();
        assert_eq!(state.version, 1);
        assert_eq!(state.active_branch, "main");
        assert_eq!(state.next_step_id, 0);
        assert_eq!(state.branches.get("main"), Some(&None));

        let json = serde_json::to_string(&state).unwrap();
        let decoded: RepoState = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, state);
    }

    #[test]
    fn diff_summary_helpers() {
        let empty = DiffSummary::default();
        assert!(empty.is_empty());
        assert_eq!(empty.total_changes(), 0);

        let non_empty = DiffSummary {
            added: 1,
            modified: 2,
            deleted: 1,
            changes: vec![FileChange {
                path: "src/main.rs".to_string(),
                kind: FileChangeKind::Modified,
                old_size: Some(10),
                new_size: Some(20),
                binary: false,
            }],
        };
        assert!(!non_empty.is_empty());
        assert_eq!(non_empty.total_changes(), 4);
    }

    #[test]
    fn step_and_snapshot_roundtrip() {
        let now = Utc::now();
        let mut files = BTreeMap::new();
        files.insert(
            "README.md".to_string(),
            FileEntry {
                sha256: Some("abc123".to_string()),
                size: 42,
                mode: Some(0o644),
                symlink_target: None,
            },
        );
        files.insert(
            "link".to_string(),
            FileEntry {
                sha256: None,
                size: 9,
                mode: None,
                symlink_target: Some("README.md".to_string()),
            },
        );

        let snap = Snapshot {
            id: "snap-1".to_string(),
            created_at: now,
            files,
            skipped_large_files: vec![],
        };
        let snap_json = serde_json::to_string(&snap).unwrap();
        assert_eq!(serde_json::from_str::<Snapshot>(&snap_json).unwrap(), snap);

        let step = Step {
            id: 1,
            parent_id: Some(0),
            branch: "main".to_string(),
            kind: StepKind::Run,
            command: Some("cargo test".to_string()),
            cwd: "/workspace".to_string(),
            exit_code: Some(0),
            duration_ms: 120,
            created_at: now,
            stdout: "ok".to_string(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            pre_snapshot: "snap-0".to_string(),
            post_snapshot: "snap-1".to_string(),
            diff: DiffSummary::default(),
            tag: Some("v1".to_string()),
            note: None,
        };
        let step_json = serde_json::to_string(&step).unwrap();
        assert_eq!(serde_json::from_str::<Step>(&step_json).unwrap(), step);
    }
}
