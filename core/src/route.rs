//! The repository named in a page's address: `#/owner/repo@branch`.
//!
//! Each browser tab keeps its own repository, so the address bar names it.
//! Reloading, duplicating the tab, bookmarking and going Back all land on
//! the same repository, and a link opens it in a fresh browser.

use crate::repo_ref;

/// A repository, and optionally a branch, named in an address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub owner: String,
    pub repo: String,
    pub branch: Option<String>,
}

impl Route {
    /// The workspace id this route names: `owner/repo@branch`, or
    /// `owner/repo` when the branch is left to GitHub's default.
    pub fn id(&self) -> String {
        match &self.branch {
            Some(branch) => format!("{}/{}@{branch}", self.owner, self.repo),
            None => format!("{}/{}", self.owner, self.repo),
        }
    }

    /// The hash form put in the address bar: `#/owner/repo@branch`.
    pub fn hash(&self) -> String {
        format!("#/{}", self.id())
    }

    /// Reads a hash (`#/owner/repo[@@branch]` would be `owner/repo@branch`)
    /// or a bare `owner/repo[@branch]`. Returns `None` for anything that
    /// does not name a repository (including the helper's `#helper=…`
    /// pairing address).
    pub fn parse(text: &str) -> Option<Route> {
        let text = text.trim();
        let text = text.strip_prefix('#').unwrap_or(text);
        let text = text.strip_prefix('/').unwrap_or(text);
        if text.is_empty() || text.starts_with("helper=") {
            return None;
        }
        // The branch starts at the first `@`: owner and repository names
        // cannot contain one, but a branch name may.
        let (place, branch) = match text.split_once('@') {
            Some((place, branch)) => (place, Some(branch)),
            None => (text, None),
        };
        // Only `owner/repo`, not the longer forms the "Open repository" box
        // also accepts: an address names one repository, nothing else.
        let segments: Vec<&str> = place.split('/').filter(|s| !s.is_empty()).collect();
        if segments.len() != 2 {
            return None;
        }
        let parsed = repo_ref::parse(place).ok()?;
        let branch = match branch {
            Some(branch) if valid_branch(branch) => Some(branch.to_string()),
            Some(_) => return None,
            None => None,
        };
        Some(Route {
            owner: parsed.owner,
            repo: parsed.repo,
            branch,
        })
    }

    /// The route for a stored workspace id (`owner/repo@branch`).
    pub fn from_id(id: &str) -> Option<Route> {
        let (place, branch) = id.split_once('@')?;
        Route::parse(place).map(|route| Route {
            branch: Some(branch.to_string()),
            ..route
        })
    }

    /// Whether this route names the workspace `id`: a route with a branch
    /// names exactly that workspace, a branch-less one any branch of the
    /// repository.
    pub fn names(&self, id: &str) -> bool {
        match self.branch.as_deref() {
            Some(_) => self.id() == id,
            None => id.starts_with(&format!("{}/{}@", self.owner, self.repo)),
        }
    }
}

/// Branch names an address may carry. Deliberately loose: anything GitHub
/// itself could refuse, the open just fails with its message.
fn valid_branch(branch: &str) -> bool {
    !branch.is_empty()
        && !branch.starts_with('-')
        && !branch.starts_with('.')
        && !branch.ends_with('/')
        && !branch.ends_with('.')
        && !branch.ends_with(".lock")
        && !branch.contains("..")
        && !branch.contains("//")
        && !branch.contains("@{")
        && !branch
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> Option<(String, String, Option<String>)> {
        Route::parse(text).map(|r| (r.owner, r.repo, r.branch))
    }

    #[test]
    fn hash_forms() {
        assert_eq!(
            parsed("#/rust-lang/log"),
            Some(("rust-lang".into(), "log".into(), None))
        );
        assert_eq!(
            parsed("#/rust-lang/log@main"),
            Some(("rust-lang".into(), "log".into(), Some("main".into())))
        );
        assert_eq!(
            parsed("#/a/b@feature/login"),
            Some(("a".into(), "b".into(), Some("feature/login".into())))
        );
        // The first @ starts the branch; later ones are part of it.
        assert_eq!(
            parsed("#/a/b@rel@1.2"),
            Some(("a".into(), "b".into(), Some("rel@1.2".into())))
        );
        // Bare text works too (used for stored workspace ids).
        assert_eq!(
            parsed("a/b@main"),
            Some(("a".into(), "b".into(), Some("main".into())))
        );
    }

    #[test]
    fn round_trips_through_the_hash() {
        for text in ["#/a/b", "#/a/b@main", "#/a/b@feat/x"] {
            let route = Route::parse(text).unwrap();
            assert_eq!(route.hash(), text);
        }
    }

    #[test]
    fn workspace_ids() {
        assert_eq!(Route::parse("#/a/b@main").unwrap().id(), "a/b@main");
        assert_eq!(Route::parse("#/a/b").unwrap().id(), "a/b");
        assert_eq!(Route::from_id("a/b@main").unwrap().hash(), "#/a/b@main");
        assert!(Route::from_id("a/b").is_none());
    }

    #[test]
    fn rejects_other_addresses() {
        assert!(parsed("").is_none());
        assert!(parsed("#").is_none());
        assert!(parsed("#/").is_none());
        assert!(parsed("#helper=7717:0123456789abcdef").is_none());
        assert!(parsed("#/just-one-part").is_none());
        assert!(parsed("#/a/b/tree/main").is_none(), "GitHub URLs are not addresses");
        assert!(parsed("#/a/b/c@main").is_none(), "three segments");
        assert!(parsed("#/a/b@").is_none(), "empty branch");
        assert!(parsed("#/a/b@no spaces").is_none());
        assert!(parsed("#/a/b@-start").is_none());
    }
}
