//! Turning a flat list of paths into the rows of an explorer view.

use std::collections::{BTreeMap, BTreeSet};

/// A file or directory in the explorer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    pub path: String,
    /// `Some` for a directory.
    pub children: Option<Vec<Node>>,
}

/// One visible line of the explorer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub path: String,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
}

#[derive(Default)]
struct DirBuilder {
    dirs: BTreeMap<String, DirBuilder>,
    files: BTreeSet<String>,
}

impl DirBuilder {
    fn insert(&mut self, path: &str) {
        match path.split_once('/') {
            Some((dir, rest)) => self.dirs.entry(dir.to_string()).or_default().insert(rest),
            None => {
                self.files.insert(path.to_string());
            }
        }
    }

    fn into_nodes(self, prefix: &str) -> Vec<Node> {
        let join = |name: &str| {
            if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}/{name}")
            }
        };
        let mut dirs: Vec<Node> = self
            .dirs
            .into_iter()
            .map(|(name, builder)| {
                let path = join(&name);
                Node {
                    children: Some(builder.into_nodes(&path)),
                    name,
                    path,
                }
            })
            .collect();
        let mut files: Vec<Node> = self
            .files
            .into_iter()
            .map(|name| Node {
                path: join(&name),
                name,
                children: None,
            })
            .collect();
        // Directories first, each group alphabetical ignoring case.
        let by_name = |a: &Node, b: &Node| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
        };
        dirs.sort_by(by_name);
        files.sort_by(by_name);
        dirs.extend(files);
        dirs
    }
}

/// Builds the directory hierarchy for a set of file paths.
pub fn build<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<Node> {
    let mut root = DirBuilder::default();
    for path in paths {
        let path = path.trim_matches('/');
        if !path.is_empty() {
            root.insert(path);
        }
    }
    root.into_nodes("")
}

/// The rows to draw, given which directories are expanded.
pub fn flatten(nodes: &[Node], expanded: &BTreeSet<String>) -> Vec<Row> {
    fn walk(nodes: &[Node], depth: usize, expanded: &BTreeSet<String>, out: &mut Vec<Row>) {
        for node in nodes {
            out.push(Row {
                path: node.path.clone(),
                name: node.name.clone(),
                depth,
                is_dir: node.children.is_some(),
            });
            if let Some(children) = &node.children {
                if expanded.contains(&node.path) {
                    walk(children, depth + 1, expanded, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(nodes, 0, expanded, &mut out);
    out
}

/// Files whose path contains `query` (case-insensitive), best matches first,
/// capped at `limit`. A match in the file name ranks above one in a directory.
pub fn search<'a>(paths: impl IntoIterator<Item = &'a str>, query: &str, limit: usize) -> Vec<Row> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(u8, &str)> = paths
        .into_iter()
        .filter_map(|path| {
            let lower = path.to_lowercase();
            let name = lower.rsplit('/').next().unwrap_or(&lower);
            let rank = if name.starts_with(&needle) {
                0
            } else if name.contains(&needle) {
                1
            } else if lower.contains(&needle) {
                2
            } else {
                return None;
            };
            Some((rank, path))
        })
        .collect();
    hits.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.len().cmp(&b.1.len()))
            .then_with(|| a.1.cmp(b.1))
    });
    hits.into_iter()
        .take(limit)
        .map(|(_, path)| Row {
            path: path.to_string(),
            name: path.rsplit('/').next().unwrap_or(path).to_string(),
            depth: 0,
            is_dir: false,
        })
        .collect()
}

/// The directories that contain `path`, outermost first.
pub fn ancestors(path: &str) -> Vec<String> {
    path.match_indices('/')
        .map(|(index, _)| path[..index].to_string())
        .collect()
}

/// Checks a path typed by the user for a new file. Returns the normalised path.
pub fn validate_new_path(input: &str) -> Result<String, String> {
    let path = input.trim().trim_matches('/').to_string();
    if path.is_empty() {
        return Err("Enter a file path, for example src/notes.md".into());
    }
    if path.contains('\\') {
        return Err("Use forward slashes in paths.".into());
    }
    for segment in path.split('/') {
        if segment.is_empty() {
            return Err("The path has an empty folder name (two slashes in a row).".into());
        }
        if segment == "." || segment == ".." {
            return Err("\".\" and \"..\" are not allowed in a path.".into());
        }
        if segment == ".git" {
            return Err("Git does not allow files inside a .git folder.".into());
        }
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATHS: [&str; 6] = [
        "src/ui/mod.rs",
        "README.md",
        "src/main.rs",
        "Cargo.toml",
        "docs/guide.md",
        "src/Zed.rs",
    ];

    fn names(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| {
                format!(
                    "{}{}{}",
                    "  ".repeat(r.depth),
                    r.name,
                    if r.is_dir { "/" } else { "" }
                )
            })
            .collect()
    }

    #[test]
    fn collapsed_shows_top_level_dirs_first() {
        let rows = flatten(&build(PATHS), &BTreeSet::new());
        assert_eq!(names(&rows), ["docs/", "src/", "Cargo.toml", "README.md"]);
    }

    #[test]
    fn expanded_dirs_show_children_sorted_ignoring_case() {
        let expanded = BTreeSet::from(["src".to_string(), "src/ui".to_string()]);
        let rows = flatten(&build(PATHS), &expanded);
        assert_eq!(
            names(&rows),
            [
                "docs/",
                "src/",
                "  ui/",
                "    mod.rs",
                "  main.rs",
                "  Zed.rs",
                "Cargo.toml",
                "README.md"
            ]
        );
        assert_eq!(rows[3].path, "src/ui/mod.rs");
    }

    #[test]
    fn child_of_collapsed_parent_stays_hidden() {
        // `src/ui` is expanded but `src` is not.
        let expanded = BTreeSet::from(["src/ui".to_string()]);
        let rows = flatten(&build(PATHS), &expanded);
        assert_eq!(rows.len(), 4);
    }

    #[test]
    fn search_ranks_file_name_matches_first() {
        let rows = search(PATHS, "ma", 10);
        assert_eq!(rows[0].path, "src/main.rs");

        let rows = search(PATHS, "SRC", 10);
        assert_eq!(rows.len(), 3);
        assert!(search(PATHS, "   ", 10).is_empty());
        assert_eq!(search(PATHS, "r", 2).len(), 2);
    }

    #[test]
    fn ancestors_of_nested_path() {
        assert_eq!(ancestors("a/b/c.rs"), ["a", "a/b"]);
        assert!(ancestors("top.rs").is_empty());
    }

    #[test]
    fn new_path_validation() {
        assert_eq!(validate_new_path(" /src/a.rs/ ").unwrap(), "src/a.rs");
        assert!(validate_new_path("").is_err());
        assert!(validate_new_path("a//b").is_err());
        assert!(validate_new_path("../x").is_err());
        assert!(validate_new_path(".git/config").is_err());
        assert!(validate_new_path("a\\b").is_err());
    }
}
