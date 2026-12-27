//! Finding things: which files a fuzzy query names (quick open), and where
//! a text query occurs in file contents (search).
//!
//! Pure functions, no I/O: everything here is unit-tested and shared by the
//! editor and the helper.

/// A fuzzy match: how well the query fits the text, and which characters of
/// the text it used (character positions, for showing them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fuzzy {
    pub score: i64,
    pub positions: Vec<usize>,
}

/// How well a matching character is placed.
const BONUS_BOUNDARY: i64 = 8; // the start, or right after / - _ . space
const BONUS_CAMEL: i64 = 4; // a lower-case letter followed by an upper-case one
const BONUS_CONSECUTIVE: i64 = 8; // right after the previous matched character
/// The cost of a gap between two matched characters.
const GAP: i64 = -3;
/// Scores below this mean "no match here".
const NONE: i64 = i64::MIN / 4;

/// Whether and how well `needle` fits `haystack`: every character of the
/// query appears in the text, in order, either case. Runs of adjacent
/// characters, word boundaries and brevity make a better fit.
pub fn fuzzy(needle: &str, haystack: &str) -> Option<Fuzzy> {
    let needle: Vec<char> = needle.chars().flat_map(|c| c.to_lowercase()).collect();
    let lowered: Vec<char> = haystack.chars().flat_map(|c| c.to_lowercase()).collect();
    let original: Vec<char> = haystack.chars().collect();
    if needle.is_empty() {
        return Some(Fuzzy {
            score: 0,
            positions: Vec::new(),
        });
    }
    let (n, m) = (needle.len(), lowered.len());
    if n > m {
        return None;
    }

    // best[i][j]: the best score for matching the first i+1 characters of
    // the query with the i-th of them at haystack position j. came[i][j]:
    // where the (i-1)-th character was matched in that best case.
    let mut best = vec![vec![NONE; m]; n];
    let mut came = vec![vec![usize::MAX; m]; n];
    for j in 0..m {
        if lowered[j] == needle[0] {
            best[0][j] = placement(&original, j);
        }
    }
    for i in 1..n {
        // The best earlier match that is not adjacent to `j`, kept running
        // as j moves: when j is reached, it holds the best of
        // best[i-1][0..=j-2]. A gap of any length costs the same.
        let mut distant = NONE;
        let mut distant_from = usize::MAX;
        for j in 0..m {
            if j >= 2 && best[i - 1][j - 2] > distant {
                distant = best[i - 1][j - 2];
                distant_from = j - 2;
            }
            if lowered[j] != needle[i] {
                continue;
            }
            let mut score = NONE;
            let mut from = usize::MAX;
            if j > 0 && best[i - 1][j - 1] > NONE {
                let adjacent = best[i - 1][j - 1] + BONUS_CONSECUTIVE;
                if adjacent > score {
                    score = adjacent;
                    from = j - 1;
                }
            }
            if distant > NONE && distant + GAP > score {
                score = distant + GAP;
                from = distant_from;
            }
            if score > NONE {
                best[i][j] = score + placement(&original, j);
                came[i][j] = from;
            }
        }
    }

    // The best way of matching the whole query, and where it ended.
    let mut end = usize::MAX;
    let mut score = NONE;
    for j in 0..m {
        if best[n - 1][j] > score {
            score = best[n - 1][j];
            end = j;
        }
    }
    if end == usize::MAX {
        return None;
    }
    let mut positions = vec![end];
    let mut j = end;
    for i in (1..n).rev() {
        j = came[i][j];
        positions.push(j);
    }
    positions.reverse();
    Some(Fuzzy {
        score,
        positions,
    })
}

/// How well-placed the haystack character at `j` is for a match.
fn placement(original: &[char], j: usize) -> i64 {
    if j == 0 {
        return BONUS_BOUNDARY;
    }
    let (before, this) = (original[j - 1], original[j]);
    if matches!(before, '/' | '\\' | '-' | '_' | '.' | ' ' | '(' | ')') {
        BONUS_BOUNDARY
    } else if before.is_lowercase() && this.is_uppercase() {
        BONUS_CAMEL
    } else {
        0
    }
}

/// Where a text query occurs in a line: 1-based, in characters.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TextMatch {
    pub line: u32,
    pub column: u32,
    /// The line the match is on, trimmed to a sensible length.
    pub text: String,
}

/// How long a matched line is kept; longer ones are cut short.
const SNIPPET: usize = 240;
/// At most this many matches are returned for one file.
pub const MAX_MATCHES_PER_FILE: usize = 200;

