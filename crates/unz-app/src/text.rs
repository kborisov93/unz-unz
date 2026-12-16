//! Text that can be selected with the mouse and copied (Ctrl+C / Cmd+C): log
//! lines and error messages, which people paste into a report or a search.
//!
//! GPUI's plain text can't be selected; GPUI Kit's `TextView` can, but it reads
//! Markdown, so the text is escaped first and comes out exactly as written.

use gpui_kit::component::text::TextView;
use gpui_kit::*;

/// `text`, selectable. `id` must be unique in the window.
pub fn selectable(id: impl Into<ElementId>, text: &str) -> TextView {
    TextView::markdown(id, escape(text)).selectable(true)
}

/// Backslash before every ASCII punctuation mark: CommonMark then shows each as
/// itself (no emphasis, links, headings or lists). Line breaks become spaces.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    for c in text.chars() {
        match c {
            '\n' | '\r' => out.push(' '),
            c if c.is_ascii_punctuation() => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::escape;

    #[test]
    fn markdown_characters_are_escaped() {
        assert_eq!(escape("a_b *c* #1"), "a\\_b \\*c\\* \\#1");
        assert_eq!(escape("line\nnext"), "line next");
        assert_eq!(escape("Ünïcode – fine"), "Ünïcode – fine");
    }
}
