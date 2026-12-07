//! Git worktree planning, validation, and lifecycle for threads.

use super::*;

/// A git worktree threads work in, on a branch of its own, so threads on
/// one project do not edit the same files, unless they share one to go on
/// with the same work. It is removed with the last thread in it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Worktree {
    /// `wt_…`: several threads can work in one worktree, each carrying it.
    /// Empty for one made before worktrees had ids, until it is given one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    /// The repository's main checkout.
    pub repo: PathBuf,
    /// Where the worktree is checked out: `~/.codey/worktrees/<its
    /// id>/<repository's folder>` (before it had an id,
    /// `~/.codey/worktrees/<repository's folder>/<the id of the thread
    /// that made it>`).
    pub path: PathBuf,
    pub branch: String,
    /// The project folder resolved inside the checkout by the owning device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_dir: Option<PathBuf>,
}

// Preparing and deleting a worktree both touch the repository's worktree list.
pub(super) static WORKTREE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// How many characters of a worktree's id end its branch's name, to keep
/// branches of the same title apart.
pub(super) const BRANCH_SUFFIX: usize = 6;

impl Worktree {
    /// A new worktree of `project` for thread `thread`, its branch named after `title`.
    #[cfg(test)]
    pub fn plan(project: &Path, thread: u64, title: &str) -> Option<Self> {
        let git = crate::git::ProjectGit::read(project)?;
        Some(Self::from_project(&git, thread, title))
    }

    /// A new worktree of the repository of the project `git` reads, made for
    /// thread `thread`, its branch named after `title`, in the worktrees
    /// folder of the device that has it. A device from before worktrees had
    /// ids keeps them by the thread's id, and takes only those.
    pub fn from_project(git: &crate::git::ProjectGit, thread: u64, title: &str) -> Self {
        let mut slug = String::new();
        for c in title.chars() {
            if c.is_ascii_alphanumeric() {
                slug.push(c.to_ascii_lowercase());
            } else if !slug.is_empty() && !slug.ends_with('-') {
                slug.push('-');
            }
            if slug.len() >= 32 {
                break;
            }
        }
        let slug = slug.trim_end_matches('-');
        let id = crate::ids::new(crate::ids::WORKTREE);
        let by_thread = git.shared_worktrees.is_none();
        let suffix = if by_thread { (thread % 1_000_000).to_string() } else { id[id.len() - BRANCH_SUFFIX..].to_string() };
        let branch = if slug.is_empty() {
            format!("codey/worktree-{suffix}")
        } else {
            format!("codey/{slug}-{suffix}")
        };
        // Join with the separator of the device that owns the checkout.
        let separator = git.path_separator.to_string();
        let repo = git.repo.to_string_lossy();
        // Git for Windows can return forward slashes in its repository path.
        let separator_on_owner = |c| c == git.path_separator || (git.path_separator == '\\' && c == '/');
        let folder = repo.trim_end_matches(separator_on_owner).rsplit(separator_on_owner)
            .next().filter(|f| !f.is_empty()).unwrap_or("repo");
        let mut path = git.shared_worktrees.as_ref().unwrap_or(&git.worktrees).clone().into_os_string();
        path.push(&separator);
        if by_thread {
            path.push(thread.to_string());
        } else {
            path.push(&id);
            path.push(&separator);
            path.push(folder);
        }
        Self { id, repo: git.repo.clone(), path: path.into(), branch, checkout_dir: None }
    }

    /// Whether this is a worktree of `project`'s repository that Codey
    /// made, as a request from another device must show before it is
    /// checked out or removed: in the worktrees folder by its id (or where
    /// one was made before, by its thread's), on a `codey/` branch that
    /// ends as that id does.
    pub fn validate_on_host(&self, project: &Path) -> Result<(), String> {
        let invalid = || "Invalid worktree for this project".to_string();
        let repo = crate::git::toplevel(None, project).ok_or("The project is not a Git repository")?;
        let suffix = if self.id.is_empty() {
            // Before ids: in `worktrees/<repository's folder>/<thread id>`.
            let thread: u64 = self.path.file_name().and_then(|n| n.to_str()).and_then(|n| n.parse().ok()).ok_or_else(invalid)?;
            if self.path != crate::paths::worktree_dir(&repo, thread) {
                return Err(invalid());
            }
            (thread % 1_000_000).to_string()
        } else {
            let well_formed = self.id.strip_prefix(&format!("{}_", crate::ids::WORKTREE)).is_some_and(|hex| {
                hex.len() == 32 && hex.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            });
            if !well_formed {
                return Err(invalid());
            }
            if self.path == crate::paths::worktree_checkout(&self.id, &repo) {
                self.id[self.id.len() - BRANCH_SUFFIX..].to_string()
            } else {
                // When an existing checkout gains an id, keep its old path and branch.
                let thread = self.path.file_name().and_then(|n| n.to_str()).and_then(|n| n.parse::<u64>().ok()).ok_or_else(invalid)?;
                if self.path != crate::paths::worktree_dir(&repo, thread) {
                    return Err(invalid());
                }
                (thread % 1_000_000).to_string()
            }
        };
        let managed_branch = self.branch.strip_prefix("codey/").is_some_and(|name| {
            name.ends_with(&format!("-{suffix}")) && name.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        });
        if self.repo != repo || !managed_branch {
            return Err(invalid());
        }
        Ok(())
    }

    /// Whether `other` is this worktree: the same id, or the same folder.
    pub fn same(&self, other: &Worktree) -> bool {
        (!self.id.is_empty() && self.id == other.id) || self.path == other.path
    }

    pub fn prepare(&self, base: Option<&str>) -> Result<(), String> {
        let _checkout = WORKTREE_LOCK.lock().unwrap();
        let path_exists = self.path.exists() || std::fs::symlink_metadata(&self.path).is_ok();
        if path_exists {
            crate::git::validate_worktree(&self.repo, &self.path, &self.branch).map_err(|err| {
                format!("Cannot reuse worktree {}: {err}", self.path.display())
            })?;
        } else {
            crate::git::add_worktree(&self.repo, &self.path, &self.branch, base)
                .map_err(|err| format!("Cannot create the worktree: {err}"))?;
        }
        Ok(())
    }

    pub fn cleanup(&self) {
        let _checkout = WORKTREE_LOCK.lock().unwrap();
        if let Err(err) = crate::git::remove_worktree(&self.repo, &self.path, &self.branch) {
            eprintln!("codey: kept worktree {} ({}): {err}", self.path.display(), self.branch);
        }
    }

    /// The folder in the worktree that matches `project` in the main checkout.
    pub fn dir_for(&self, project: &Path) -> PathBuf {
        if let Ok(relative) = project.strip_prefix(&self.repo) {
            return self.path.join(relative);
        }
        // Git returns a physical checkout path even when the project was
        // opened through a symlink.
        if let (Ok(project), Ok(repo)) = (project.canonicalize(), self.repo.canonicalize())
            && let Ok(relative) = project.strip_prefix(&repo)
        {
            return self.path.join(relative);
        }
        self.path.clone()
    }
}

