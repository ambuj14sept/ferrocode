//! Tracking what the user changed relative to the repository.
//!
//! The *base tree* is the file list of the commit the workspace was opened
//! at. The *working set* holds only the files that differ from it. Together
//! they are everything needed to show status, detect conflicts and build a
//! commit.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::git;

/// Git file mode for an ordinary, non-executable file.
pub const MODE_FILE: &str = "100644";

/// One file in the repository at the base commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeEntry {
    pub mode: String,
    pub sha: String,
    #[serde(default)]
    pub size: Option<u64>,
}

/// A file that differs from the base tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkingFile {
    /// New content, or `None` when the file has been deleted.
    pub content: Option<String>,
    /// Blob SHA the file had in the repository when editing started
    /// (`None` if it did not exist). If the repository later shows a
    /// different SHA for this path, someone else changed it: a conflict.
    pub base_sha: Option<String>,
}

/// Path → entry, for the base commit.
pub type BaseTree = BTreeMap<String, TreeEntry>;
/// Path → local change.
pub type WorkingSet = BTreeMap<String, WorkingFile>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

impl ChangeKind {
    /// The one-letter badge git and VS Code use.
    pub fn letter(self) -> &'static str {
        match self {
            ChangeKind::Added => "A",
            ChangeKind::Modified => "M",
            ChangeKind::Deleted => "D",
        }
    }
}

/// A pending change as shown in the source-control view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub kind: ChangeKind,
    /// The repository changed this path after editing started.
    pub conflict: bool,
}

/// Whether an edit left the file different from the repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditOutcome {
    /// Content now matches the base; the path was dropped from the working set.
    Clean,
    /// Content differs from the base and is recorded in the working set.
    Dirty,
}

/// Records new content for `path`.
pub fn record_edit(
    base: &BaseTree,
    working: &mut WorkingSet,
    path: &str,
    content: String,
) -> EditOutcome {
    let base_sha = base.get(path).map(|entry| entry.sha.as_str());
    if base_sha == Some(git::blob_sha(content.as_bytes()).as_str()) {
        working.remove(path);
        return EditOutcome::Clean;
    }
    // Keep the SHA the user started from, so a later remote change to this
    // path is still recognised as a conflict.
    let started_from = match working.get(path) {
        Some(existing) => existing.base_sha.clone(),
        None => base_sha.map(str::to_string),
    };
    working.insert(
        path.to_string(),
        WorkingFile {
            content: Some(content),
            base_sha: started_from,
        },
    );
    EditOutcome::Dirty
}

/// Records the deletion of `path`. Returns `false` if there was nothing to delete.
pub fn record_delete(base: &BaseTree, working: &mut WorkingSet, path: &str) -> bool {
    match base.get(path) {
        Some(entry) => {
            let started_from = match working.get(path) {
                Some(existing) => existing.base_sha.clone(),
                None => Some(entry.sha.clone()),
            };
            working.insert(
                path.to_string(),
                WorkingFile {
                    content: None,
                    base_sha: started_from,
                },
            );
            true
        }
        // A file that only ever existed locally simply disappears.
        None => working.remove(path).is_some(),
    }
}

/// Marks a conflicted path as resolved in favour of the local version.
pub fn keep_mine(base: &BaseTree, working: &mut WorkingSet, path: &str) {
    if let Some(file) = working.get_mut(path) {
        file.base_sha = base.get(path).map(|entry| entry.sha.clone());
    }
}

/// Drops working entries that no longer represent a change, which happens
/// when the base tree moves (after a sync) to content the user already has.
/// Returns the paths that were dropped.
pub fn prune(base: &BaseTree, working: &mut WorkingSet) -> Vec<String> {
    let stale: Vec<String> = working
        .iter()
        .filter(|(path, file)| match (&file.content, base.get(*path)) {
            (Some(content), Some(entry)) => git::blob_sha(content.as_bytes()) == entry.sha,
            (None, None) => true,
            _ => false,
        })
        .map(|(path, _)| path.clone())
        .collect();
    for path in &stale {
        working.remove(path);
    }
    stale
}

/// Every pending change, sorted by path.
pub fn changes(base: &BaseTree, working: &WorkingSet) -> Vec<Change> {
    working
        .iter()
        .filter_map(|(path, file)| {
            let in_base = base.get(path);
            let kind = match (&file.content, in_base) {
                (Some(_), Some(_)) => ChangeKind::Modified,
                (Some(_), None) => ChangeKind::Added,
                (None, Some(_)) => ChangeKind::Deleted,
                (None, None) => return None,
            };
            let conflict = file.base_sha.as_deref() != in_base.map(|entry| entry.sha.as_str());
            Some(Change {
                path: path.clone(),
                kind,
                conflict,
            })
        })
        .collect()
}

