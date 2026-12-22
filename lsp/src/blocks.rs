//! Language-agnostic top-level blocks for the per-block code lenses.
//!
//! GitLens takes symbols from other language servers, which a Zed language
//! server cannot ask for. Indentation is a good stand-in: a block starts at an
//! unindented line that follows a blank line or indented code, and runs until the
//! next such start. Leading comments, attributes and decorators stay with the
//! item below them, and closing lines (`}`, `end`, `)`) stay with the item above.

/// `(first, last)` 0-based line ranges of blocks with at least `min_lines` lines.
pub fn top_level_blocks(text: &str, min_lines: usize) -> Vec<(usize, usize)> {
    let lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    let mut starts = Vec::new();
    let mut prev_blank_or_indented = true;
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            prev_blank_or_indented = true;
            continue;
        }
        let indented = line.starts_with([' ', '\t']);
        let closer = is_closer(trimmed);
        if !indented && !closer && prev_blank_or_indented {
            starts.push(i);
        }
        prev_blank_or_indented = indented || closer;
    }
    let mut blocks = Vec::new();
    for (k, &start) in starts.iter().enumerate() {
        let mut end = starts.get(k + 1).map(|&n| n - 1).unwrap_or(lines.len().saturating_sub(1));
        while end > start && lines[end].trim().is_empty() {
            end -= 1;
        }
        if end + 1 - start >= min_lines.max(1) {
            blocks.push((start, end));
        }
    }
    blocks
}

fn is_closer(trimmed: &str) -> bool {
    trimmed.starts_with(['}', ')', ']'])
        || trimmed == "end"
        || trimmed.starts_with("end ")
        || trimmed.starts_with("</")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_rust_and_python_blocks() {
        let rust = "use a;\nuse b;\n\n/// Doc\n#[test]\nfn f() {\n    x();\n    y();\n}\n\nfn g() {\n    z();\n}\n";
        assert_eq!(top_level_blocks(rust, 1), vec![(0, 1), (3, 8), (10, 12)]);
        assert_eq!(top_level_blocks(rust, 5), vec![(3, 8)]);

        let py = "@deco\ndef a():\n    pass\n\n\nclass B:\n    def m(self):\n        pass\n";
        assert_eq!(top_level_blocks(py, 1), vec![(0, 2), (5, 7)]);

        assert!(top_level_blocks("", 1).is_empty());
        assert_eq!(top_level_blocks("one line", 1), vec![(0, 0)]);
        assert_eq!(top_level_blocks("fn a() {\n    x\n}\nfn b() {\n    y\n}", 1), vec![(0, 2), (3, 5)]);
    }
}
