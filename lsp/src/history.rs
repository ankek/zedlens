//! `git log` record parsing for the generated documents (line history, file
//! timeline, branch comparison, hotspots), plus line mapping between the
//! working tree and `HEAD`.

/// Record format: `\x1e` starts a record, `\x1f` separates the header fields and
/// `\x1d` ends the message; whatever follows (a `-L` patch or `--numstat` lines)
/// is kept in `LogEntry::rest`. Uses the mailmap-aware `%aN`/`%aE`.
pub const LOG_FORMAT: &str = "--format=%x1e%H%x1f%P%x1f%aN%x1f%aE%x1f%at%x1f%s%x1f%b%x1d";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LogEntry {
    pub sha: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    /// Author time, epoch seconds.
    pub time: i64,
    pub subject: String,
    pub body: String,
    pub rest: String,
}

pub fn parse_log(out: &str) -> Vec<LogEntry> {
    out.split('\x1e')
        .filter_map(|record| {
            let (head, rest) = record.split_once('\x1d').unwrap_or((record, ""));
            let mut f = head.splitn(7, '\x1f');
            let sha = f.next()?.trim().to_string();
            if sha.is_empty() {
                return None;
            }
            Some(LogEntry {
                sha,
                parents: f.next()?.split_whitespace().map(str::to_string).collect(),
                author: f.next()?.to_string(),
                email: f.next()?.to_string(),
                time: f.next()?.trim().parse().unwrap_or(0),
                subject: f.next()?.to_string(),
                body: f.next().unwrap_or("").trim().to_string(),
                rest: rest.trim_matches(['\n', '\r']).to_string(),
            })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct NumStat {
    /// `None` for binary files.
    pub added: Option<u64>,
    pub deleted: Option<u64>,
    /// Path after the change.
    pub path: String,
    /// Path before the change, for renames.
    pub old_path: Option<String>,
}

impl NumStat {
    pub fn churn(&self) -> u64 {
        self.added.unwrap_or(0) + self.deleted.unwrap_or(0)
    }
}

/// Parses `--numstat` lines (`added<TAB>deleted<TAB>path`), including the
/// rename forms `old => new` and `dir/{old => new}/file`.
pub fn parse_numstat(text: &str) -> Vec<NumStat> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim_end_matches('\r');
            let mut parts = line.splitn(3, '\t');
            let added = parts.next()?;
            let deleted = parts.next()?;
            let path = parts.next()?;
            if path.is_empty() {
                return None;
            }
            let (old_path, path) = split_rename(path);
            Some(NumStat {
                added: added.parse().ok(),
                deleted: deleted.parse().ok(),
                path,
                old_path,
            })
        })
        .collect()
}

/// `a/{b => c}/d` → (Some("a/b/d"), "a/c/d"); `x => y` → (Some("x"), "y").
fn split_rename(path: &str) -> (Option<String>, String) {
    if let (Some(open), Some(close)) = (path.find('{'), path.rfind('}')) {
        if open < close {
            if let Some((old, new)) = path[open + 1..close].split_once(" => ") {
                let (pre, post) = (&path[..open], &path[close + 1..]);
                let join = |mid: &str| {
                    format!("{pre}{mid}{post}").replace("//", "/").trim_start_matches('/').to_string()
                };
                return (Some(join(old)), join(new));
            }
        }
    }
    match path.split_once(" => ") {
        Some((old, new)) => (Some(old.to_string()), new.to_string()),
        None => (None, crate::git::unquote(path)),
    }
}

/// From a `git log -L` patch: the file path at that commit (`+++ b/…`) and the
/// hunks (from the first `@@` on).
pub fn split_patch(patch: &str) -> (Option<String>, String) {
    let mut path = None;
    let mut hunks = Vec::new();
    let mut in_hunks = false;
    for line in patch.lines() {
        if !in_hunks {
            if let Some(p) = line.strip_prefix("+++ b/") {
                path = Some(crate::git::unquote(p));
            } else if line.starts_with("@@") {
                in_hunks = true;
            }
        }
        if in_hunks {
            hunks.push(line);
        }
    }
    (path, hunks.join("\n"))
}

