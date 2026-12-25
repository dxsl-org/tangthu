//! Pure UI view helpers: `[[` wikilink autocomplete trigger & insertion, Markdown syntax
//! highlighting, and CSV domain parsing.

use lipos::prelude::widget::Color;
use lipos::widgets::CodeStyle;
use std::ops::Range;

/// Detects an open `[[<prefix>` token at the end of `body` (no closing `]]` yet), returning
/// `Some(prefix)` when the `[[` autocomplete popup should be shown.
pub fn active_wikilink_prefix(body: &str) -> Option<&str> {
    let open = body.rfind("[[")?;
    let after = &body[open + 2..];
    if after.contains("]]") || after.contains('\n') || after.len() > 64 {
        return None;
    }
    Some(after)
}

/// Replaces the trailing open `[[<prefix>` with `[[<chosen_slug>]]`.
pub fn apply_wikilink_completion(body: &str, chosen_slug: &str) -> String {
    if let Some(open) = body.rfind("[[") {
        let after = &body[open + 2..];
        if !after.contains("]]") && !after.contains('\n') {
            return format!("{}[[{}]]", &body[..open], chosen_slug);
        }
    }
    format!("{body}[[{chosen_slug}]]")
}

/// Parses comma-separated domain slugs from the ACL editor text field.
pub fn parse_domain_csv(input: &str) -> Vec<String> {
    input
        .split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

const CODE_KEYWORDS: &[&str] = &[
    "fn", "let", "mut", "for", "in", "if", "else", "match", "return", "pub", "use", "struct",
    "enum", "impl", "trait", "async", "await", "SELECT", "FROM", "WHERE", "CREATE", "TABLE",
];

/// Lightweight Rust/SQL syntax highlighter plugged into `lipos::widgets::Markdown`.
pub fn highlight_code(_lang: &str, code: &str) -> Vec<(Range<usize>, CodeStyle)> {
    let mut out = Vec::new();
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if code[i..].starts_with("//") || code[i..].starts_with("--") {
            let end = code[i..].find('\n').map_or(code.len(), |n| i + n);
            out.push((
                i..end,
                CodeStyle {
                    color: Some(Color::rgb(110, 120, 130)),
                    ..CodeStyle::default()
                },
            ));
            i = end;
        } else if c == b'"' || c == b'\'' {
            let end = code[i + 1..]
                .find(c as char)
                .map_or(code.len(), |n| i + n + 2);
            out.push((
                i..end,
                CodeStyle {
                    color: Some(Color::rgb(40, 140, 60)),
                    ..CodeStyle::default()
                },
            ));
            i = end;
        } else if c.is_ascii_alphabetic() {
            let end = code[i..]
                .find(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
                .map_or(code.len(), |n| i + n);
            if CODE_KEYWORDS.contains(&&code[i..end]) {
                out.push((
                    i..end,
                    CodeStyle {
                        bold: true,
                        color: Some(Color::rgb(155, 45, 165)),
                        ..CodeStyle::default()
                    },
                ));
            }
            i = end;
        } else {
            i += code[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    out
}
