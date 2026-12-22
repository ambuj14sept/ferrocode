//! Git object hashing.
//!
//! GitHub identifies every file version by its git blob SHA-1. Computing the
//! same hash locally lets the editor tell "modified" from "typed and then
//! undone" without keeping a copy of the original text around, and lets the
//! commit pipeline verify that GitHub stored exactly what was sent.

use sha1::{Digest, Sha1};

/// The SHA-1 git assigns to a blob with this content.
pub fn blob_sha(content: &[u8]) -> String {
    let mut hasher = Sha1::new();
    hasher.update(format!("blob {}\0", content.len()).as_bytes());
    hasher.update(content);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// First seven characters of a SHA, the way git abbreviates them.
pub fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_git_for_known_blobs() {
        // Values from `git hash-object`.
        assert_eq!(blob_sha(b""), "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
        assert_eq!(
            blob_sha(b"hello\n"),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
        assert_eq!(
            blob_sha(b"hello world\n"),
            "3b18e512dba79e4c8300dd08aeb37f8e728b8dad"
        );
    }

    #[test]
    fn hashes_bytes_not_chars() {
        // "é" is two bytes in UTF-8; the header must carry the byte length.
        let text = "é\n";
        assert_eq!(text.len(), 3);
        assert_ne!(blob_sha(text.as_bytes()), blob_sha(b"e\n"));
    }

    #[test]
    fn short_is_safe_on_short_input() {
        assert_eq!(short("abc"), "abc");
        assert_eq!(short("0123456789"), "0123456");
    }
}
