//! Fuzzy text similarity: a port of rapidfuzz's `token_set_ratio`, which the
//! Python version used. The matcher's thresholds (80 for a title, 60 for an
//! artist, ...) were tuned against its exact numbers, so this follows its
//! algorithm step by step rather than using a similar-but-different crate.

use std::collections::BTreeSet;

/// How similar two texts are as *sets of words*, 0-100. Word order and repeated
/// words don't matter, and when every word of one text is in the other it's 100:
/// `token_set_ratio("lowfield", "kesta lowfield original mix") == 100.0`.
pub fn token_set_ratio(a: &str, b: &str) -> f64 {
    // BTreeSet keeps the words sorted, like Python's sorted(set(...)).
    let tokens_a: BTreeSet<&str> = a.split_whitespace().collect();
    let tokens_b: BTreeSet<&str> = b.split_whitespace().collect();
    if tokens_a.is_empty() || tokens_b.is_empty() {
        return 0.0;
    }
    let common: Vec<&str> = tokens_a.intersection(&tokens_b).copied().collect();
    let only_a: Vec<&str> = tokens_a.difference(&tokens_b).copied().collect();
    let only_b: Vec<&str> = tokens_b.difference(&tokens_a).copied().collect();

    // one text is a subset of the other
    if !common.is_empty() && (only_a.is_empty() || only_b.is_empty()) {
        return 100.0;
    }

    let only_a = only_a.join(" ");
    let only_b = only_b.join(" ");
    let (ab_len, ba_len) = (chars(&only_a), chars(&only_b));
    let sect_len = chars(&common.join(" "));
    let sep = usize::from(sect_len != 0); // the space between the common words and the rest

    // compare "common + only_a" with "common + only_b"; the common part is identical,
    // so their distance is the distance between the differing parts
    let sect_ab_len = sect_len + sep + ab_len;
    let sect_ba_len = sect_len + sep + ba_len;
    let result = norm(indel_distance(&only_a, &only_b), sect_ab_len + sect_ba_len);
    if sect_len == 0 {
        return result;
    }
    // ...and each of those with the common part alone
    let sect_ab = norm(sep + ab_len, sect_len + sect_ab_len);
    let sect_ba = norm(sep + ba_len, sect_len + sect_ba_len);
    result.max(sect_ab).max(sect_ba)
}

/// How similar two texts are character by character, 0-100 (rapidfuzz's `ratio`).
pub fn ratio(a: &str, b: &str) -> f64 {
    norm(indel_distance(a, b), chars(a) + chars(b))
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

/// A distance turned into a 0-100 similarity.
fn norm(distance: usize, total_len: usize) -> f64 {
    if total_len == 0 {
        100.0
    } else {
        100.0 - 100.0 * distance as f64 / total_len as f64
    }
}

/// How many characters must be inserted or deleted to turn `a` into `b`:
/// everything outside their longest common subsequence.
fn indel_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    // Longest common subsequence, keeping one row of the usual table at a time.
    let mut row = vec![0usize; b.len() + 1];
    for &ca in &a {
        let mut diagonal = 0; // row[j - 1] from the previous row
        for (j, &cb) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = if ca == cb { diagonal + 1 } else { above.max(row[j]) };
            diagonal = above;
        }
    }
    a.len() + b.len() - 2 * row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subsets_and_orders() {
        assert_eq!(token_set_ratio("lowfield", "kesta lowfield original mix"), 100.0);
        assert_eq!(token_set_ratio("b a", "a b"), 100.0);
        assert_eq!(token_set_ratio("", "a"), 0.0);
        assert_eq!(token_set_ratio("abc", "xyz"), 0.0);
        assert_eq!(indel_distance("kitten", "sitting"), 5);
    }
}
