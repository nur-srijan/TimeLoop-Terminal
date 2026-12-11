use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use similar::TextDiff;

use crate::error::{Result, TimeLoopError};
use crate::model::{DiffSummary, FileChange, FileChangeKind, FileEntry, Snapshot};

const BUILTIN_IGNORES: &[&str] = &[
    ".timeloop",
    ".git",
    "target",
    "node_modules",
    ".venv",
    "__pycache__",
    ".DS_Store",
];

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileDiff {
    pub path: String,
    pub kind: FileChangeKind,
    pub binary: bool,
    pub unified: String,
}

#[derive(Debug, Clone)]
pub struct SnapshotStore {
    timeloop_dir: PathBuf,
    work_root: PathBuf,
    max_file_size_bytes: u64,
}

impl SnapshotStore {
    pub fn new(
        timeloop_dir: impl Into<PathBuf>,
        work_root: impl Into<PathBuf>,
        max_file_size_bytes: u64,
    ) -> Self {
        Self {
            timeloop_dir: timeloop_dir.into(),
            work_root: work_root.into(),
            max_file_size_bytes,
        }
    }

    pub fn timeloop_dir(&self) -> &Path {
        &self.timeloop_dir
    }

    pub fn work_root(&self) -> &Path {
        &self.work_root
    }

    pub fn max_file_size_bytes(&self) -> u64 {
        self.max_file_size_bytes
    }

    pub fn capture(&self, snapshot_id: &str) -> Result<Snapshot> {
        validate_snapshot_id(snapshot_id)?;
        fs::create_dir_all(self.objects_dir())?;
        fs::create_dir_all(self.snapshots_dir())?;

        let (files, skipped_large_files) = self.walk_workspace(true)?;
        let snapshot = Snapshot {
            id: snapshot_id.to_string(),
            created_at: Utc::now(),
            files,
            skipped_large_files,
        };

        let json = serde_json::to_vec_pretty(&snapshot)?;
        atomic_write_file(&self.snapshot_path(snapshot_id), &json, None)?;
        Ok(snapshot)
    }

    pub fn scan_workspace(&self) -> Result<Snapshot> {
        let (files, skipped_large_files) = self.walk_workspace(false)?;
        Ok(Snapshot {
            id: "live".to_string(),
            created_at: Utc::now(),
            files,
            skipped_large_files,
        })
    }

    pub fn load_snapshot(&self, id: &str) -> Result<Snapshot> {
        validate_snapshot_id(id)?;
        let bytes = fs::read(self.snapshot_path(id))?;
        let snapshot = serde_json::from_slice(&bytes)?;
        Ok(snapshot)
    }

    pub fn read_blob(&self, sha256: &str) -> Result<Vec<u8>> {
        let path = self.blob_path(sha256)?;
        let bytes = fs::read(path)?;
        Ok(bytes)
    }

    pub fn diff_snapshots(&self, from: &Snapshot, to: &Snapshot) -> Result<DiffSummary> {
        let mut all_paths: BTreeSet<&str> = BTreeSet::new();
        for path in from.files.keys() {
            all_paths.insert(path.as_str());
        }
        for path in to.files.keys() {
            all_paths.insert(path.as_str());
        }

        let mut summary = DiffSummary::default();

        for path in all_paths {
            match (from.files.get(path), to.files.get(path)) {
                (None, Some(new_entry)) => {
                    let binary = self.entry_is_binary(to, path, new_entry);
                    summary.added += 1;
                    summary.changes.push(FileChange {
                        path: path.to_string(),
                        kind: FileChangeKind::Added,
                        old_size: None,
                        new_size: Some(new_entry.size),
                        binary,
                    });
                }
                (Some(old_entry), None) => {
                    let binary = self.entry_is_binary(from, path, old_entry);
                    summary.deleted += 1;
                    summary.changes.push(FileChange {
                        path: path.to_string(),
                        kind: FileChangeKind::Deleted,
                        old_size: Some(old_entry.size),
                        new_size: None,
                        binary,
                    });
                }
                (Some(old_entry), Some(new_entry)) if old_entry != new_entry => {
                    let binary = self.entry_is_binary(from, path, old_entry)
                        || self.entry_is_binary(to, path, new_entry);
                    summary.modified += 1;
                    summary.changes.push(FileChange {
                        path: path.to_string(),
                        kind: FileChangeKind::Modified,
                        old_size: Some(old_entry.size),
                        new_size: Some(new_entry.size),
                        binary,
                    });
                }
                _ => {}
            }
        }

        Ok(summary)
    }