/// Every place `needle` occurs in `content`, line by line, either case
/// unless `case_sensitive`, and only between non-word characters when
/// `whole_word`. An empty needle matches nothing.
pub fn text_matches(
    content: &str,
    needle: &str,
    case_sensitive: bool,
    whole_word: bool,
) -> Vec<TextMatch> {
    let needle_chars: Vec<char> = needle.chars().collect();
    if needle_chars.is_empty() {
        return Vec::new();
    }
    let mut matches = Vec::new();
    for (number, line) in content.lines().enumerate() {
        let characters: Vec<char> = line.chars().collect();
        let mut at = 0;
        while at + needle_chars.len() <= characters.len() {
            let fits = characters[at..at + needle_chars.len()]
                .iter()
                .zip(&needle_chars)
                .all(|(there, wanted)| {
                    if case_sensitive {
                        there == wanted
                    } else {
                        there.to_lowercase().eq(wanted.to_lowercase())
                    }
                });
            if fits {
                let word_edge = |c: char| !c.is_alphanumeric() && c != '_';
                let before_ok = at == 0 || word_edge(characters[at - 1]);
                let after = at + needle_chars.len();
                let after_ok = after >= characters.len() || word_edge(characters[after]);
                if !whole_word || (before_ok && after_ok) {
                    if matches.len() < MAX_MATCHES_PER_FILE {
                        let snippet = if characters.len() <= SNIPPET {
                            characters.iter().collect::<String>()
                        } else {
                            // The match with a little of what comes before
                            // it, marked as cut short on either side.
                            let start = at.saturating_sub(40).min(characters.len() - SNIPPET);
                            let end = start + SNIPPET;
                            let mut text: String = characters[start..end].iter().collect();
                            if start > 0 {
                                text.insert(0, '…');
                            }
                            if end < characters.len() {
                                text.push('…');
                            }
                            text
                        };
                        matches.push(TextMatch {
                            line: number as u32 + 1,
                            column: at as u32 + 1,
                            text: snippet,
                        });
                    } else {
                        return matches;
                    }
                }
                at += needle_chars.len().max(1);
            } else {
                at += 1;
            }
        }
    }
    matches
}

#[cfg(test)]
mod tests {
    use super::*;

    fn positions_of(fuzzy: &Fuzzy) -> Vec<usize> {
        fuzzy.positions.clone()
    }

    #[test]
    fn a_query_must_appear_in_order() {
        assert!(fuzzy("main", "src/main.rs").is_some());
        assert!(fuzzy("mainrs", "src/main.rs").is_some());
        assert!(fuzzy("srcmrs", "src/main.rs").is_some());
        assert!(fuzzy("niam", "src/main.rs").is_none());
        assert!(fuzzy("main.rs!", "src/main.rs").is_none());
        assert!(fuzzy("x", "src/main.rs").is_none());
    }

    #[test]
    fn either_case_matches_but_boundaries_score() {
        let same = fuzzy("readme", "README.md").unwrap();
        assert_eq!(positions_of(&same), vec![0, 1, 2, 3, 4, 5]);
        let hit = fuzzy("mrs", "src/main.rs").unwrap();
        // "m" at the boundary after / scores better than one inside "main".
        assert_eq!(positions_of(&hit), vec![4, 9, 10]);
        let better = fuzzy("smain", "src/main.rs").unwrap();
        let worse = fuzzy("cmai", "src/main.rs").unwrap();
        assert!(better.score > worse.score, "runs and boundaries help");
    }

    #[test]
    fn a_shorter_fit_of_the_same_quality_scores_better() {
        let short = fuzzy("mai", "main.rs").unwrap();
        let long = fuzzy("mai", "a-make-it-longer.rs").unwrap();
        assert!(short.score > long.score, "{} vs {}", short.score, long.score);
    }

    #[test]
    fn an_empty_query_fits_everything() {
        let fuzzy = fuzzy("", "anything").unwrap();
        assert_eq!((fuzzy.score, fuzzy.positions), (0, vec![]));
    }

    #[test]
    fn text_matches_find_lines_columns_and_snippets() {
        let content = "fn main() {\n    println!(\"hello\");\n}\n\n// hello again\n";
        let matches = text_matches(content, "hello", false, false);
        assert_eq!(
            matches,
            vec![
                TextMatch {
                    line: 2,
                    column: 15,
                    text: "    println!(\"hello\");".to_string(),
                },
                TextMatch {
                    line: 5,
                    column: 4,
                    text: "// hello again".to_string(),
                },
            ]
        );
    }

    #[test]
    fn text_matches_honour_case_and_whole_words() {
        let content = "Hello there\nhello there\nhello_there\nsay hello!\n";
        assert_eq!(text_matches(content, "hello", true, false).len(), 3);
        assert_eq!(text_matches(content, "hello", false, false).len(), 4);
        // A underscore counts as part of a word, so hello_there is out.
        assert_eq!(text_matches(content, "hello", false, true).len(), 3);
    }

    #[test]
    fn text_matches_report_every_occurrence_on_a_line() {
        let matches = text_matches("one two one\n", "one", false, false);
        assert_eq!(
            matches.iter().map(|m| m.column).collect::<Vec<_>>(),
            vec![1, 9]
        );
    }

    #[test]
    fn long_lines_are_cut_short_and_files_capped() {
        let long = format!("{}needle", "x".repeat(600));
        let matches = text_matches(&long, "needle", false, false);
        assert_eq!(matches.len(), 1);
        let shown = matches[0].text.chars().count();
        assert!(
            shown >= SNIPPET && matches[0].text.starts_with('…'),
            "{shown} characters: {:?}",
            matches[0].text
        );
        assert!(matches[0].text.contains("needle"));

        let many = "hit\n".repeat(MAX_MATCHES_PER_FILE + 50);
        assert_eq!(text_matches(&many, "hit", false, false).len(), MAX_MATCHES_PER_FILE);
    }
}
