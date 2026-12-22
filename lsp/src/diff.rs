//! Unified-diff hunk extraction for the "changes" hover.

/// Returns the hunk (header plus body lines) of a `-U0` diff whose new-side range
/// contains the 1-based `new_line`.
pub fn hunk_for_line(diff: &str, new_line: u32) -> Option<String> {
    let mut lines = diff.lines().peekable();
    while let Some(line) = lines.next() {
        let Some((start, count)) = parse_new_range(line) else {
            continue;
        };
        let mut body = vec![line.to_string()];
        while let Some(next) = lines.peek() {
            if next.starts_with("@@") || next.starts_with("diff ") {
                break;
            }
            body.push(lines.next().unwrap_or_default().to_string());
        }
        if count > 0 && start <= new_line && new_line < start + count {
            return Some(body.join("\n"));
        }
    }
    None
}

/// Parses `@@ -a,b +c,d @@` and returns `(c, d)`; `d` defaults to 1.
fn parse_new_range(line: &str) -> Option<(u32, u32)> {
    let rest = line.strip_prefix("@@ ")?;
    let plus = rest.split(' ').find(|p| p.starts_with('+'))?;
    let plus = &plus[1..];
    let (start, count) = match plus.split_once(',') {
        Some((s, c)) => (s.parse().ok()?, c.parse().ok()?),
        None => (plus.parse().ok()?, 1),
    };
    Some((start, count))
}

/// Limits a hunk to `max` body lines.
pub fn truncate_hunk(hunk: &str, max: usize) -> String {
    let lines: Vec<&str> = hunk.lines().collect();
    if lines.len() <= max + 1 {
        return hunk.to_string();
    }
    let mut out = lines[..max + 1].join("\n");
    out.push_str(&format!("\n… {} more lines", lines.len() - max - 1));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIFF: &str = "diff --git a/x b/x\n\
index 1..2 100644\n\
--- a/x\n\
+++ b/x\n\
@@ -1 +1 @@\n\
-old one\n\
+new one\n\
@@ -5,0 +6,2 @@ fn ctx()\n\
+added a\n\
+added b\n\
@@ -9,2 +10,0 @@\n\
-gone\n\
-gone too\n";

    #[test]
    fn finds_hunks() {
        assert_eq!(hunk_for_line(DIFF, 1).unwrap(), "@@ -1 +1 @@\n-old one\n+new one");
        assert_eq!(
            hunk_for_line(DIFF, 7).unwrap(),
            "@@ -5,0 +6,2 @@ fn ctx()\n+added a\n+added b"
        );
        assert_eq!(hunk_for_line(DIFF, 8), None);
        assert_eq!(hunk_for_line(DIFF, 10), None);
    }

    #[test]
    fn truncates() {
        let h = "@@ -1,3 +1,3 @@\n-a\n-b\n-c\n+a\n+b\n+c";
        assert_eq!(truncate_hunk(h, 2), "@@ -1,3 +1,3 @@\n-a\n-b\n… 4 more lines");
        assert_eq!(truncate_hunk(h, 10), h);
    }
}