/// Maps 1-based working-tree lines `start..=end` to `HEAD` lines using a `-U0`
/// diff of `HEAD` against the working tree. Lines that only exist in the working
/// tree are dropped from the range; `None` when no committed line is left.
pub fn map_range_to_head(diff_u0: &str, start: u32, end: u32) -> Option<(u32, u32)> {
    // Each hunk: (old_start, old_count, new_start, new_count).
    let hunks: Vec<(u32, u32, u32, u32)> = diff_u0.lines().filter_map(parse_hunk_header).collect();
    let map = |n: u32, is_start: bool| -> u32 {
        let mut delta: i64 = 0;
        for &(a, b, c, d) in &hunks {
            if d > 0 && n >= c && n < c + d {
                // A changed or added line: move to the nearest unchanged neighbour.
                return match (b > 0, is_start) {
                    (true, true) => a,
                    (true, false) => a + b - 1,
                    (false, true) => a + 1,
                    (false, false) => a,
                };
            }
            let new_end = if d == 0 { c } else { c + d - 1 };
            if n <= new_end && !(d == 0 && n > c) {
                break;
            }
            delta += d as i64 - b as i64;
        }
        (n as i64 - delta).max(0) as u32
    };
    let (s, e) = (map(start, true), map(end, false));
    (s >= 1 && s <= e).then_some((s, e))
}

/// `@@ -a[,b] +c[,d] @@` → (a, b, c, d); counts default to 1.
fn parse_hunk_header(line: &str) -> Option<(u32, u32, u32, u32)> {
    let rest = line.strip_prefix("@@ ")?;
    let mut parts = rest.split(' ');
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let range = |s: &str| -> Option<(u32, u32)> {
        match s.split_once(',') {
            Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
            None => Some((s.parse().ok()?, 1)),
        }
    };
    let (a, b) = range(old)?;
    let (c, d) = range(new)?;
    Some((a, b, c, d))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_log_records() {
        let out = "\x1eaaa\x1fp1 p2\x1fAlice\x1fa@x.org\x1f1700000000\x1fFix #1\x1fBody line\n\nmore\n\x1d\n\n3\t1\tsrc/a.rs\n-\t-\timg.png\n\
                   \x1ebbb\x1f\x1fBob\x1fb@x.org\x1f1690000000\x1fInit\x1f\x1d\n";
        let log = parse_log(out);
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].parents, ["p1", "p2"]);
        assert_eq!(log[0].body, "Body line\n\nmore");
        let stats = parse_numstat(&log[0].rest);
        assert_eq!(stats.len(), 2);
        assert_eq!((stats[0].added, stats[0].deleted, stats[0].churn()), (Some(3), Some(1), 4));
        assert_eq!(stats[1].added, None);
        assert_eq!(log[1].parents.len(), 0);
        assert_eq!(log[1].subject, "Init");
        assert_eq!(log[1].rest, "");
    }

    #[test]
    fn numstat_renames() {
        let s = parse_numstat("1\t2\tsrc/{old => new}/a.rs\n0\t0\told.rs => new.rs\n4\t0\t{ => sub}/b.rs\n");
        assert_eq!(s[0].path, "src/new/a.rs");
        assert_eq!(s[0].old_path.as_deref(), Some("src/old/a.rs"));
        assert_eq!(s[1].path, "new.rs");
        assert_eq!(s[1].old_path.as_deref(), Some("old.rs"));
        assert_eq!(s[2].path, "sub/b.rs");
        assert_eq!(s[2].old_path.as_deref(), Some("b.rs"));
    }

    #[test]
    fn splits_line_log_patch() {
        let patch = "diff --git a/old.rs b/new.rs\n--- a/old.rs\n+++ b/new.rs\n@@ -1,1 +1,1 @@\n-a\n+b";
        let (path, hunks) = split_patch(patch);
        assert_eq!(path.as_deref(), Some("new.rs"));
        assert_eq!(hunks, "@@ -1,1 +1,1 @@\n-a\n+b");
    }

    #[test]
    fn maps_working_lines_to_head() {
        // Two lines inserted after HEAD line 2; HEAD line 5 replaced by two lines.
        let diff = "@@ -2,0 +3,2 @@\n+x\n+y\n@@ -5 +7,2 @@\n-old\n+n1\n+n2\n";
        assert_eq!(map_range_to_head(diff, 1, 2), Some((1, 2)));
        assert_eq!(map_range_to_head(diff, 5, 6), Some((3, 4)));
        // Range starting in the inserted lines starts at the next HEAD line.
        assert_eq!(map_range_to_head(diff, 3, 5), Some((3, 3)));
        // Only inserted lines: nothing committed.
        assert_eq!(map_range_to_head(diff, 3, 4), None);
        // Replaced lines map onto the old line.
        assert_eq!(map_range_to_head(diff, 7, 8), Some((5, 5)));
        assert_eq!(map_range_to_head(diff, 9, 9), Some((6, 6)));
        // Deletion: `@@ -3,2 +2,0 @@` removes HEAD lines 3-4.
        assert_eq!(map_range_to_head("@@ -3,2 +2,0 @@\n-a\n-b\n", 3, 3), Some((5, 5)));
        assert_eq!(map_range_to_head("", 4, 6), Some((4, 6)));
    }
}
