//! `git blame --incremental` runner and parser (semantics ported from GitLens's
//! MIT `packages/git-cli/src/parsers/blameParser.ts`).

use std::collections::HashMap;
use std::path::Path;

use crate::git::{unquote, Git};

/// SHA git reports for lines that are not committed yet
/// (`Commit::is_uncommitted` checks for all zeros, so only tests need it).
#[cfg(test)]
pub const UNCOMMITTED: &str = "0000000000000000000000000000000000000000";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Commit {
    pub sha: String,
    pub author: String,
    pub author_mail: String,
    /// Epoch seconds.
    pub author_time: i64,
    pub author_tz: String,
    pub committer: String,
    pub committer_mail: String,
    pub committer_time: i64,
    pub summary: String,
    pub previous_sha: Option<String>,
    pub previous_path: Option<String>,
    pub filename: String,
}

impl Commit {
    pub fn is_uncommitted(&self) -> bool {
        self.sha.bytes().all(|b| b == b'0')
    }

    pub fn short_sha(&self) -> &str {
        &self.sha[..self.sha.len().min(7)]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlameLine {
    /// Index into `Blame::commits`.
    pub commit: usize,
    /// 1-based line number in the blamed commit's version of the file.
    pub original_line: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Blame {
    pub commits: Vec<Commit>,
    index: HashMap<String, usize>,
    /// Indexed by 0-based final line number.
    pub lines: Vec<Option<BlameLine>>,
}

impl Blame {
    pub fn line(&self, line0: usize) -> Option<(&Commit, BlameLine)> {
        let l = (*self.lines.get(line0)?)?;
        Some((&self.commits[l.commit], l))
    }

    fn commit_index(&mut self, sha: &str) -> usize {
        if let Some(&i) = self.index.get(sha) {
            return i;
        }
        let i = self.commits.len();
        self.commits.push(Commit {
            sha: sha.to_string(),
            ..Default::default()
        });
        self.index.insert(sha.to_string(), i);
        i
    }

    /// `(author, line count)`, most lines first.
    pub fn authors(&self) -> Vec<(String, usize)> {
        self.authors_in(0, usize::MAX)
    }

    /// Like `authors`, for 0-based lines `first..=last`.
    pub fn authors_in(&self, first: usize, last: usize) -> Vec<(String, usize)> {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for l in self.range(first, last) {
            let c = &self.commits[l.commit];
            let name = if c.is_uncommitted() { "You" } else { c.author.as_str() };
            *counts.entry(name).or_default() += 1;
        }
        let mut v: Vec<(String, usize)> = counts.into_iter().map(|(k, n)| (k.to_string(), n)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        v
    }

    /// The most recent commit that touches a line, ignoring uncommitted lines.
    pub fn most_recent(&self) -> Option<&Commit> {
        self.most_recent_in(0, usize::MAX)
    }

    /// Like `most_recent`, for 0-based lines `first..=last`.
    pub fn most_recent_in(&self, first: usize, last: usize) -> Option<&Commit> {
        self.range(first, last)
            .map(|l| &self.commits[l.commit])
            .filter(|c| !c.is_uncommitted())
            .max_by_key(|c| c.author_time)
    }

    /// Author times of all committed lines (for the hover's age badge).
    pub fn line_times(&self) -> Vec<i64> {
        self.range(0, usize::MAX)
            .map(|l| &self.commits[l.commit])
            .filter(|c| !c.is_uncommitted())
            .map(|c| c.author_time)
            .collect()
    }

    fn range(&self, first: usize, last: usize) -> impl Iterator<Item = &BlameLine> {
        let end = last.saturating_add(1).min(self.lines.len());
        self.lines.get(first.min(end)..end).unwrap_or(&[]).iter().flatten()
    }
}

fn is_sha(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn parse_incremental(out: &str) -> Blame {
    let mut blame = Blame::default();
    // (commit index, original line, final line, line count)
    let mut current: Option<(usize, u32, u32, u32)> = None;

    for raw in out.lines() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let Some((idx, orig, fin, count)) = current else {
            let mut parts = line.split(' ');
            let (Some(sha), Some(o), Some(f), Some(n)) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            if !is_sha(sha) {
                continue;
            }
            let (Ok(o), Ok(f), Ok(n)) = (o.parse::<u32>(), f.parse::<u32>(), n.parse::<u32>()) else {
                continue;
            };
            let idx = blame.commit_index(sha);
            current = Some((idx, o, f, n));
            continue;
        };

        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        let c = &mut blame.commits[idx];
        match key {
            "author" => c.author = value.to_string(),
            "author-mail" => c.author_mail = value.trim_start_matches('<').trim_end_matches('>').to_string(),
            "author-time" => c.author_time = value.parse().unwrap_or(0),
            "author-tz" => c.author_tz = value.to_string(),
            "committer" => c.committer = value.to_string(),
            "committer-mail" => {
                c.committer_mail = value.trim_start_matches('<').trim_end_matches('>').to_string()
            }
            "committer-time" => c.committer_time = value.parse().unwrap_or(0),
            "summary" => c.summary = value.to_string(),
            "previous" => {
                if let Some((sha, path)) = value.split_once(' ') {
                    c.previous_sha = Some(sha.to_string());
                    c.previous_path = Some(unquote(path));
                }
            }
            "filename" => {
                c.filename = unquote(value);
                for i in 0..count {
                    let Some(final0) = ((fin + i) as usize).checked_sub(1) else {
                        continue;
                    };
                    if blame.lines.len() <= final0 {
                        blame.lines.resize(final0 + 1, None);
                    }
                    blame.lines[final0] = Some(BlameLine {
                        commit: idx,
                        original_line: orig + i,
                    });
                }
                current = None;
            }
            _ => {}
        }
    }
    blame
}

#[derive(Clone, Debug, Default)]
pub struct BlameOptions {
    pub ignore_whitespace: bool,
    pub custom_args: Vec<String>,
    /// Run with `-c core.autocrlf=input`. Set when the working file has CRLF
    /// line endings: a git without `autocrlf` (e.g. WSL's git on a repo checked
    /// out by Git for Windows) would otherwise report every line as uncommitted.
    /// Safe for repos that store CRLF blobs: git skips the conversion when the
    /// indexed blob already contains CR.
    pub crlf_input: bool,
}

/// Blames `rel` in `root`. With `contents`, blames that text (`--contents -`)
/// instead of the file on disk.
pub fn run_blame(
    git: &Git,
    root: &Path,
    rel: &str,
    contents: Option<&[u8]>,
    opts: &BlameOptions,
) -> Result<Blame, String> {
    let build = |with_ignore_revs: bool| {
        let mut args: Vec<String> = Vec::new();
        if opts.crlf_input {
            args.push("-c".into());
            args.push("core.autocrlf=input".into());
        }
        args.extend(["blame", "--root", "--incremental", "--encoding=utf-8"].iter().map(|s| s.to_string()));
        if opts.ignore_whitespace {
            args.push("-w".into());
        }
        args.extend(opts.custom_args.iter().cloned());
        let user_sets_ignore = opts.custom_args.iter().any(|a| a.starts_with("--ignore-revs-file"));
        if with_ignore_revs && !user_sets_ignore && root.join(".git-blame-ignore-revs").is_file() {
            args.push("--ignore-revs-file".into());
            args.push(".git-blame-ignore-revs".into());
        }
        if contents.is_some() {
            args.push("--contents".into());
            args.push("-".into());
        }
        args.push("--".into());
        args.push(rel.to_string());
        args
    };
    let out = match git.run(root, build(true), contents) {
        Ok(out) => out,
        Err(e) if e.contains("ignore-revs") => git.run(root, build(false), contents)?,
        Err(e) => return Err(e),
    };
    Ok(parse_incremental(&out))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA_A: &str = "1111111111111111111111111111111111111111";
    const SHA_B: &str = "2222222222222222222222222222222222222222";

    fn fixture() -> String {
        format!(
            "{SHA_B} 2 2 2\n\
             author Bob Example\n\
             author-mail <bob@example.com>\n\
             author-time 1700000500\n\
             author-tz +0100\n\
             committer Bob Example\n\
             committer-mail <bob@example.com>\n\
             committer-time 1700000500\n\
             committer-tz +0100\n\
             summary Change lines\n\
             previous {SHA_A} \"old name.rs\"\n\
             filename src/a.rs\n\
             {SHA_A} 1 1 1\n\
             author Alice Example\n\
             author-mail <alice@example.com>\n\
             author-time 1700000000\n\
             author-tz +0000\n\
             committer Alice Example\n\
             committer-mail <alice@example.com>\n\
             committer-time 1700000000\n\
             committer-tz +0000\n\
             summary Initial commit\n\
             boundary\n\
             filename src/a.rs\n\
             {SHA_A} 2 4 1\n\
             filename src/a.rs\n\
             {UNCOMMITTED} 5 5 1\n\
             author Not Committed Yet\n\
             author-mail <not.committed.yet>\n\
             author-time 1700001000\n\
             author-tz +0000\n\
             committer Not Committed Yet\n\
             committer-mail <not.committed.yet>\n\
             committer-time 1700001000\n\
             committer-tz +0000\n\
             summary Version of src/a.rs from src/a.rs\n\
             previous {SHA_B} src/a.rs\n\
             filename src/a.rs\n"
        )
    }

    #[test]
    fn parses_incremental_output() {
        let b = parse_incremental(&fixture());
        assert_eq!(b.lines.len(), 5);
        assert_eq!(b.commits.len(), 3);

        let (c, l) = b.line(0).unwrap();
        assert_eq!(c.sha, SHA_A);
        assert_eq!(c.author, "Alice Example");
        assert_eq!(c.author_mail, "alice@example.com");
        assert_eq!(l.original_line, 1);
        assert!(c.previous_sha.is_none());

        let (c, l) = b.line(2).unwrap();
        assert_eq!(c.sha, SHA_B);
        assert_eq!(l.original_line, 3);
        assert_eq!(c.previous_sha.as_deref(), Some(SHA_A));
        assert_eq!(c.previous_path.as_deref(), Some("old name.rs"));
        assert_eq!(c.author_time, 1700000500);

        let (c, l) = b.line(3).unwrap();
        assert_eq!(c.sha, SHA_A);
        assert_eq!(l.original_line, 2);

        let (c, _) = b.line(4).unwrap();
        assert!(c.is_uncommitted());
        assert!(b.line(5).is_none());

        let authors = b.authors();
        assert_eq!(authors[0], ("Alice Example".to_string(), 2));
        assert_eq!(authors[1], ("Bob Example".to_string(), 2));
        assert_eq!(b.most_recent().unwrap().sha, SHA_B);
    }

    /// Runs real git in a throwaway repository; skipped when git is missing.
    #[test]
    fn blames_real_repository_with_dirty_contents() {
        let git = Git::default();
        if git.run(Path::new("."), ["--version"], None).is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("lens-lsp-blame-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ident = [
            "-c", "user.name=Test User", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false",
        ];
        git.run(&dir, ["init", "-q"], None).unwrap();
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        git.run(&dir, ["add", "a.txt"], None).unwrap();
        let mut commit_args: Vec<&str> = ident.to_vec();
        commit_args.extend(["commit", "-q", "-m", "first"]);
        git.run(&dir, commit_args, None).unwrap();

        let clean = run_blame(&git, &dir, "a.txt", None, &BlameOptions::default()).unwrap();
        assert_eq!(clean.lines.len(), 2);
        assert_eq!(clean.line(0).unwrap().0.author, "Test User");
        assert_eq!(clean.line(1).unwrap().0.summary, "first");

        let dirty = run_blame(&git, &dir, "a.txt", Some(b"one\nchanged\nthree\n"), &BlameOptions::default())
            .unwrap();
        assert_eq!(dirty.lines.len(), 3);
        assert!(!dirty.line(0).unwrap().0.is_uncommitted());
        assert!(dirty.line(1).unwrap().0.is_uncommitted());
        assert!(dirty.line(2).unwrap().0.is_uncommitted());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// LF blob, CRLF working file, repo without autocrlf: the WSL-on-/mnt/c case.
    #[test]
    fn crlf_working_tree_is_not_reported_as_uncommitted() {
        let git = Git::default();
        if git.run(Path::new("."), ["--version"], None).is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("lens-lsp-crlf-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        git.run(&dir, ["init", "-q"], None).unwrap();
        git.run(&dir, ["config", "core.autocrlf", "false"], None).unwrap();
        std::fs::write(dir.join("f.txt"), "a\nb\nc\n").unwrap();
        git.run(&dir, ["add", "f.txt"], None).unwrap();
        git.run(
            &dir,
            ["-c", "user.name=T", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "x"],
            None,
        )
        .unwrap();
        std::fs::write(dir.join("f.txt"), "a\r\nb\r\nc\r\n").unwrap();

        let plain = run_blame(&git, &dir, "f.txt", None, &BlameOptions::default()).unwrap();
        assert!(plain.line(0).unwrap().0.is_uncommitted(), "precondition: plain blame sees CRLF as a change");

        let opts = BlameOptions { crlf_input: true, ..Default::default() };
        let fixed = run_blame(&git, &dir, "f.txt", None, &opts).unwrap();
        assert!((0..3).all(|l| !fixed.line(l).unwrap().0.is_uncommitted()));
        let piped = run_blame(&git, &dir, "f.txt", Some(b"a\r\nb\r\nc\r\n"), &opts).unwrap();
        assert!((0..3).all(|l| !piped.line(l).unwrap().0.is_uncommitted()));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tolerates_crlf_output() {
        let b = parse_incremental(&fixture().replace('\n', "\r\n"));
        assert_eq!(b.lines.len(), 5);
        assert_eq!(b.line(0).unwrap().0.summary, "Initial commit");
    }
}
