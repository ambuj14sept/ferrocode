//! Parsing whatever the user pastes into the "repository" box.

/// A repository, and optionally a branch, named by the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRef {
    pub owner: String,
    pub repo: String,
    pub branch: Option<String>,
}

/// Accepts `owner/repo`, `https://github.com/owner/repo`,
/// `https://github.com/owner/repo/tree/branch`, `git@github.com:owner/repo.git`
/// and the same forms on a GitHub Enterprise host.
pub fn parse(input: &str) -> Result<RepoRef, String> {
    let mut rest = input.trim();
    if rest.is_empty() {
        return Err("Enter a repository as owner/repo or paste its GitHub URL.".into());
    }

    if let Some(after_scheme) = rest
        .strip_prefix("https://")
        .or_else(|| rest.strip_prefix("http://"))
    {
        // Drop the host.
        rest = after_scheme
            .split_once('/')
            .map(|(_, path)| path)
            .unwrap_or("");
    } else if let Some(after_user) = rest.strip_prefix("git@") {
        rest = after_user
            .split_once(':')
            .map(|(_, path)| path)
            .unwrap_or("");
    }

    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let segments: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() < 2 {
        return Err(format!(
            "\"{}\" is not a repository. Use owner/repo or a GitHub URL.",
            input.trim()
        ));
    }

    let owner = segments[0];
    let repo = segments[1].strip_suffix(".git").unwrap_or(segments[1]);
    for (label, value) in [("owner", owner), ("repository", repo)] {
        let valid = !value.is_empty()
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !valid {
            return Err(format!("\"{value}\" is not a valid {label} name."));
        }
    }

    // `/tree/<branch>` as copied from the GitHub UI. A branch may itself
    // contain slashes, so everything after `tree` is taken as the branch.
    let branch = match segments.get(2) {
        Some(&"tree") if segments.len() > 3 => Some(segments[3..].join("/")),
        _ => None,
    };

    Ok(RepoRef {
        owner: owner.to_string(),
        repo: repo.to_string(),
        branch,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(input: &str) -> (String, String, Option<String>) {
        let r = parse(input).unwrap();
        (r.owner, r.repo, r.branch)
    }

    #[test]
    fn short_form() {
        assert_eq!(
            parsed("rust-lang/log"),
            ("rust-lang".into(), "log".into(), None)
        );
        assert_eq!(parsed("  a/b  "), ("a".into(), "b".into(), None));
    }

    #[test]
    fn https_urls() {
        assert_eq!(
            parsed("https://github.com/rust-lang/log"),
            ("rust-lang".into(), "log".into(), None)
        );
        assert_eq!(
            parsed("https://github.com/rust-lang/log.git"),
            ("rust-lang".into(), "log".into(), None)
        );
        assert_eq!(
            parsed("https://github.com/rust-lang/log/"),
            ("rust-lang".into(), "log".into(), None)
        );
        assert_eq!(
            parsed("https://ghe.example.com/team/app?tab=readme#top"),
            ("team".into(), "app".into(), None)
        );
    }

    #[test]
    fn tree_urls_carry_the_branch() {
        assert_eq!(
            parsed("https://github.com/a/b/tree/main"),
            ("a".into(), "b".into(), Some("main".into()))
        );
        assert_eq!(
            parsed("https://github.com/a/b/tree/feature/login"),
            ("a".into(), "b".into(), Some("feature/login".into()))
        );
    }

    #[test]
    fn ssh_urls() {
        assert_eq!(
            parsed("git@github.com:rust-lang/log.git"),
            ("rust-lang".into(), "log".into(), None)
        );
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse("").is_err());
        assert!(parse("just-one-part").is_err());
        assert!(parse("https://github.com/").is_err());
        assert!(parse("bad owner/repo").is_err());
    }
}
