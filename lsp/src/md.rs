//! Markdown helpers shared by hovers and generated documents.

use crate::autolinks::{self, Autolink};

/// Escapes characters that Markdown would otherwise interpret.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' | '`' | '*' | '_' | '[' | ']' | '#' | '|' | '~' => {
                out.push('\\');
                out.push(ch);
            }
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

/// One line of text as Markdown: escaped, with autolinks turned into links.
pub fn text(s: &str, links: &[Autolink]) -> String {
    autolinks::render(s, links, escape)
}

/// A commit message as Markdown: escaped and autolinked, with line breaks kept.
pub fn message(message: &str, links: &[Autolink]) -> String {
    message
        .trim()
        .lines()
        .map(|l| text(l, links))
        .collect::<Vec<_>>()
        .join("  \n")
}

/// `` `code` `` that stays valid when the text itself contains backticks.
pub fn code(s: &str) -> String {
    let fence = if s.contains('`') { "``" } else { "`" };
    let pad = if s.starts_with('`') || s.ends_with('`') { " " } else { "" };
    format!("{fence}{pad}{s}{pad}{fence}")
}

/// A Markdown link. Parentheses and spaces in the target are percent-encoded.
pub fn link(label: &str, target: &str) -> String {
    format!("[{label}]({})", target.replace(' ', "%20").replace('(', "%28").replace(')', "%29"))
}

/// A fenced code block whose fence is longer than any backtick run in `body`.
pub fn fence(lang: &str, body: &str) -> String {
    let longest = body
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}{lang}\n{}\n{fence}", body.trim_end_matches('\n'))
}

/// File-name-safe version of `s`.
pub fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' })
        .collect()
}

/// A bar of `width` cells for `value / max` (at least one cell for non-zero values).
pub fn bar(value: f64, max: f64, width: usize) -> String {
    if value <= 0.0 || max <= 0.0 {
        return String::new();
    }
    let cells = ((value / max) * width as f64).round().clamp(1.0, width as f64) as usize;
    "█".repeat(cells)
}

/// `▁▂▃▄▅▆▇█` sparkline; zero values are shown as `·`.
pub fn sparkline(values: &[f64]) -> String {
    const LEVELS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let max = values.iter().cloned().fold(0.0, f64::max);
    values
        .iter()
        .map(|&v| {
            if v <= 0.0 || max <= 0.0 {
                '·'
            } else {
                LEVELS[(((v / max) * 7.0).round() as usize).min(7)]
            }
        })
        .collect()
}

/// `+12 −3` (with a true minus sign).
pub fn churn(added: u64, deleted: u64) -> String {
    format!("+{added} −{deleted}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping_and_helpers() {
        assert_eq!(escape("fix *bold* <b> #1"), "fix \\*bold\\* &lt;b&gt; \\#1");
        assert_eq!(message("subject\n\nbody line", &[]), "subject  \n  \nbody line");
        assert_eq!(sanitize("src/a b.rs"), "src_a_b.rs");
        assert_eq!(code("a`b"), "``a`b``");
        assert_eq!(link("x", "file:///C:/a b/(1).rs"), "[x](file:///C:/a%20b/%281%29.rs)");
        assert_eq!(fence("diff", "+a ``` b\n"), "````diff\n+a ``` b\n````");
        assert_eq!(bar(1.0, 10.0, 10), "█");
        assert_eq!(bar(0.0, 10.0, 10), "");
        assert_eq!(sparkline(&[0.0, 1.0, 8.0]), "·▂█");
    }
}