/// Paths of all files that currently exist: the base tree, plus added files,
/// minus deleted ones. Sorted.
pub fn live_paths(base: &BaseTree, working: &WorkingSet) -> Vec<String> {
    let mut paths: Vec<String> = base
        .keys()
        .filter(|path| !matches!(working.get(*path), Some(WorkingFile { content: None, .. })))
        .cloned()
        .collect();
    paths.extend(
        working
            .iter()
            .filter(|(path, file)| file.content.is_some() && !base.contains_key(*path))
            .map(|(path, _)| path.clone()),
    );
    paths.sort();
    paths
}

/// One entry of the tree a commit will create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedChange {
    pub path: String,
    pub kind: ChangeKind,
    pub mode: String,
    /// Content to upload, or `None` for a deletion.
    pub content: Option<String>,
    /// Blob SHA GitHub should report for `content`.
    pub expected_sha: Option<String>,
}

/// Why a commit cannot be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    NothingToCommit,
    /// These paths changed in the repository after local editing started.
    Conflicts(Vec<String>),
}

/// Turns the working set into the list of tree entries for a commit.
/// Refuses if any path conflicts with the base tree.
pub fn plan_commit(base: &BaseTree, working: &WorkingSet) -> Result<Vec<PlannedChange>, PlanError> {
    let pending = changes(base, working);
    if pending.is_empty() {
        return Err(PlanError::NothingToCommit);
    }
    let conflicts: Vec<String> = pending
        .iter()
        .filter(|change| change.conflict)
        .map(|change| change.path.clone())
        .collect();
    if !conflicts.is_empty() {
        return Err(PlanError::Conflicts(conflicts));
    }

    Ok(pending
        .into_iter()
        .map(|change| {
            let content = working[&change.path].content.clone();
            // An edited file keeps its mode (an executable stays executable).
            let mode = base
                .get(&change.path)
                .map(|entry| entry.mode.clone())
                .unwrap_or_else(|| MODE_FILE.to_string());
            PlannedChange {
                expected_sha: content.as_ref().map(|c| git::blob_sha(c.as_bytes())),
                path: change.path,
                kind: change.kind,
                mode,
                content,
            }
        })
        .collect())
}

