//! The changelog (CHANGELOG.md), built into the program so the app can show
//! what's new after an update, offline and for exactly the version it is.

use crate::update::is_newer;

/// CHANGELOG.md as it was when this program was built.
pub const TEXT: &str = include_str!("../../../CHANGELOG.md");

/// The sections of a changelog, newest first: (version, Markdown starting with
/// its "## " heading). Versions are headed "## 1.2.3 (date)".
pub fn sections(text: &str) -> Vec<(&str, &str)> {
    let mut starts: Vec<usize> = text.match_indices("\n## ").map(|(i, _)| i + 1).collect();
    if text.starts_with("## ") {
        starts.insert(0, 0);
    }
    starts
        .iter()
        .enumerate()
        .filter_map(|(n, &start)| {
            let end = starts.get(n + 1).copied().unwrap_or(text.len());
            let section = text[start..end].trim_end();
            let version = section[3..].split_whitespace().next()?;
            Some((version, section))
        })
        .collect()
}

/// What changed after `seen` up to `current`, newest first; `None` when nothing.
pub fn since(text: &str, seen: &str, current: &str) -> Option<String> {
    let parts: Vec<&str> = sections(text)
        .into_iter()
        .filter(|(v, _)| is_newer(v, seen) && !is_newer(v, current))
        .map(|(_, s)| s)
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// One version's section.
pub fn section<'a>(text: &'a str, version: &str) -> Option<&'a str> {
    sections(text).into_iter().find(|(v, _)| *v == version).map(|(_, s)| s)
}

/// Every version's section, newest first, without the file's own introduction.
pub fn all(text: &str) -> String {
    sections(text)
        .into_iter()
        .map(|(_, s)| s)
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "# Changelog\n\nIntro.\n\n## 0.2.0 (2027-01-02)\n\n- two\n\n## 0.1.1 (2026-12-16)\n\n- one-one\n\n## 0.1.0 (2026-12-14)\n\n- first\n";

    #[test]
    fn splits_by_version() {
        let s = sections(LOG);
        assert_eq!(
            s.iter().map(|(v, _)| *v).collect::<Vec<_>>(),
            ["0.2.0", "0.1.1", "0.1.0"]
        );
        assert_eq!(s[1].1, "## 0.1.1 (2026-12-16)\n\n- one-one");
    }

    #[test]
    fn what_is_new_since_a_version() {
        let new = since(LOG, "0.1.0", "0.2.0").unwrap();
        assert!(new.starts_with("## 0.2.0") && new.contains("one-one") && !new.contains("first"));
        assert_eq!(since(LOG, "0.1.1", "0.1.1"), None);
        // a changelog entry for a version that isn't out yet isn't shown
        assert!(!since(LOG, "0.1.0", "0.1.1").unwrap().contains("two"));
        assert!(!all(LOG).contains("Intro"));
    }

    #[test]
    fn the_real_changelog_has_this_version() {
        let versions: Vec<&str> = sections(TEXT).into_iter().map(|(v, _)| v).collect();
        assert!(
            versions.contains(&env!("CARGO_PKG_VERSION")),
            "CHANGELOG.md needs a section for {}: {versions:?}",
            env!("CARGO_PKG_VERSION")
        );
    }
}
