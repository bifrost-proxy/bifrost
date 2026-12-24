use std::path::{Path, PathBuf};
use std::process::Command;

use crate::im_gateway::manager_workspace::manager_worktrees_root;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CreatedManagedWorktree {
    pub source_repo_dir: PathBuf,
    pub worktree_path: PathBuf,
    pub branch_name: String,
}

pub(crate) fn sanitize_branch_name(raw: &str, fallback_task_id: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return format!("bifrost-worker/{fallback_task_id}");
    }
    let cleaned: String = trimmed
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '/' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches(|ch| matches!(ch, '/' | '.' | '-'));
    if cleaned.is_empty() || cleaned.contains("..") {
        format!("bifrost-worker/{fallback_task_id}")
    } else {
        cleaned.to_string()
    }
}

/// Create an isolated git worktree under `<workspace_path>/worktrees/<task_id>`.
pub(crate) fn create_managed_worktree(
    source_dir: &Path,
    workspace_path: &Path,
    task_id: &str,
    requested_branch: Option<&str>,
) -> Result<CreatedManagedWorktree, String> {
    if !source_dir.is_dir() {
        return Err(format!(
            "worktree source directory does not exist: {}",
            source_dir.display()
        ));
    }

    let top_level_output = Command::new("git")
        .arg("-C")
        .arg(source_dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|error| format!("run git rev-parse: {error}"))?;
    if !top_level_output.status.success() {
        let stderr = String::from_utf8_lossy(&top_level_output.stderr);
        return Err(format!(
            "directory '{}' is not a git repository: {}",
            source_dir.display(),
            stderr.trim()
        ));
    }
    let repo_root = PathBuf::from(String::from_utf8_lossy(&top_level_output.stdout).trim());
    let worktrees_root = manager_worktrees_root(workspace_path);
    std::fs::create_dir_all(&worktrees_root).map_err(|error| {
        format!(
            "create worktrees root '{}': {error}",
            worktrees_root.display()
        )
    })?;

    let branch_name = sanitize_branch_name(requested_branch.unwrap_or(""), task_id);
    let worktree_path = worktrees_root.join(task_id);
    let add_output = Command::new("git")
        .arg("-C")
        .arg(&repo_root)
        .args(["worktree", "add", "-b", &branch_name])
        .arg(&worktree_path)
        .arg("HEAD")
        .output()
        .map_err(|error| format!("run git worktree add: {error}"))?;
    if !add_output.status.success() {
        let stderr = String::from_utf8_lossy(&add_output.stderr);
        return Err(format!(
            "failed to create git worktree '{}' on branch '{}': {}",
            worktree_path.display(),
            branch_name,
            stderr.trim()
        ));
    }

    Ok(CreatedManagedWorktree {
        source_repo_dir: repo_root,
        worktree_path,
        branch_name,
    })
}

/// Remove a managed worktree only when it resides strictly inside `<workspace_path>/worktrees/`.
pub(crate) fn remove_managed_worktree(
    source_repo_dir: &Path,
    workspace_path: &Path,
    worktree_path: &Path,
) -> Result<bool, String> {
    let worktrees_root = manager_worktrees_root(workspace_path);
    let canonical_root = std::fs::canonicalize(&worktrees_root).unwrap_or(worktrees_root);
    if !worktree_path.exists() {
        return Ok(false);
    }
    let canonical_target = std::fs::canonicalize(worktree_path).map_err(|error| {
        format!(
            "canonicalize worktree '{}': {error}",
            worktree_path.display()
        )
    })?;
    if !canonical_target.starts_with(&canonical_root) || canonical_target == canonical_root {
        return Err(format!(
            "refusing to remove worktree '{}' outside managed root '{}'",
            canonical_target.display(),
            canonical_root.display()
        ));
    }

    let output = Command::new("git")
        .arg("-C")
        .arg(source_repo_dir)
        .args(["worktree", "remove", "--force"])
        .arg(&canonical_target)
        .output()
        .map_err(|error| format!("run git worktree remove: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "failed to remove git worktree '{}': {}",
            canonical_target.display(),
            stderr.trim()
        ));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_temp_git_repo() -> tempfile::TempDir {
        let repo = tempfile::tempdir().expect("temp git repo");
        for args in [
            vec!["init"],
            vec!["config", "user.email", "test@example.com"],
            vec!["config", "user.name", "Test User"],
        ] {
            let status = Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args(&args)
                .status()
                .expect("run git setup");
            assert!(status.success(), "git {args:?} failed");
        }
        std::fs::write(repo.path().join("README.md"), "# demo\n").expect("write readme");
        let add = Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["add", "README.md"])
            .status()
            .expect("git add");
        assert!(add.success());
        let commit = Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["commit", "-m", "init"])
            .status()
            .expect("git commit");
        assert!(commit.success());
        repo
    }

    #[test]
    fn sanitize_branch_name_produces_safe_branch_names() {
        assert_eq!(sanitize_branch_name("", "wt_1"), "bifrost-worker/wt_1");
        assert_eq!(
            sanitize_branch_name("feat/my branch!", "wt_1"),
            "feat/my-branch"
        );
        assert_eq!(
            sanitize_branch_name("../bad..branch", "wt_2"),
            "bifrost-worker/wt_2"
        );
    }

    #[test]
    fn create_and_remove_managed_worktree_roundtrip_and_rejects_escape() {
        let repo = init_temp_git_repo();
        let workspace = tempfile::tempdir().expect("workspace");

        let created = create_managed_worktree(
            repo.path(),
            workspace.path(),
            "wt_demo",
            Some("feat/worker-demo"),
        )
        .expect("create worktree");
        assert!(created.worktree_path.is_dir());
        assert!(created.worktree_path.join("README.md").is_file());
        assert_eq!(created.branch_name, "feat/worker-demo");

        let outside = tempfile::tempdir().expect("outside dir");
        assert!(remove_managed_worktree(
            &created.source_repo_dir,
            workspace.path(),
            outside.path()
        )
        .is_err());

        let removed = remove_managed_worktree(
            &created.source_repo_dir,
            workspace.path(),
            &created.worktree_path,
        )
        .expect("remove worktree");
        assert!(removed);
        assert!(!created.worktree_path.exists());

        let removed_again = remove_managed_worktree(
            &created.source_repo_dir,
            workspace.path(),
            &created.worktree_path,
        )
        .expect("idempotent remove");
        assert!(!removed_again);
    }

    #[test]
    fn create_managed_worktree_rejects_non_git_or_missing_dir() {
        let plain = tempfile::tempdir().expect("plain dir");
        let workspace = tempfile::tempdir().expect("workspace");
        assert!(create_managed_worktree(plain.path(), workspace.path(), "wt_x", None).is_err());
        assert!(create_managed_worktree(
            &plain.path().join("does-not-exist"),
            workspace.path(),
            "wt_y",
            None
        )
        .is_err());
    }
}