    pub fn unified_diff(
        &self,
        from: &Snapshot,
        to: &Snapshot,
        path_filter: Option<&str>,
    ) -> Result<Vec<FileDiff>> {
        let normalized_filter = path_filter.map(normalize_filter);
        let mut all_paths: BTreeSet<&str> = BTreeSet::new();
        for path in from.files.keys() {
            all_paths.insert(path.as_str());
        }
        for path in to.files.keys() {
            all_paths.insert(path.as_str());
        }

        let mut diffs = Vec::new();

        for path in all_paths {
            if let Some(ref filter) = normalized_filter {
                if !matches_filter(path, filter) {
                    continue;
                }
            }

            let (kind, old_entry, new_entry) = match (from.files.get(path), to.files.get(path)) {
                (None, Some(new_e)) => (FileChangeKind::Added, None, Some(new_e)),
                (Some(old_e), None) => (FileChangeKind::Deleted, Some(old_e), None),
                (Some(old_e), Some(new_e)) if old_e != new_e => {
                    (FileChangeKind::Modified, Some(old_e), Some(new_e))
                }
                _ => continue,
            };

            let old_bytes = match old_entry {
                Some(entry) => self.read_entry_bytes(from, path, entry)?,
                None => Vec::new(),
            };
            let new_bytes = match new_entry {
                Some(entry) => self.read_entry_bytes(to, path, entry)?,
                None => Vec::new(),
            };

            let binary = is_binary_bytes(&old_bytes) || is_binary_bytes(&new_bytes);
            let unified = if binary {
                format!("Binary files a/{path} and b/{path} differ\n")
            } else {
                let old_text = std::str::from_utf8(&old_bytes).unwrap_or("");
                let new_text = std::str::from_utf8(&new_bytes).unwrap_or("");
                TextDiff::from_lines(old_text, new_text)
                    .unified_diff()
                    .header(&format!("a/{path}"), &format!("b/{path}"))
                    .to_string()
            };

            diffs.push(FileDiff {
                path: path.to_string(),
                kind,
                binary,
                unified,
            });
        }

        Ok(diffs)
    }

