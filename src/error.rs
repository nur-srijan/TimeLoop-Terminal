use std::path::PathBuf;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, EpochError>;

#[derive(Error, Debug)]
pub enum EpochError {
    #[error(
        "Epoch is not initialized in this directory. Run `epoch init` or `epoch run <command>` first."
    )]
    NotInitialized,

    #[error("Epoch is already initialized at {}", .0.display())]
    AlreadyInitialized(PathBuf),

    #[error("Invalid reference: {0}")]
    InvalidRef(String),

    #[error("Branch not found: {0}")]
    BranchNotFound(String),

    #[error("Branch already exists: {0}")]
    BranchAlreadyExists(String),

    #[error("Cannot delete active branch '{0}'")]
    CannotDeleteActiveBranch(String),

    #[error("Nothing to undo")]
    NothingToUndo,

    #[error("Dirty workspace: {0}")]
    DirtyWorkspace(String),

    #[error("Command failed: {0}")]
    CommandFailed(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("{0}")]
    Other(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_initialized_message_mentions_init_and_run() {
        let msg = EpochError::NotInitialized.to_string();
        assert!(msg.contains("epoch init"));
        assert!(msg.contains("epoch run"));
    }

    #[test]
    fn already_initialized_formats_path() {
        let err = EpochError::AlreadyInitialized(PathBuf::from("/tmp/repo/.epoch"));
        assert!(err.to_string().contains("/tmp/repo/.epoch"));
    }
}
