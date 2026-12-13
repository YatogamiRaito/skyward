//! Switching off, for a measurement, what the recovery does to go faster:
//! the words in `/tmp/skyward-off`, which lives in memory and is gone at
//! the next start. Without the file everything is on.

use std::fs;

/// Where the words are read from.
const FILE: &str = "/tmp/skyward-off";

/// Whether `what` is switched off for now.
pub fn switched_off(what: &str) -> bool {
    fs::read_to_string(FILE).is_ok_and(|words| listed(&words, what))
}

/// Whether `words`, split at white space and commas, names `what`.
fn listed(words: &str, what: &str) -> bool {
    words.split(|c: char| c.is_whitespace() || c == ',').any(|w| w == what)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_matched_whole_whatever_separates_them() {
        assert!(listed("ufs readahead\n", "readahead"));
        assert!(listed("pump,ufs", "ufs"));
        assert!(!listed("ufsx readaheads", "ufs"));
        assert!(!listed("", "pump"));
    }
}