    pub fn restore(&self, target: &Snapshot, dry_run: bool) -> Result<DiffSummary> {
        let live = self.scan_workspace()?;
        let summary = self.diff_snapshots(&live, target)?;

        if dry_run {
            return Ok(summary);
        }

        // First delete files present in live workspace but missing from target,
        // pruning empty parent directories up to work_root.
        for change in &summary.changes {
            if change.kind == FileChangeKind::Deleted {
                let abs_path = self.rel_to_abs(&change.path);
                if let Ok(meta) = fs::symlink_metadata(&abs_path) {
                    if meta.is_dir() && !meta.file_type().is_symlink() {
                        let _ = fs::remove_dir(&abs_path);
                    } else {
                        fs::remove_file(&abs_path)?;
                    }
                    self.prune_empty_parents(&abs_path);
                }
            }
        }

        // Next write/update added and modified files & symlinks atomically.
        for change in &summary.changes {
            if matches!(
                change.kind,
                FileChangeKind::Added | FileChangeKind::Modified
            ) {
                let entry = target.files.get(&change.path).ok_or_else(|| {
                    TimeLoopError::Other(format!(
                        "missing target entry for restored path '{}'",
                        change.path
                    ))
                })?;
                let dest = self.rel_to_abs(&change.path);
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)?;
                }

                if let Some(ref link_target) = entry.symlink_target {
                    atomic_write_symlink(&dest, link_target)?;
                } else if let Some(ref sha) = entry.sha256 {
                    let bytes = self.read_blob(sha)?;
                    atomic_write_file(&dest, &bytes, entry.mode)?;
                } else {
                    return Err(TimeLoopError::Other(format!(
                        "snapshot entry '{}' has neither sha256 nor symlink_target",
                        change.path
                    )));
                }
            }
        }

        Ok(summary)
    }

    pub fn prune_unreferenced_blobs(&self, keep_shas: &HashSet<String>) -> Result<(usize, u64)> {
        let objects_dir = self.objects_dir();
        if !objects_dir.exists() {
            return Ok((0, 0));
        }

        let mut removed_count = 0usize;
        let mut freed_bytes = 0u64;

        for prefix_entry in fs::read_dir(&objects_dir)? {
            let prefix_entry = prefix_entry?;
            let prefix_path = prefix_entry.path();
            if !prefix_entry.file_type()?.is_dir() {
                continue;
            }
            let prefix_name = prefix_entry.file_name();
            let prefix_str = prefix_name.to_string_lossy();

            for blob_entry in fs::read_dir(&prefix_path)? {
                let blob_entry = blob_entry?;
                if !blob_entry.file_type()?.is_file() {
                    continue;
                }
                let file_name = blob_entry.file_name();
                let rest_str = file_name.to_string_lossy();
                if rest_str.starts_with('.') {
                    continue;
                }
                let sha = format!("{prefix_str}{rest_str}");
                if !keep_shas.contains(&sha) {
                    let size = blob_entry.metadata()?.len();
                    fs::remove_file(blob_entry.path())?;
                    removed_count += 1;
                    freed_bytes += size;
                }
            }

            // Clean up empty prefix directories.
            let _ = fs::remove_dir(&prefix_path);
        }

        Ok((removed_count, freed_bytes))
    }

    pub fn blob_stats(&self) -> Result<(usize, u64)> {
        let objects_dir = self.objects_dir();
        if !objects_dir.exists() {
            return Ok((0, 0));
        }

        let mut count = 0usize;
        let mut total_bytes = 0u64;

        for prefix_entry in fs::read_dir(&objects_dir)? {
            let prefix_entry = prefix_entry?;
            if !prefix_entry.file_type()?.is_dir() {
                continue;
            }
            for blob_entry in fs::read_dir(prefix_entry.path())? {
                let blob_entry = blob_entry?;
                if !blob_entry.file_type()?.is_file() {
                    continue;
                }
                if blob_entry.file_name().to_string_lossy().starts_with('.') {
                    continue;
                }
                count += 1;
                total_bytes += blob_entry.metadata()?.len();
            }
        }

        Ok((count, total_bytes))
    }

    fn objects_dir(&self) -> PathBuf {
        self.timeloop_dir.join("objects")
    }

    fn snapshots_dir(&self) -> PathBuf {
        self.timeloop_dir.join("snapshots")
    }

    fn snapshot_path(&self, id: &str) -> PathBuf {
        self.snapshots_dir().join(format!("{id}.json"))
    }

    fn blob_path(&self, sha256: &str) -> Result<PathBuf> {
        if sha256.len() < 3
            || sha256.contains('/')
            || sha256.contains('\\')
            || !sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(TimeLoopError::InvalidRef(format!(
                "invalid blob sha256: {sha256}"
            )));
        }
        let (prefix, rest) = sha256.split_at(2);
        Ok(self.objects_dir().join(prefix).join(rest))
    }

    fn rel_to_abs(&self, rel: &str) -> PathBuf {
        let mut path = self.work_root.clone();
        for part in rel.split('/') {
            if !part.is_empty() {
                path.push(part);
            }
        }
        path
    }

    fn prune_empty_parents(&self, file_path: &Path) {
        let mut current = file_path.parent();
        while let Some(dir) = current {
            if dir == self.work_root || !dir.starts_with(&self.work_root) {
                break;
            }
            if fs::remove_dir(dir).is_err() {
                break;
            }
            current = dir.parent();
        }
    }

    fn walk_workspace(
        &self,
        persist_blobs: bool,
    ) -> Result<(BTreeMap<String, FileEntry>, Vec<String>)> {
        let timeloop_dir = self.timeloop_dir.clone();
        let in_git_repo = self.work_root.ancestors().any(|p| p.join(".git").exists());

        let mut builder = WalkBuilder::new(&self.work_root);
        builder
            .hidden(false)
            .git_ignore(true)
            .git_global(true)
            .git_exclude(true)
            .require_git(in_git_repo)
            .add_custom_ignore_filename(".timeloopignore")
            .follow_links(false)
            .filter_entry(move |entry| {
                if entry.depth() == 0 {
                    return true;
                }
                if entry.path() == timeloop_dir {
                    return false;
                }
                if let Some(name) = entry.file_name().to_str() {
                    if BUILTIN_IGNORES.contains(&name) {
                        return false;
                    }
                }
                true
            });

        let mut files = BTreeMap::new();
        let mut skipped_large_files = Vec::new();

        for result in builder.build() {
            let entry = result.map_err(|err| {
                let msg = err.to_string();
                match err.into_io_error() {
                    Some(io_err) => TimeLoopError::Io(io_err),
                    None => TimeLoopError::Other(msg),
                }
            })?;

            if entry.depth() == 0 {
                continue;
            }

            let Some(ft) = entry.file_type() else {
                continue;
            };

            let rel_path = entry
                .path()
                .strip_prefix(&self.work_root)
                .map_err(|err| TimeLoopError::Other(err.to_string()))?;
            let rel = normalize_rel_path(rel_path);
            if rel.is_empty() {
                continue;
            }

            if ft.is_symlink() {
                let target = fs::read_link(entry.path())?;
                let target_lossy = target.to_string_lossy().into_owned();
                let size = target_lossy.len() as u64;
                files.insert(
                    rel,
                    FileEntry {
                        sha256: None,
                        size,
                        mode: None,
                        symlink_target: Some(target_lossy),
                    },
                );
            } else if ft.is_file() {
                let meta = fs::symlink_metadata(entry.path())?;
                let size = meta.len();
                if size > self.max_file_size_bytes {
                    skipped_large_files.push(rel);
                    continue;
                }

                let bytes = fs::read(entry.path())?;
                let mut hasher = Sha256::new();
                hasher.update(&bytes);
                let sha_hex = hex::encode(hasher.finalize());

                if persist_blobs {
                    self.write_blob_if_missing(&sha_hex, &bytes)?;
                }

                #[cfg(unix)]
                let mode = {
                    use std::os::unix::fs::PermissionsExt;
                    Some(meta.permissions().mode() & 0o7777)
                };
                #[cfg(not(unix))]
                let mode = None;

                files.insert(
                    rel,
                    FileEntry {
                        sha256: Some(sha_hex),
                        size,
                        mode,
                        symlink_target: None,
                    },
                );
            }
        }

        skipped_large_files.sort();
        Ok((files, skipped_large_files))
    }

    fn write_blob_if_missing(&self, sha256: &str, bytes: &[u8]) -> Result<()> {
        let dest = self.blob_path(sha256)?;
        if dest.exists() {
            return Ok(());
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        atomic_write_file(&dest, bytes, None)
    }

    fn entry_is_binary(&self, snap: &Snapshot, path: &str, entry: &FileEntry) -> bool {
        if entry.symlink_target.is_some() {
            return false;
        }
        let Some(ref sha) = entry.sha256 else {
            return false;
        };
        let bytes = if snap.id == "live" {
            fs::read(self.rel_to_abs(path)).or_else(|_| self.read_blob(sha))
        } else {
            self.read_blob(sha)
        };
        match bytes {
            Ok(data) => is_binary_bytes(&data),
            Err(_) => false,
        }
    }

    fn read_entry_bytes(&self, snap: &Snapshot, path: &str, entry: &FileEntry) -> Result<Vec<u8>> {
        if let Some(ref target) = entry.symlink_target {
            return Ok(format!("symlink -> {target}\n").into_bytes());
        }
        let Some(ref sha) = entry.sha256 else {
            return Ok(Vec::new());
        };
        if snap.id == "live" {
            match fs::read(self.rel_to_abs(path)) {
                Ok(bytes) => Ok(bytes),
                Err(_) => self.read_blob(sha),
            }
        } else {
            self.read_blob(sha)
        }
    }
}

