use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use chrono::Utc;

use crate::error::{Result, TimeLoopError};
use crate::model::{DiffSummary, RepoConfig, RepoState, Step, StepKind};
use crate::runner::{run_command as exec_command, RunOptions};
use crate::snapshot::{FileDiff, SnapshotStore};

static STORE_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceStatus {
    pub root: PathBuf,
    pub active_branch: String,
    pub head_step: Option<u64>,
    pub total_steps: usize,
    pub branch_count: usize,
    pub blob_count: usize,
    pub blob_bytes: u64,
    pub dirty_diff: DiffSummary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewindOutcome {
    pub target_step_id: u64,
    pub target_snapshot_id: String,
    pub safety_checkpoint_id: Option<u64>,
    pub applied_diff: DiffSummary,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoOutcome {
    pub undone_step_id: u64,
    pub new_head_step_id: Option<u64>,
    pub safety_checkpoint_id: Option<u64>,
    pub applied_diff: DiffSummary,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcOutcome {
    pub total_blobs_before: usize,
    pub deleted_blobs: usize,
    pub bytes_freed: u64,
    pub remaining_blobs: usize,
    pub remaining_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct TimeLoopStore {
    work_root: PathBuf,
    timeloop_dir: PathBuf,
}

impl TimeLoopStore {
    pub fn init(work_root: impl AsRef<Path>) -> Result<(Self, Step)> {
        let root_ref = work_root.as_ref();
        if !root_ref.exists() {
            fs::create_dir_all(root_ref)?;
        }
        let work_root = fs::canonicalize(root_ref)?;
        let timeloop_dir = work_root.join(".timeloop");
        let state_path = timeloop_dir.join("state.json");

        if state_path.exists() {
            return Err(TimeLoopError::AlreadyInitialized(timeloop_dir));
        }

        fs::create_dir_all(timeloop_dir.join("objects"))?;
        fs::create_dir_all(timeloop_dir.join("snapshots"))?;
        fs::create_dir_all(timeloop_dir.join("steps"))?;

        let store = Self {
            work_root: work_root.clone(),
            timeloop_dir: timeloop_dir.clone(),
        };

        let start = Instant::now();
        let snap_store = SnapshotStore::new(
            &timeloop_dir,
            &work_root,
            RepoConfig::default().max_file_size_bytes,
        );
        let init_snap_id = "snap-0-post".to_string();
        snap_store.capture(&init_snap_id)?;

        let step0 = Step {
            id: 0,
            parent_id: None,
            branch: "main".to_string(),
            kind: StepKind::Init,
            command: None,
            cwd: work_root.to_string_lossy().into_owned(),
            exit_code: None,
            duration_ms: start.elapsed().as_millis() as u64,
            created_at: Utc::now(),
            stdout: String::new(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            pre_snapshot: init_snap_id.clone(),
            post_snapshot: init_snap_id,
            diff: DiffSummary::default(),
            tag: None,
            note: Some("Initialized TimeLoop".to_string()),
        };

        let mut state = RepoState::new();
        state.branches.insert("main".to_string(), Some(0));
        state.next_step_id = 1;

        store.save_step(&step0)?;
        store.save_state(&state)?;

        Ok((store, step0))
    }

    pub fn open(start_dir: impl AsRef<Path>) -> Result<Self> {
        let start_ref = start_dir.as_ref();
        let abs = if start_ref.is_absolute() {
            start_ref.to_path_buf()
        } else {
            std::env::current_dir()?.join(start_ref)
        };
        let search_start = fs::canonicalize(&abs).unwrap_or(abs);

        for dir in search_start.ancestors() {
            let timeloop_dir = dir.join(".timeloop");
            if timeloop_dir.join("state.json").is_file() {
                return Ok(Self {
                    work_root: dir.to_path_buf(),
                    timeloop_dir,
                });
            }
        }

        Err(TimeLoopError::NotInitialized)
    }

    pub fn open_or_init(start_dir: impl AsRef<Path>) -> Result<(Self, bool)> {
        match Self::open(&start_dir) {
            Ok(store) => Ok((store, false)),
            Err(TimeLoopError::NotInitialized) => {
                let (store, _) = Self::init(&start_dir)?;
                Ok((store, true))
            }
            Err(err) => Err(err),
        }
    }

    pub fn work_root(&self) -> &Path {
        &self.work_root
    }

    pub fn timeloop_dir(&self) -> &Path {
        &self.timeloop_dir
    }

    pub fn state(&self) -> Result<RepoState> {
        let state_path = self.state_path();
        if !state_path.exists() {
            return Err(TimeLoopError::NotInitialized);
        }
        let bytes = fs::read(&state_path)?;
        let state = serde_json::from_slice(&bytes)?;
        Ok(state)
    }

    pub fn save_state(&self, state: &RepoState) -> Result<()> {
        let json = serde_json::to_vec_pretty(state)?;
        atomic_write_file(&self.state_path(), &json)
    }

    pub fn load_step(&self, id: u64) -> Result<Step> {
        let path = self.step_path(id);
        match fs::read(&path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Err(TimeLoopError::InvalidRef(format!("step #{id} not found")))
            }
            Err(err) => Err(TimeLoopError::Io(err)),
        }
    }

    pub fn load_all_steps(&self) -> Result<Vec<Step>> {
        let steps_dir = self.steps_dir();
        if !steps_dir.exists() {
            return Ok(Vec::new());
        }

        let mut steps = Vec::new();
        for entry in fs::read_dir(&steps_dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let file_name = entry.file_name();
            let name_str = file_name.to_string_lossy();
            if name_str.starts_with('.') || !name_str.ends_with(".json") {
                continue;
            }
            let bytes = fs::read(entry.path())?;
            let step: Step = serde_json::from_slice(&bytes)?;
            steps.push(step);
        }

        steps.sort_by_key(|step| step.id);
        Ok(steps)
    }

    pub fn resolve_ref(&self, reference: &str) -> Result<u64> {
        let trimmed = reference.trim();
        if trimmed.is_empty() {
            return Err(TimeLoopError::InvalidRef(reference.to_string()));
        }

        let state = self.state()?;
        let active_head = state.branches.get(&state.active_branch).copied().flatten();

        if trimmed == "HEAD" {
            return active_head.ok_or_else(|| {
                TimeLoopError::InvalidRef("HEAD does not point to any step".to_string())
            });
        }

        if let Some(rest) = trimmed.strip_prefix("HEAD~") {
            let steps_back: usize = rest
                .parse()
                .map_err(|_| TimeLoopError::InvalidRef(reference.to_string()))?;
            let head_id = active_head.ok_or_else(|| {
                TimeLoopError::InvalidRef("HEAD does not point to any step".to_string())
            })?;
            return self.walk_parents(head_id, steps_back, reference);
        }

        if let Some(rest) = trimmed.strip_prefix("HEAD^") {
            if !rest.is_empty() && !rest.chars().all(|c| c == '^') {
                return Err(TimeLoopError::InvalidRef(reference.to_string()));
            }
            let steps_back = 1 + rest.len();
            let head_id = active_head.ok_or_else(|| {
                TimeLoopError::InvalidRef("HEAD does not point to any step".to_string())
            })?;
            return self.walk_parents(head_id, steps_back, reference);
        }

        if let Some(id_str) = trimmed.strip_prefix('#') {
            let id: u64 = id_str
                .parse()
                .map_err(|_| TimeLoopError::InvalidRef(reference.to_string()))?;
            if self.step_path(id).is_file() {
                return Ok(id);
            }
            return Err(TimeLoopError::InvalidRef(reference.to_string()));
        }

        if let Ok(id) = trimmed.parse::<u64>() {
            if self.step_path(id).is_file() {
                return Ok(id);
            }
        }

        if let Some(branch_head) = state.branches.get(trimmed) {
            return branch_head.ok_or_else(|| {
                TimeLoopError::InvalidRef(format!("branch '{trimmed}' has no steps"))
            });
        }

        let all_steps = self.load_all_steps()?;
        for step in all_steps.into_iter().rev() {
            if step.tag.as_deref() == Some(trimmed) {
                return Ok(step.id);
            }
        }

        Err(TimeLoopError::InvalidRef(reference.to_string()))
    }

    pub fn run_command(
        &mut self,
        command: Vec<String>,
        use_shell: bool,
        cwd: impl AsRef<Path>,
        tag: Option<String>,
        no_redact: bool,
    ) -> Result<Step> {
        if command.is_empty() {
            return Err(TimeLoopError::CommandFailed(
                "No command specified".to_string(),
            ));
        }

        let mut state = self.state()?;
        let id = state.next_step_id;
        let parent_id = state.branches.get(&state.active_branch).copied().flatten();
        let snap_store = self.snapshot_store(&state);

        let pre_id = format!("step-{id}-pre");
        let pre_snap = snap_store.capture(&pre_id)?;

        let cwd_path = cwd.as_ref();
        let run_res = exec_command(&RunOptions {
            command,
            use_shell,
            cwd: cwd_path.to_path_buf(),
            max_output_bytes: state.config.max_output_bytes,
            redact: state.config.redact_secrets && !no_redact,
        })?;

        let post_id = format!("step-{id}-post");
        let post_snap = snap_store.capture(&post_id)?;
        let diff = snap_store.diff_snapshots(&pre_snap, &post_snap)?;

        let step = Step {
            id,
            parent_id,
            branch: state.active_branch.clone(),
            kind: StepKind::Run,
            command: Some(run_res.display_command),
            cwd: cwd_path.to_string_lossy().into_owned(),
            exit_code: Some(run_res.exit_code),
            duration_ms: run_res.duration_ms,
            created_at: Utc::now(),
            stdout: run_res.stdout,
            stderr: run_res.stderr,
            stdout_truncated: run_res.stdout_truncated,
            stderr_truncated: run_res.stderr_truncated,
            pre_snapshot: pre_id,
            post_snapshot: post_id,
            diff,
            tag,
            note: None,
        };

        self.save_step(&step)?;
        state.branches.insert(state.active_branch.clone(), Some(id));
        state.next_step_id = id + 1;
        self.save_state(&state)?;

        Ok(step)
    }

    pub fn checkpoint(
        &mut self,
        message: Option<String>,
        tag: Option<String>,
        kind: StepKind,
    ) -> Result<Step> {
        let start = Instant::now();
        let mut state = self.state()?;
        let id = state.next_step_id;
        let parent_id = state.branches.get(&state.active_branch).copied().flatten();
        let snap_store = self.snapshot_store(&state);

        let post_id = format!("step-{id}-post");
        let post_snap = snap_store.capture(&post_id)?;

        let (pre_snapshot, diff) = if let Some(pid) = parent_id {
            let parent_step = self.load_step(pid)?;
            let pre_snap = snap_store.load_snapshot(&parent_step.post_snapshot)?;
            let diff = snap_store.diff_snapshots(&pre_snap, &post_snap)?;
            (parent_step.post_snapshot, diff)
        } else {
            (post_id.clone(), DiffSummary::default())
        };

        let step = Step {
            id,
            parent_id,
            branch: state.active_branch.clone(),
            kind,
            command: None,
            cwd: self.work_root.to_string_lossy().into_owned(),
            exit_code: None,
            duration_ms: start.elapsed().as_millis() as u64,
            created_at: Utc::now(),
            stdout: String::new(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            pre_snapshot,
            post_snapshot: post_id,
            diff,
            tag,
            note: message,
        };

        self.save_step(&step)?;
        state.branches.insert(state.active_branch.clone(), Some(id));
        state.next_step_id = id + 1;
        self.save_state(&state)?;

        Ok(step)
    }

    pub fn status(&self) -> Result<WorkspaceStatus> {
        let state = self.state()?;
        let snap_store = self.snapshot_store(&state);
        let head_step = state.branches.get(&state.active_branch).copied().flatten();
        let all_steps = self.load_all_steps()?;
        let (blob_count, blob_bytes) = snap_store.blob_stats()?;

        let dirty_diff = if let Some(head_id) = head_step {
            let step = self.load_step(head_id)?;
            let head_snap = snap_store.load_snapshot(&step.post_snapshot)?;
            let live_snap = snap_store.scan_workspace()?;
            snap_store.diff_snapshots(&head_snap, &live_snap)?
        } else {
            DiffSummary::default()
        };

        Ok(WorkspaceStatus {
            root: self.work_root.clone(),
            active_branch: state.active_branch,
            head_step,
            total_steps: all_steps.len(),
            branch_count: state.branches.len(),
            blob_count,
            blob_bytes,
            dirty_diff,
        })
    }

    pub fn branch_history(&self, branch: Option<&str>) -> Result<Vec<Step>> {
        let state = self.state()?;
        let branch_name = branch.unwrap_or(&state.active_branch);
        let Some(&head_opt) = state.branches.get(branch_name) else {
            return Err(TimeLoopError::BranchNotFound(branch_name.to_string()));
        };

        let mut history = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor = head_opt;

        while let Some(id) = cursor {
            if !seen.insert(id) {
                return Err(TimeLoopError::Other(format!(
                    "cycle detected in branch '{branch_name}' at step #{id}"
                )));
            }
            let step = self.load_step(id)?;
            cursor = step.parent_id;
            history.push(step);
        }

        history.reverse();
        Ok(history)
    }

    pub fn log(
        &self,
        branch: Option<&str>,
        all: bool,
        limit: Option<usize>,
        grep: Option<&str>,
    ) -> Result<Vec<Step>> {
        let mut steps = if all {
            let mut all_steps = self.load_all_steps()?;
            all_steps.reverse();
            all_steps
        } else {
            let mut history = self.branch_history(branch)?;
            history.reverse();
            history
        };

        if let Some(query) = grep {
            let needle = query.to_lowercase();
            steps.retain(|step| step_matches_grep(step, &needle));
        }

        if let Some(n) = limit {
            steps.truncate(n);
        }

        Ok(steps)
    }

    pub fn diff_refs(
        &self,
        from_ref: Option<&str>,
        to_ref: Option<&str>,
    ) -> Result<(DiffSummary, Vec<FileDiff>)> {
        let state = self.state()?;
        let snap_store = self.snapshot_store(&state);

        let from_id = self.resolve_ref(from_ref.unwrap_or("HEAD"))?;
        let from_step = self.load_step(from_id)?;
        let from_snap = snap_store.load_snapshot(&from_step.post_snapshot)?;

        let to_snap = match to_ref {
            Some(r) => {
                let to_id = self.resolve_ref(r)?;
                let to_step = self.load_step(to_id)?;
                snap_store.load_snapshot(&to_step.post_snapshot)?
            }
            None => snap_store.scan_workspace()?,
        };

        let summary = snap_store.diff_snapshots(&from_snap, &to_snap)?;
        let file_diffs = snap_store.unified_diff(&from_snap, &to_snap, None)?;
        Ok((summary, file_diffs))
    }

    pub fn unified_diff_for_step(
        &self,
        step_id: u64,
        path_filter: Option<&str>,
    ) -> Result<Vec<FileDiff>> {
        let state = self.state()?;
        let snap_store = self.snapshot_store(&state);
        let step = self.load_step(step_id)?;
        let pre = snap_store.load_snapshot(&step.pre_snapshot)?;
        let post = snap_store.load_snapshot(&step.post_snapshot)?;
        snap_store.unified_diff(&pre, &post, path_filter)
    }

    pub fn undo(&mut self, dry_run: bool, force: bool) -> Result<UndoOutcome> {
        let state = self.state()?;
        let Some(head_id) = state.branches.get(&state.active_branch).copied().flatten() else {
            return Err(TimeLoopError::NothingToUndo);
        };
        let head_step = self.load_step(head_id)?;
        let Some(parent_id) = head_step.parent_id else {
            return Err(TimeLoopError::NothingToUndo);
        };

        let snap_store = self.snapshot_store(&state);
        let head_post_snap = snap_store.load_snapshot(&head_step.post_snapshot)?;
        let live_snap = snap_store.scan_workspace()?;
        let dirty = !snap_store
            .diff_snapshots(&head_post_snap, &live_snap)?
            .is_empty();

        let safety_checkpoint_id = if dirty && !force && !dry_run {
            let cp = self.checkpoint(
                Some(format!("Safety checkpoint before undoing step #{head_id}")),
                None,
                StepKind::SafetyCheckpoint,
            )?;
            Some(cp.id)
        } else {
            None
        };

        let target_snap = snap_store.load_snapshot(&head_step.pre_snapshot)?;
        let applied_diff = snap_store.restore(&target_snap, dry_run)?;

        if !dry_run {
            let mut updated_state = self.state()?;
            updated_state
                .branches
                .insert(updated_state.active_branch.clone(), Some(parent_id));
            self.save_state(&updated_state)?;
        }

        Ok(UndoOutcome {
            undone_step_id: head_step.id,
            new_head_step_id: Some(parent_id),
            safety_checkpoint_id,
            applied_diff,
            dry_run,
        })
    }

    pub fn rewind(
        &mut self,
        reference: &str,
        before: bool,
        dry_run: bool,
        force: bool,
    ) -> Result<RewindOutcome> {
        let state = self.state()?;
        let target_step_id = self.resolve_ref(reference)?;
        let target_step = self.load_step(target_step_id)?;
        let target_snapshot_id = if before {
            target_step.pre_snapshot.clone()
        } else {
            target_step.post_snapshot.clone()
        };

        let snap_store = self.snapshot_store(&state);
        let dirty = self.is_workspace_dirty(&state, &snap_store)?;
        let safety_checkpoint_id = if dirty && !force && !dry_run {
            let cp = self.checkpoint(
                Some(format!("Safety checkpoint before rewinding to {reference}")),
                None,
                StepKind::SafetyCheckpoint,
            )?;
            Some(cp.id)
        } else {
            None
        };

        let target_snap = snap_store.load_snapshot(&target_snapshot_id)?;
        let applied_diff = snap_store.restore(&target_snap, dry_run)?;

        if !dry_run {
            let new_head = if before {
                target_step.parent_id.unwrap_or(target_step.id)
            } else {
                target_step.id
            };
            let mut updated_state = self.state()?;
            updated_state
                .branches
                .insert(updated_state.active_branch.clone(), Some(new_head));
            self.save_state(&updated_state)?;
        }

        Ok(RewindOutcome {
            target_step_id: target_step.id,
            target_snapshot_id,
            safety_checkpoint_id,
            applied_diff,
            dry_run,
        })
    }

    pub fn list_branches(&self) -> Result<Vec<(String, Option<u64>, bool)>> {
        let state = self.state()?;
        Ok(state
            .branches
            .iter()
            .map(|(name, head)| (name.clone(), *head, name == &state.active_branch))
            .collect())
    }

    pub fn create_branch(
        &mut self,
        name: &str,
        at_ref: Option<&str>,
        switch: bool,
    ) -> Result<Option<u64>> {
        validate_branch_name(name)?;

        let mut state = self.state()?;
        if state.branches.contains_key(name) {
            return Err(TimeLoopError::BranchAlreadyExists(name.to_string()));
        }

        let current_head = state.branches.get(&state.active_branch).copied().flatten();
        let target_head = match at_ref {
            Some(r) => Some(self.resolve_ref(r)?),
            None => current_head,
        };

        if switch && target_head != current_head {
            if let Some(target_id) = target_head {
                let snap_store = self.snapshot_store(&state);
                if self.is_workspace_dirty(&state, &snap_store)? {
                    self.checkpoint(
                        Some(format!(
                            "Safety checkpoint before creating and switching to branch '{name}'"
                        )),
                        None,
                        StepKind::SafetyCheckpoint,
                    )?;
                    state = self.state()?;
                }
                let target_step = self.load_step(target_id)?;
                let target_snap = snap_store.load_snapshot(&target_step.post_snapshot)?;
                snap_store.restore(&target_snap, false)?;
            }
        }

        state.branches.insert(name.to_string(), target_head);
        if switch {
            state.active_branch = name.to_string();
        }
        self.save_state(&state)?;

        Ok(target_head)
    }

    pub fn delete_branch(&mut self, name: &str) -> Result<()> {
        let mut state = self.state()?;
        if state.active_branch == name {
            return Err(TimeLoopError::CannotDeleteActiveBranch(name.to_string()));
        }
        if state.branches.remove(name).is_none() {
            return Err(TimeLoopError::BranchNotFound(name.to_string()));
        }
        self.save_state(&state)?;
        Ok(())
    }

    pub fn checkout(
        &mut self,
        branch_name: &str,
        dry_run: bool,
        force: bool,
    ) -> Result<RewindOutcome> {
        let state = self.state()?;
        let Some(&target_head_opt) = state.branches.get(branch_name) else {
            return Err(TimeLoopError::BranchNotFound(branch_name.to_string()));
        };
        let target_step_id = target_head_opt.ok_or_else(|| {
            TimeLoopError::InvalidRef(format!("branch '{branch_name}' has no steps"))
        })?;
        let target_step = self.load_step(target_step_id)?;
        let target_snapshot_id = target_step.post_snapshot.clone();

        let snap_store = self.snapshot_store(&state);
        let dirty = self.is_workspace_dirty(&state, &snap_store)?;
        let safety_checkpoint_id = if dirty && !force && !dry_run {
            let cp = self.checkpoint(
                Some(format!(
                    "Safety checkpoint before switching to branch '{branch_name}'"
                )),
                None,
                StepKind::SafetyCheckpoint,
            )?;
            Some(cp.id)
        } else {
            None
        };

        let target_snap = snap_store.load_snapshot(&target_snapshot_id)?;
        let applied_diff = snap_store.restore(&target_snap, dry_run)?;

        if !dry_run {
            let mut updated_state = self.state()?;
            updated_state.active_branch = branch_name.to_string();
            self.save_state(&updated_state)?;
        }

        Ok(RewindOutcome {
            target_step_id,
            target_snapshot_id,
            safety_checkpoint_id,
            applied_diff,
            dry_run,
        })
    }

    pub fn gc(&self) -> Result<GcOutcome> {
        let state = self.state()?;
        let snap_store = self.snapshot_store(&state);
        let (total_blobs_before, _) = snap_store.blob_stats()?;

        let steps = self.load_all_steps()?;
        let mut referenced_snapshots = HashSet::new();
        for step in &steps {
            referenced_snapshots.insert(step.pre_snapshot.clone());
            referenced_snapshots.insert(step.post_snapshot.clone());
        }

        let mut keep_shas = HashSet::new();
        for snap_id in referenced_snapshots {
            let snap = snap_store.load_snapshot(&snap_id)?;
            for entry in snap.files.values() {
                if let Some(ref sha) = entry.sha256 {
                    keep_shas.insert(sha.clone());
                }
            }
        }

        let (deleted_blobs, bytes_freed) = snap_store.prune_unreferenced_blobs(&keep_shas)?;
        let (remaining_blobs, remaining_bytes) = snap_store.blob_stats()?;

        Ok(GcOutcome {
            total_blobs_before,
            deleted_blobs,
            bytes_freed,
            remaining_blobs,
            remaining_bytes,
        })
    }

    fn state_path(&self) -> PathBuf {
        self.timeloop_dir.join("state.json")
    }

    fn steps_dir(&self) -> PathBuf {
        self.timeloop_dir.join("steps")
    }

    fn step_path(&self, id: u64) -> PathBuf {
        self.steps_dir().join(format!("{id}.json"))
    }

    fn save_step(&self, step: &Step) -> Result<()> {
        fs::create_dir_all(self.steps_dir())?;
        let json = serde_json::to_vec_pretty(step)?;
        atomic_write_file(&self.step_path(step.id), &json)
    }

    fn snapshot_store(&self, state: &RepoState) -> SnapshotStore {
        SnapshotStore::new(
            &self.timeloop_dir,
            &self.work_root,
            state.config.max_file_size_bytes,
        )
    }

    fn is_workspace_dirty(&self, state: &RepoState, snap_store: &SnapshotStore) -> Result<bool> {
        let Some(head_id) = state.branches.get(&state.active_branch).copied().flatten() else {
            return Ok(false);
        };
        let head_step = self.load_step(head_id)?;
        let head_snap = snap_store.load_snapshot(&head_step.post_snapshot)?;
        let live_snap = snap_store.scan_workspace()?;
        let diff = snap_store.diff_snapshots(&head_snap, &live_snap)?;
        Ok(!diff.is_empty())
    }

    fn walk_parents(&self, start_id: u64, steps_back: usize, reference: &str) -> Result<u64> {
        let mut current_id = start_id;
        for _ in 0..steps_back {
            let step = self.load_step(current_id)?;
            current_id = step
                .parent_id
                .ok_or_else(|| TimeLoopError::InvalidRef(reference.to_string()))?;
        }
        Ok(current_id)
    }
}

fn validate_branch_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name == "HEAD"
        || name.starts_with('-')
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.contains("..")
        || name.chars().any(char::is_whitespace)
    {
        return Err(TimeLoopError::InvalidRef(format!(
            "invalid branch name: '{name}'"
        )));
    }
    Ok(())
}

fn step_matches_grep(step: &Step, needle_lower: &str) -> bool {
    let field_matches =
        |opt: Option<&str>| opt.is_some_and(|s| s.to_lowercase().contains(needle_lower));

    field_matches(step.command.as_deref())
        || field_matches(step.note.as_deref())
        || field_matches(step.tag.as_deref())
        || step.stdout.to_lowercase().contains(needle_lower)
        || step.stderr.to_lowercase().contains(needle_lower)
        || step
            .diff
            .changes
            .iter()
            .any(|c| c.path.to_lowercase().contains(needle_lower))
}

fn next_temp_path(parent: &Path) -> PathBuf {
    let seq = STORE_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    parent.join(format!(".timeloop-tmp-{pid}-{seq}"))
}

fn create_unique_temp_file(parent: &Path) -> Result<(PathBuf, File)> {
    for _ in 0..64 {
        let candidate = next_temp_path(parent);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(TimeLoopError::Io(err)),
        }
    }
    Err(TimeLoopError::Other(
        "failed to create unique temporary file".to_string(),
    ))
}

fn atomic_write_file(dest: &Path, bytes: &[u8]) -> Result<()> {
    let parent = dest.parent().ok_or_else(|| {
        TimeLoopError::Other(format!("path has no parent directory: {}", dest.display()))
    })?;
    let (tmp_path, mut file) = create_unique_temp_file(parent)?;

    let res = (|| -> Result<()> {
        file.write_all(bytes)?;
        file.flush()?;
        drop(file);
        fs::rename(&tmp_path, dest)?;
        Ok(())
    })();

    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FileChangeKind;
    use tempfile::TempDir;

    fn init_workspace() -> (TempDir, TimeLoopStore) {
        let temp = TempDir::new().expect("tempdir");
        fs::write(temp.path().join("app.txt"), "v0\n").expect("write initial file");
        let (store, step0) = TimeLoopStore::init(temp.path()).expect("init");
        assert_eq!(step0.id, 0);
        assert_eq!(step0.kind, StepKind::Init);
        assert_eq!(step0.parent_id, None);
        assert_eq!(step0.pre_snapshot, "snap-0-post");
        assert_eq!(step0.post_snapshot, "snap-0-post");
        assert!(step0.diff.is_empty());
        (temp, store)
    }

    #[test]
    fn init_open_and_open_or_init() {
        let temp = TempDir::new().expect("tempdir");
        let nested = temp.path().join("a/b/c");
        fs::create_dir_all(&nested).expect("mkdir nested");

        assert!(matches!(
            TimeLoopStore::open(&nested),
            Err(TimeLoopError::NotInitialized)
        ));

        let (store, created) = TimeLoopStore::open_or_init(temp.path()).expect("open_or_init");
        assert!(created);
        assert_eq!(
            store.work_root(),
            fs::canonicalize(temp.path()).expect("canonical")
        );

        let err = TimeLoopStore::init(temp.path()).unwrap_err();
        assert!(matches!(err, TimeLoopError::AlreadyInitialized(_)));

        let opened = TimeLoopStore::open(&nested).expect("open from nested");
        assert_eq!(opened.work_root(), store.work_root());

        let (reopened, created_again) =
            TimeLoopStore::open_or_init(&nested).expect("open_or_init existing");
        assert!(!created_again);
        assert_eq!(reopened.work_root(), store.work_root());

        let state = reopened.state().expect("state");
        assert_eq!(state.active_branch, "main");
        assert_eq!(state.next_step_id, 1);
        assert_eq!(state.branches.get("main"), Some(&Some(0)));
    }

    #[test]
    fn run_command_captures_nonzero_exit_and_diff() {
        let (temp, mut store) = init_workspace();

        let step1 = store
            .run_command(
                vec!["echo ok > created.txt && echo failing 1>&2 && exit 7".to_string()],
                true,
                temp.path(),
                Some("first-run".to_string()),
                false,
            )
            .expect("run nonzero");

        assert_eq!(step1.id, 1);
        assert_eq!(step1.parent_id, Some(0));
        assert_eq!(step1.kind, StepKind::Run);
        assert_eq!(step1.exit_code, Some(7));
        assert_eq!(step1.tag.as_deref(), Some("first-run"));
        assert!(step1.stderr.contains("failing"));
        assert_eq!(step1.diff.added, 1);
        assert_eq!(step1.diff.changes[0].path, "created.txt");
        assert_eq!(step1.diff.changes[0].kind, FileChangeKind::Added);

        let diffs = store
            .unified_diff_for_step(1, None)
            .expect("unified diff for step 1");
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].path, "created.txt");
        assert!(diffs[0].unified.contains("+ok"));

        let status = store.status().expect("status");
        assert_eq!(status.head_step, Some(1));
        assert_eq!(status.total_steps, 2);
        assert!(status.dirty_diff.is_empty());
    }

    #[test]
    fn resolve_ref_supports_head_ancestors_ids_branches_and_tags() {
        let (temp, mut store) = init_workspace();

        let s1 = store
            .run_command(
                vec!["echo v1 > app.txt".to_string()],
                true,
                temp.path(),
                Some("release".to_string()),
                false,
            )
            .expect("s1");
        let s2 = store
            .run_command(
                vec!["echo v2 > app.txt".to_string()],
                true,
                temp.path(),
                Some("release".to_string()),
                false,
            )
            .expect("s2");
        let s3 = store
            .run_command(
                vec!["echo v3 > app.txt".to_string()],
                true,
                temp.path(),
                Some("latest".to_string()),
                false,
            )
            .expect("s3");

        assert_eq!(s1.id, 1);
        assert_eq!(s2.id, 2);
        assert_eq!(s3.id, 3);

        assert_eq!(store.resolve_ref("HEAD").unwrap(), 3);
        assert_eq!(store.resolve_ref("HEAD^").unwrap(), 2);
        assert_eq!(store.resolve_ref("HEAD^^").unwrap(), 1);
        assert_eq!(store.resolve_ref("HEAD~0").unwrap(), 3);
        assert_eq!(store.resolve_ref("HEAD~1").unwrap(), 2);
        assert_eq!(store.resolve_ref("HEAD~2").unwrap(), 1);
        assert_eq!(store.resolve_ref("HEAD~3").unwrap(), 0);
        assert!(matches!(
            store.resolve_ref("HEAD~4"),
            Err(TimeLoopError::InvalidRef(_))
        ));

        assert_eq!(store.resolve_ref("#1").unwrap(), 1);
        assert_eq!(store.resolve_ref("2").unwrap(), 2);
        assert_eq!(store.resolve_ref("main").unwrap(), 3);
        // Latest step with tag "release" is #2, not #1.
        assert_eq!(store.resolve_ref("release").unwrap(), 2);
        assert_eq!(store.resolve_ref("latest").unwrap(), 3);

        assert!(matches!(
            store.resolve_ref("does-not-exist"),
            Err(TimeLoopError::InvalidRef(_))
        ));
        assert!(matches!(
            store.resolve_ref("#999"),
            Err(TimeLoopError::InvalidRef(_))
        ));
    }

    #[test]
    fn undo_and_dirty_workspace_safety_checkpoint_recovery() {
        let (temp, mut store) = init_workspace();

        // Nothing to undo at step #0.
        assert!(matches!(
            store.undo(false, false),
            Err(TimeLoopError::NothingToUndo)
        ));

        store
            .run_command(
                vec!["echo step1 > app.txt".to_string()],
                true,
                temp.path(),
                None,
                false,
            )
            .expect("step 1");

        // Dirty the workspace manually before undoing.
        fs::write(temp.path().join("app.txt"), "uncommitted manual edit\n").unwrap();
        fs::write(temp.path().join("scratch.txt"), "keep me safe\n").unwrap();

        let status_before = store.status().expect("dirty status");
        assert!(!status_before.dirty_diff.is_empty());

        let outcome = store
            .undo(false, false)
            .expect("undo with safety checkpoint");
        assert_eq!(outcome.undone_step_id, 1);
        assert_eq!(outcome.new_head_step_id, Some(0));
        assert!(!outcome.dry_run);
        let cp_id = outcome
            .safety_checkpoint_id
            .expect("safety checkpoint created");

        // Workspace reverted to step #0 state.
        assert_eq!(
            fs::read_to_string(temp.path().join("app.txt")).unwrap(),
            "v0\n"
        );
        assert!(!temp.path().join("scratch.txt").exists());
        assert_eq!(store.resolve_ref("HEAD").unwrap(), 0);

        // Safety checkpoint step exists in --all log and can restore lost edits.
        let cp_step = store.load_step(cp_id).expect("load safety checkpoint");
        assert_eq!(cp_step.kind, StepKind::SafetyCheckpoint);

        let all_log = store.log(None, true, None, None).expect("all log");
        assert!(all_log.iter().any(|s| s.id == cp_id));

        store
            .rewind(&format!("#{cp_id}"), false, false, true)
            .expect("recover from safety checkpoint");
        assert_eq!(
            fs::read_to_string(temp.path().join("app.txt")).unwrap(),
            "uncommitted manual edit\n"
        );
        assert_eq!(
            fs::read_to_string(temp.path().join("scratch.txt")).unwrap(),
            "keep me safe\n"
        );
    }

    #[test]
    fn rewind_before_and_dry_run() {
        let (temp, mut store) = init_workspace();

        store
            .run_command(
                vec!["echo step1 > app.txt && echo one > one.txt".to_string()],
                true,
                temp.path(),
                Some("s1".to_string()),
                false,
            )
            .expect("s1");
        store
            .run_command(
                vec!["echo step2 > app.txt && echo two > two.txt".to_string()],
                true,
                temp.path(),
                Some("s2".to_string()),
                false,
            )
            .expect("s2");

        // Dry run before #2 should not change files or HEAD.
        let dry = store
            .rewind("#2", true, true, false)
            .expect("dry run rewind");
        assert!(dry.dry_run);
        assert_eq!(dry.target_step_id, 2);
        assert_eq!(dry.target_snapshot_id, "step-2-pre");
        assert_eq!(dry.safety_checkpoint_id, None);
        assert_eq!(store.resolve_ref("HEAD").unwrap(), 2);
        assert!(temp.path().join("two.txt").exists());

        // Real rewind --before #2 restores pre_snapshot of #2 and moves HEAD to #1.
        let real = store.rewind("#2", true, false, false).expect("real rewind");
        assert!(!real.dry_run);
        assert_eq!(real.target_step_id, 2);
        assert_eq!(real.target_snapshot_id, "step-2-pre");
        assert_eq!(store.resolve_ref("HEAD").unwrap(), 1);
        assert!(!temp.path().join("two.txt").exists());
        assert!(temp.path().join("one.txt").exists());
        assert_eq!(
            fs::read_to_string(temp.path().join("app.txt")).unwrap(),
            "step1\n"
        );
    }

    #[test]
    fn branches_and_checkout_switch_timelines() {
        let (temp, mut store) = init_workspace();

        store
            .run_command(
                vec!["echo base > app.txt".to_string()],
                true,
                temp.path(),
                None,
                false,
            )
            .expect("base");

        // Create branch 'experiment' and switch to it.
        let exp_head = store
            .create_branch("experiment", None, true)
            .expect("create experiment");
        assert_eq!(exp_head, Some(1));

        store
            .run_command(
                vec!["echo exp > app.txt && echo exp_only > exp.txt".to_string()],
                true,
                temp.path(),
                None,
                false,
            )
            .expect("exp step");

        // Switch back to main: exp.txt disappears, app.txt reverts to 'base\n'.
        let co_main = store.checkout("main", false, false).expect("checkout main");
        assert_eq!(co_main.target_step_id, 1);
        assert!(!temp.path().join("exp.txt").exists());
        assert_eq!(
            fs::read_to_string(temp.path().join("app.txt")).unwrap(),
            "base\n"
        );

        // Advance main independently.
        store
            .run_command(
                vec!["echo main2 > app.txt && echo main_only > main.txt".to_string()],
                true,
                temp.path(),
                None,
                false,
            )
            .expect("main step");

        // Switch back to experiment: main.txt disappears, exp.txt returns.
        let co_exp = store
            .checkout("experiment", false, false)
            .expect("checkout experiment");
        assert_eq!(co_exp.target_step_id, 2);
        assert!(temp.path().join("exp.txt").exists());
        assert!(!temp.path().join("main.txt").exists());
        assert_eq!(
            fs::read_to_string(temp.path().join("app.txt")).unwrap(),
            "exp\n"
        );

        // Branch validation and deletion rules.
        assert!(matches!(
            store.create_branch("bad/name", None, false),
            Err(TimeLoopError::InvalidRef(_))
        ));
        assert!(matches!(
            store.create_branch("-bad", None, false),
            Err(TimeLoopError::InvalidRef(_))
        ));
        assert!(matches!(
            store.delete_branch("experiment"),
            Err(TimeLoopError::CannotDeleteActiveBranch(_))
        ));
        store.delete_branch("main").expect("delete inactive branch");

        let branches = store.list_branches().expect("list branches");
        assert_eq!(branches, vec![("experiment".to_string(), Some(2), true)]);
    }

    #[test]
    fn log_grep_diff_refs_and_gc_prune_unreferenced_blobs() {
        let (temp, mut store) = init_workspace();

        store
            .run_command(
                vec!["echo alpha > alpha.txt".to_string()],
                true,
                temp.path(),
                Some("tag-alpha".to_string()),
                false,
            )
            .expect("alpha");
        store
            .checkpoint(
                Some("Saved Beta milestone".to_string()),
                Some("tag-beta".to_string()),
                StepKind::Checkpoint,
            )
            .expect("beta checkpoint");

        // diff_refs between #0 and #1
        let (summary, file_diffs) = store
            .diff_refs(Some("#0"), Some("#1"))
            .expect("diff_refs #0..#1");
        assert_eq!(summary.added, 1);
        assert_eq!(file_diffs.len(), 1);
        assert_eq!(file_diffs[0].path, "alpha.txt");

        // log filtering via grep across command, note, tag, path
        let by_note = store
            .log(None, false, None, Some("BETA"))
            .expect("grep note");
        assert_eq!(by_note.len(), 1);
        assert_eq!(by_note[0].id, 2);

        let by_path = store
            .log(None, false, Some(1), Some("alpha.txt"))
            .expect("grep path");
        assert_eq!(by_path.len(), 1);
        assert_eq!(by_path[0].id, 1);

        // Write an unreferenced blob into .timeloop/objects/deadbeef...
        let snap_store = SnapshotStore::new(
            store.timeloop_dir(),
            store.work_root(),
            crate::model::DEFAULT_MAX_FILE_SIZE_BYTES,
        );
        let orphan_snap = snap_store.capture("orphan-unreferenced").unwrap();
        let _ = orphan_snap;
        // Manually create an unreferenced blob file.
        let orphan_dir = store.timeloop_dir().join("objects").join("aa");
        fs::create_dir_all(&orphan_dir).unwrap();
        let orphan_blob =
            orphan_dir.join("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        fs::write(&orphan_blob, b"dead-blob-payload").unwrap();

        let gc_res = store.gc().expect("gc");
        assert_eq!(gc_res.deleted_blobs, 1);
        assert_eq!(gc_res.bytes_freed, b"dead-blob-payload".len() as u64);
        assert!(!orphan_blob.exists());
        assert_eq!(gc_res.remaining_blobs, gc_res.total_blobs_before - 1);

        // Referenced blobs remain intact.
        let status = store.status().expect("status after gc");
        assert_eq!(status.blob_count, gc_res.remaining_blobs);
    }
}