/// Updates the base tree to reflect a commit that has been pushed.
/// `blob_shas` gives the SHA GitHub assigned to each uploaded path.
pub fn apply_commit(
    base: &mut BaseTree,
    plan: &[PlannedChange],
    blob_shas: &BTreeMap<String, String>,
) {
    for change in plan {
        match (&change.content, blob_shas.get(&change.path)) {
            (Some(content), Some(sha)) => {
                base.insert(
                    change.path.clone(),
                    TreeEntry {
                        mode: change.mode.clone(),
                        sha: sha.clone(),
                        size: Some(content.len() as u64),
                    },
                );
            }
            _ => {
                base.remove(&change.path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(content: &str) -> TreeEntry {
        TreeEntry {
            mode: MODE_FILE.into(),
            sha: git::blob_sha(content.as_bytes()),
            size: Some(content.len() as u64),
        }
    }

    fn base() -> BaseTree {
        BaseTree::from([
            ("README.md".to_string(), entry("# hi\n")),
            ("src/main.rs".to_string(), entry("fn main() {}\n")),
            (
                "run.sh".to_string(),
                TreeEntry {
                    mode: "100755".into(),
                    ..entry("#!/bin/sh\n")
                },
            ),
        ])
    }

    #[test]
    fn editing_marks_modified_and_undoing_cleans() {
        let base = base();
        let mut working = WorkingSet::new();

        let outcome = record_edit(&base, &mut working, "README.md", "# hello\n".into());
        assert_eq!(outcome, EditOutcome::Dirty);
        assert_eq!(
            changes(&base, &working),
            vec![Change {
                path: "README.md".into(),
                kind: ChangeKind::Modified,
                conflict: false
            }]
        );

        // Typing the original text back is not a change.
        let outcome = record_edit(&base, &mut working, "README.md", "# hi\n".into());
        assert_eq!(outcome, EditOutcome::Clean);
        assert!(changes(&base, &working).is_empty());
    }

    #[test]
    fn new_files_are_added_and_vanish_when_deleted() {
        let base = base();
        let mut working = WorkingSet::new();

        record_edit(&base, &mut working, "docs/new.md", "x".into());
        assert_eq!(changes(&base, &working)[0].kind, ChangeKind::Added);
        assert!(live_paths(&base, &working).contains(&"docs/new.md".to_string()));

        assert!(record_delete(&base, &mut working, "docs/new.md"));
        assert!(working.is_empty());
        assert!(!record_delete(&base, &mut working, "docs/new.md"));
    }

    #[test]
    fn deleting_a_tracked_file() {
        let base = base();
        let mut working = WorkingSet::new();

        assert!(record_delete(&base, &mut working, "src/main.rs"));
        assert_eq!(changes(&base, &working)[0].kind, ChangeKind::Deleted);
        assert!(!live_paths(&base, &working).contains(&"src/main.rs".to_string()));

        // Re-creating it with the same content restores it completely.
        record_edit(&base, &mut working, "src/main.rs", "fn main() {}\n".into());
        assert!(working.is_empty());
    }

    #[test]
    fn remote_change_to_an_edited_file_is_a_conflict() {
        let mut base = base();
        let mut working = WorkingSet::new();
        record_edit(&base, &mut working, "README.md", "# mine\n".into());

        // Someone else pushes a different README.
        base.insert("README.md".into(), entry("# theirs\n"));
        assert!(changes(&base, &working)[0].conflict);
        assert_eq!(
            plan_commit(&base, &working),
            Err(PlanError::Conflicts(vec!["README.md".into()]))
        );

        // Further edits must not hide the conflict.
        record_edit(&base, &mut working, "README.md", "# mine v2\n".into());
        assert!(changes(&base, &working)[0].conflict);

        keep_mine(&base, &mut working, "README.md");
        assert!(!changes(&base, &working)[0].conflict);
        assert!(plan_commit(&base, &working).is_ok());
    }

    #[test]
    fn remote_adding_a_path_created_locally_is_a_conflict() {
        let mut base = base();
        let mut working = WorkingSet::new();
        record_edit(&base, &mut working, "NOTES.md", "mine".into());

        base.insert("NOTES.md".into(), entry("theirs"));
        let pending = changes(&base, &working);
        assert_eq!(pending[0].kind, ChangeKind::Modified);
        assert!(pending[0].conflict);
    }

    #[test]
    fn prune_drops_changes_the_remote_already_has() {
        let mut base = base();
        let mut working = WorkingSet::new();
        record_edit(&base, &mut working, "README.md", "# same\n".into());
        record_delete(&base, &mut working, "src/main.rs");
        record_edit(&base, &mut working, "run.sh", "#!/bin/bash\n".into());

        // The remote makes the same README edit and the same deletion.
        base.insert("README.md".into(), entry("# same\n"));
        base.remove("src/main.rs");

        let mut dropped = prune(&base, &mut working);
        dropped.sort();
        assert_eq!(
            dropped,
            vec!["README.md".to_string(), "src/main.rs".to_string()]
        );
        assert_eq!(working.len(), 1);
        assert!(working.contains_key("run.sh"));
    }

    #[test]
    fn plan_keeps_modes_and_hashes_content() {
        let base = base();
        let mut working = WorkingSet::new();
        record_edit(&base, &mut working, "run.sh", "#!/bin/bash\n".into());
        record_edit(&base, &mut working, "new.txt", "hello\n".into());
        record_delete(&base, &mut working, "README.md");

        let plan = plan_commit(&base, &working).unwrap();
        let by_path: BTreeMap<_, _> = plan.iter().map(|c| (c.path.as_str(), c)).collect();

        assert_eq!(by_path["run.sh"].mode, "100755");
        assert_eq!(by_path["run.sh"].kind, ChangeKind::Modified);
        assert_eq!(by_path["new.txt"].mode, MODE_FILE);
        assert_eq!(
            by_path["new.txt"].expected_sha.as_deref(),
            Some("ce013625030ba8dba906f756967f9e9ca394464a")
        );
        assert_eq!(by_path["README.md"].content, None);
        assert_eq!(by_path["README.md"].expected_sha, None);
    }

    #[test]
    fn nothing_to_commit() {
        assert_eq!(
            plan_commit(&base(), &WorkingSet::new()),
            Err(PlanError::NothingToCommit)
        );
    }

    #[test]
    fn apply_commit_moves_the_base_forward() {
        let mut base = base();
        let mut working = WorkingSet::new();
        record_edit(&base, &mut working, "README.md", "# v2\n".into());
        record_edit(&base, &mut working, "new.txt", "hello\n".into());
        record_delete(&base, &mut working, "src/main.rs");

        let plan = plan_commit(&base, &working).unwrap();
        let shas: BTreeMap<String, String> = plan
            .iter()
            .filter_map(|c| Some((c.path.clone(), c.expected_sha.clone()?)))
            .collect();
        apply_commit(&mut base, &plan, &shas);

        assert_eq!(base["README.md"].sha, git::blob_sha(b"# v2\n"));
        assert!(base.contains_key("new.txt"));
        assert!(!base.contains_key("src/main.rs"));

        // After the commit the same working set is no longer a change.
        prune(&base, &mut working);
        assert!(working.is_empty());
    }
}