fn validate_snapshot_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id == "."
        || id == ".."
        || id.contains('/')
        || id.contains('\\')
        || id.contains('\0')
    {
        return Err(TimeLoopError::InvalidRef(format!(
            "invalid snapshot id: '{id}'"
        )));
    }
    Ok(())
}

fn normalize_rel_path(rel: &Path) -> String {
    rel.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn normalize_filter(filter: &str) -> String {
    let replaced = filter.replace('\\', "/");
    let trimmed = replaced.trim_start_matches("./").trim_end_matches('/');
    if trimmed == "." {
        String::new()
    } else {
        trimmed.to_string()
    }
}

fn matches_filter(path: &str, filter: &str) -> bool {
    if filter.is_empty() {
        return true;
    }
    if path == filter {
        return true;
    }
    path.strip_prefix(filter)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn is_binary_bytes(bytes: &[u8]) -> bool {
    bytes.contains(&0) || std::str::from_utf8(bytes).is_err()
}

fn next_temp_path(parent: &Path) -> PathBuf {
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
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

fn atomic_write_file(dest: &Path, bytes: &[u8], mode: Option<u32>) -> Result<()> {
    let parent = dest.parent().ok_or_else(|| {
        TimeLoopError::Other(format!("path has no parent directory: {}", dest.display()))
    })?;
    let (tmp_path, mut file) = create_unique_temp_file(parent)?;

    let write_res = (|| -> Result<()> {
        file.write_all(bytes)?;
        file.flush()?;
        drop(file);
        #[cfg(unix)]
        if let Some(m) = mode {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(m))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        fs::rename(&tmp_path, dest)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

fn atomic_write_symlink(dest: &Path, link_target: &str) -> Result<()> {
    let parent = dest.parent().ok_or_else(|| {
        TimeLoopError::Other(format!("path has no parent directory: {}", dest.display()))
    })?;

    let mut tmp_path = None;
    for _ in 0..64 {
        let candidate = next_temp_path(parent);
        if fs::symlink_metadata(&candidate).is_err() {
            tmp_path = Some(candidate);
            break;
        }
    }
    let tmp_path = tmp_path.ok_or_else(|| {
        TimeLoopError::Other("failed to allocate unique temporary symlink path".to_string())
    })?;

    let res = (|| -> Result<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(link_target, &tmp_path)?;
        }
        #[cfg(windows)]
        {
            let target_abs = parent.join(link_target);
            if target_abs.is_dir() {
                std::os::windows::fs::symlink_dir(link_target, &tmp_path)?;
            } else {
                std::os::windows::fs::symlink_file(link_target, &tmp_path)?;
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = link_target;
            return Err(TimeLoopError::Other(
                "symlinks are not supported on this platform".to_string(),
            ));
        }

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
    use crate::model::DEFAULT_MAX_FILE_SIZE_BYTES;
    use tempfile::TempDir;

    fn make_store(temp: &TempDir, max_size: u64) -> SnapshotStore {
        let work_root = temp.path().to_path_buf();
        let timeloop_dir = work_root.join(".timeloop");
        SnapshotStore::new(timeloop_dir, work_root, max_size)
    }

    #[test]
    fn capture_and_deduplicate_blobs() {
        let temp = TempDir::new().unwrap();
        let store = make_store(&temp, DEFAULT_MAX_FILE_SIZE_BYTES);

        fs::write(temp.path().join("a.txt"), b"hello world\n").unwrap();
        fs::write(temp.path().join("b.txt"), b"hello world\n").unwrap();
        fs::create_dir_all(temp.path().join("sub")).unwrap();
        fs::write(temp.path().join("sub/c.txt"), b"different\n").unwrap();

        let snap1 = store.capture("snap-1").unwrap();
        assert_eq!(snap1.id, "snap-1");
        assert_eq!(snap1.files.len(), 3);
        assert_eq!(snap1.files["a.txt"].sha256, snap1.files["b.txt"].sha256);
        assert_ne!(snap1.files["a.txt"].sha256, snap1.files["sub/c.txt"].sha256);

        let (blob_count, total_bytes) = store.blob_stats().unwrap();
        assert_eq!(blob_count, 2);
        assert_eq!(
            total_bytes,
            ("hello world\n".len() + "different\n".len()) as u64
        );

        // Second capture with identical content writes zero new blobs.
        let snap2 = store.capture("snap-2").unwrap();
        assert_eq!(snap2.files, snap1.files);
        let (blob_count2, total_bytes2) = store.blob_stats().unwrap();
        assert_eq!(blob_count2, 2);
        assert_eq!(total_bytes2, total_bytes);

        let loaded = store.load_snapshot("snap-1").unwrap();
        assert_eq!(loaded, snap1);

        let sha = snap1.files["a.txt"].sha256.as_ref().unwrap();
        assert_eq!(store.read_blob(sha).unwrap(), b"hello world\n");
    }

    #[test]
    fn gitignore_timeloopignore_builtin_and_dotfiles() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let store = make_store(&temp, DEFAULT_MAX_FILE_SIZE_BYTES);

        fs::write(root.join(".gitignore"), "*.log\nignored_dir/\n").unwrap();
        fs::write(root.join(".timeloopignore"), "secret.txt\n").unwrap();
        fs::write(root.join(".editorconfig"), "root = true\n").unwrap();
        fs::create_dir_all(root.join(".github/workflows")).unwrap();
        fs::write(root.join(".github/workflows/ci.yml"), "name: CI\n").unwrap();

        // Ignored files
        fs::write(root.join("app.log"), "log data").unwrap();
        fs::write(root.join("secret.txt"), "top secret").unwrap();
        fs::create_dir_all(root.join("ignored_dir")).unwrap();
        fs::write(root.join("ignored_dir/file.txt"), "ignored").unwrap();

        // Built-in ignored dirs & files
        for dir in [
            ".timeloop",
            ".git",
            "target",
            "node_modules",
            ".venv",
            "__pycache__",
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
            fs::write(root.join(dir).join("junk.txt"), "junk").unwrap();
        }
        fs::write(root.join(".DS_Store"), "finder").unwrap();

        // Tracked file
        fs::write(root.join("main.rs"), "fn main() {}\n").unwrap();

        let snap = store.capture("snap-ignore").unwrap();
        assert!(snap.files.contains_key("main.rs"));
        assert!(snap.files.contains_key(".editorconfig"));
        assert!(snap.files.contains_key(".github/workflows/ci.yml"));
        assert!(snap.files.contains_key(".gitignore"));
        assert!(snap.files.contains_key(".timeloopignore"));

        assert!(!snap.files.contains_key("app.log"));
        assert!(!snap.files.contains_key("secret.txt"));
        assert!(!snap.files.contains_key("ignored_dir/file.txt"));
        assert!(!snap.files.contains_key(".DS_Store"));
        for dir in [
            ".timeloop",
            ".git",
            "target",
            "node_modules",
            ".venv",
            "__pycache__",
        ] {
            assert!(
                !snap.files.contains_key(&format!("{dir}/junk.txt")),
                "{dir}/junk.txt should be excluded"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_and_unix_mode_preservation() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let store = make_store(&temp, DEFAULT_MAX_FILE_SIZE_BYTES);

        let script = root.join("run.sh");
        fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let link = root.join("latest.sh");
        symlink("run.sh", &link).unwrap();

        let dangling = root.join("dangling");
        symlink("missing_target", &dangling).unwrap();

        let snap1 = store.capture("snap-perm").unwrap();
        assert_eq!(snap1.files["run.sh"].mode, Some(0o755));
        assert_eq!(snap1.files["latest.sh"].sha256, None);
        assert_eq!(
            snap1.files["latest.sh"].symlink_target.as_deref(),
            Some("run.sh")
        );
        assert_eq!(
            snap1.files["dangling"].symlink_target.as_deref(),
            Some("missing_target")
        );

        // Mutate mode, remove symlink, change dangling target.
        fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
        fs::remove_file(&link).unwrap();
        fs::remove_file(&dangling).unwrap();
        symlink("other_target", &dangling).unwrap();

        let summary = store.restore(&snap1, false).unwrap();
        assert_eq!(summary.added, 1);
        assert_eq!(summary.modified, 2);

        let restored_mode = fs::symlink_metadata(&script).unwrap().permissions().mode() & 0o777;
        assert_eq!(restored_mode, 0o755);
        assert_eq!(fs::read_link(&link).unwrap(), PathBuf::from("run.sh"));
        assert_eq!(
            fs::read_link(&dangling).unwrap(),
            PathBuf::from("missing_target")
        );
    }

    #[test]
    fn large_files_are_skipped_and_recorded() {
        let temp = TempDir::new().unwrap();
        let store = make_store(&temp, 10);

        fs::write(temp.path().join("small.txt"), b"12345").unwrap();
        fs::write(temp.path().join("big.bin"), vec![b'x'; 11]).unwrap();

        let snap = store.capture("snap-large").unwrap();
        assert!(snap.files.contains_key("small.txt"));
        assert!(!snap.files.contains_key("big.bin"));
        assert_eq!(snap.skipped_large_files, vec!["big.bin".to_string()]);
    }

    #[test]
    fn unified_diff_and_binary_detection_with_live_workspace() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let store = make_store(&temp, DEFAULT_MAX_FILE_SIZE_BYTES);

        fs::write(root.join("notes.txt"), "line1\nline2\n").unwrap();
        fs::write(root.join("data.bin"), [0u8, 1, 2, 3, 255]).unwrap();
        fs::write(root.join("old.txt"), "goodbye\n").unwrap();

        let snap1 = store.capture("snap-1").unwrap();

        // Modify live workspace without capturing
        fs::write(root.join("notes.txt"), "line1\nline2-edited\nline3\n").unwrap();
        fs::write(root.join("data.bin"), [0u8, 9, 8, 7]).unwrap();
        fs::remove_file(root.join("old.txt")).unwrap();
        fs::write(root.join("new.txt"), "hello\n").unwrap();

        let live = store.scan_workspace().unwrap();
        assert_eq!(live.id, "live");
        assert!(!store.timeloop_dir().join("snapshots/live.json").exists());

        let summary = store.diff_snapshots(&snap1, &live).unwrap();
        assert_eq!(summary.added, 1);
        assert_eq!(summary.modified, 2);
        assert_eq!(summary.deleted, 1);
        let bin_change = summary
            .changes
            .iter()
            .find(|c| c.path == "data.bin")
            .unwrap();
        assert!(bin_change.binary);

        let all_diffs = store.unified_diff(&snap1, &live, None).unwrap();
        assert_eq!(all_diffs.len(), 4);

        let notes_diff = all_diffs.iter().find(|d| d.path == "notes.txt").unwrap();
        assert!(!notes_diff.binary);
        assert!(notes_diff.unified.contains("--- a/notes.txt"));
        assert!(notes_diff.unified.contains("+++ b/notes.txt"));
        assert!(notes_diff.unified.contains("-line2"));
        assert!(notes_diff.unified.contains("+line2-edited"));

        let bin_diff = all_diffs.iter().find(|d| d.path == "data.bin").unwrap();
        assert!(bin_diff.binary);
        assert!(bin_diff.unified.contains("Binary files"));

        let filtered = store
            .unified_diff(&snap1, &live, Some("notes.txt"))
            .unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].path, "notes.txt");
    }

    #[test]
    fn restore_dry_run_and_ignored_files_untouched() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let store = make_store(&temp, DEFAULT_MAX_FILE_SIZE_BYTES);

        fs::write(root.join(".gitignore"), "*.log\n").unwrap();
        fs::write(root.join("keep.txt"), "v1\n").unwrap();
        fs::create_dir_all(root.join("dir")).unwrap();
        fs::write(root.join("dir/only_v1.txt"), "inside dir\n").unwrap();

        let snap1 = store.capture("snap-v1").unwrap();

        // Mutate workspace and add an ignored file & a new untracked dir/file
        fs::write(root.join("keep.txt"), "v2\n").unwrap();
        fs::remove_file(root.join("dir/only_v1.txt")).unwrap();
        fs::create_dir_all(root.join("extra/sub")).unwrap();
        fs::write(root.join("extra/sub/temp.txt"), "should be deleted").unwrap();
        fs::write(root.join("debug.log"), "ignored log must stay").unwrap();

        // Dry run should report changes without mutating workspace
        let dry_summary = store.restore(&snap1, true).unwrap();
        assert_eq!(dry_summary.added, 1); // dir/only_v1.txt
        assert_eq!(dry_summary.modified, 1); // keep.txt
        assert_eq!(dry_summary.deleted, 1); // extra/sub/temp.txt
        assert_eq!(fs::read_to_string(root.join("keep.txt")).unwrap(), "v2\n");
        assert!(root.join("extra/sub/temp.txt").exists());
        assert!(!root.join("dir/only_v1.txt").exists());

        // Real restore
        let real_summary = store.restore(&snap1, false).unwrap();
        assert_eq!(real_summary, dry_summary);
        assert_eq!(fs::read_to_string(root.join("keep.txt")).unwrap(), "v1\n");
        assert_eq!(
            fs::read_to_string(root.join("dir/only_v1.txt")).unwrap(),
            "inside dir\n"
        );
        // Empty parent dirs pruned, ignored file preserved
        assert!(!root.join("extra").exists());
        assert_eq!(
            fs::read_to_string(root.join("debug.log")).unwrap(),
            "ignored log must stay"
        );
    }

    #[test]
    fn prune_unreferenced_blobs_removes_only_unreferenced() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let store = make_store(&temp, DEFAULT_MAX_FILE_SIZE_BYTES);

        fs::write(root.join("a.txt"), b"alpha").unwrap();
        fs::write(root.join("b.txt"), b"beta-data").unwrap();
        let snap1 = store.capture("snap-1").unwrap();

        fs::write(root.join("b.txt"), b"gamma-content").unwrap();
        let snap2 = store.capture("snap-2").unwrap();

        let (count_before, _) = store.blob_stats().unwrap();
        assert_eq!(count_before, 3);

        // Keep only blobs referenced by snap2
        let mut keep = HashSet::new();
        for entry in snap2.files.values() {
            if let Some(ref sha) = entry.sha256 {
                keep.insert(sha.clone());
            }
        }

        let (removed, freed) = store.prune_unreferenced_blobs(&keep).unwrap();
        assert_eq!(removed, 1);
        assert_eq!(freed, b"beta-data".len() as u64);

        let (count_after, bytes_after) = store.blob_stats().unwrap();
        assert_eq!(count_after, 2);
        assert_eq!(
            bytes_after,
            (b"alpha".len() + b"gamma-content".len()) as u64
        );

        let old_sha = snap1.files["b.txt"].sha256.as_ref().unwrap();
        assert!(store.read_blob(old_sha).is_err());

        // diff_snapshots gracefully handles missing/pruned blobs without panicking
        let diff = store.diff_snapshots(&snap1, &snap2).unwrap();
        assert_eq!(diff.modified, 1);
    }

    #[test]
    fn scan_workspace_writes_nothing_to_disk_and_respects_git_exclude() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let store = make_store(&temp, DEFAULT_MAX_FILE_SIZE_BYTES);

        // Simulate a git repository with .git/info/exclude
        fs::create_dir_all(root.join(".git/info")).unwrap();
        fs::write(root.join(".git/info/exclude"), "local_only.txt\n").unwrap();
        fs::write(root.join("local_only.txt"), "excluded\n").unwrap();
        fs::write(root.join("tracked.txt"), "hello\n").unwrap();

        let live = store.scan_workspace().unwrap();
        assert_eq!(live.id, "live");
        assert!(live.files.contains_key("tracked.txt"));
        assert!(!live.files.contains_key("local_only.txt"));
        assert!(!store.timeloop_dir().exists());
    }

    #[test]
    fn unified_diff_directory_filter_and_file_dir_swap_restore() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let store = make_store(&temp, DEFAULT_MAX_FILE_SIZE_BYTES);

        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("src2")).unwrap();
        fs::write(root.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
        fs::write(root.join("src2/other.rs"), "pub fn b() {}\n").unwrap();
        fs::write(root.join("swap"), "was a file\n").unwrap();

        let snap1 = store.capture("snap-1").unwrap();

        fs::write(root.join("src/lib.rs"), "pub fn a() { 1; }\n").unwrap();
        fs::write(root.join("src2/other.rs"), "pub fn b() { 2; }\n").unwrap();
        fs::remove_file(root.join("swap")).unwrap();
        fs::create_dir_all(root.join("swap")).unwrap();
        fs::write(root.join("swap/nested.txt"), "now nested\n").unwrap();

        let live = store.scan_workspace().unwrap();
        let dir_filtered = store.unified_diff(&live, &snap1, Some("src")).unwrap();
        assert_eq!(dir_filtered.len(), 1);
        assert_eq!(dir_filtered[0].path, "src/lib.rs");

        // Restore swaps directory swap/nested.txt back into file swap
        let summary = store.restore(&snap1, false).unwrap();
        assert_eq!(summary.added, 1); // swap
        assert_eq!(summary.modified, 2); // src/lib.rs, src2/other.rs
        assert_eq!(summary.deleted, 1); // swap/nested.txt
        assert_eq!(
            fs::read_to_string(root.join("swap")).unwrap(),
            "was a file\n"
        );
    }
}
