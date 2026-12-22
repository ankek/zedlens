//! Thin git CLI runner. Never uses a shell; arguments are passed verbatim.

use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone, Debug)]
pub struct Git {
    pub path: String,
}

impl Default for Git {
    fn default() -> Self {
        Git { path: "git".into() }
    }
}

impl Git {
    pub fn new(path: Option<&str>) -> Self {
        Git {
            path: path.filter(|p| !p.is_empty()).unwrap_or("git").to_string(),
        }
    }

    /// Runs `git <args>` in `cwd`; returns stdout on exit status 0, else stderr.
    pub fn run<I, S>(&self, cwd: &Path, args: I, stdin: Option<&[u8]>) -> Result<String, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.run_bytes(cwd, args, stdin).map(|out| String::from_utf8_lossy(&out).into_owned())
    }

    /// Like `run`, but returns stdout as raw bytes (for patches, which may hold
    /// text in any encoding).
    pub fn run_bytes<I, S>(&self, cwd: &Path, args: I, stdin: Option<&[u8]>) -> Result<Vec<u8>, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.exec(cwd, args, stdin, &[0])
    }

    /// `git diff --no-index -U0` of two files (`a` old, `b` new). Exit status 1
    /// only means "they differ".
    pub fn diff_files(&self, cwd: &Path, a: &Path, b: &Path) -> Result<String, String> {
        let args: [&OsStr; 9] = [
            "diff".as_ref(),
            "--no-index".as_ref(),
            "-U0".as_ref(),
            "--no-ext-diff".as_ref(),
            "--no-textconv".as_ref(),
            "--ignore-cr-at-eol".as_ref(),
            "--".as_ref(),
            a.as_os_str(),
            b.as_os_str(),
        ];
        self.exec(cwd, args, None, &[0, 1]).map(|out| String::from_utf8_lossy(&out).into_owned())
    }

    /// Runs git; exit statuses in `ok` count as success.
    fn exec<I, S>(&self, cwd: &Path, args: I, stdin: Option<&[u8]>, ok: &[i32]) -> Result<Vec<u8>, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut cmd = Command::new(&self.path);
        cmd.current_dir(cwd)
            .args(["--no-pager", "-c", "core.quotepath=off", "-c", "color.ui=false"])
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().map_err(|e| format!("failed to run {}: {e}", self.path))?;
        // Feed stdin from another thread so a full stdout pipe cannot deadlock us.
        let writer = match (stdin, child.stdin.take()) {
            (Some(input), Some(mut pipe)) => {
                let data = input.to_vec();
                Some(std::thread::spawn(move || {
                    let _ = pipe.write_all(&data);
                }))
            }
            _ => None,
        };
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if let Some(w) = writer {
            let _ = w.join();
        }
        if out.status.code().is_some_and(|c| ok.contains(&c)) {
            Ok(out.stdout)
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }

    /// Repository root (`--show-toplevel`) for a directory, if it is inside a work tree.
    pub fn repo_root(&self, dir: &Path) -> Option<PathBuf> {
        let out = self.run(dir, ["rev-parse", "--show-toplevel"], None).ok()?;
        let line = out.lines().next()?.trim();
        (!line.is_empty()).then(|| PathBuf::from(line))
    }

    /// Like `run` but trims and returns `None` on failure or empty output.
    pub fn value<I, S>(&self, cwd: &Path, args: I) -> Option<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let out = self.run(cwd, args, None).ok()?;
        let v = out.trim();
        (!v.is_empty()).then(|| v.to_string())
    }
}

/// `path` with its directory part in canonical long form (resolves 8.3 short
/// names, directory symlinks and `subst` drives), without Windows' `\\?\`
/// prefix. The last component is kept as given, so a symlinked file keeps its
/// own (repository) path. The input is returned as is when the parent can't be
/// resolved.
pub fn long_path(path: &Path) -> PathBuf {
    fn strip_verbatim(p: PathBuf) -> PathBuf {
        let s = p.to_string_lossy();
        match s.strip_prefix(r"\\?\") {
            Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
            _ => p,
        }
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => match std::fs::canonicalize(parent) {
            Ok(p) => strip_verbatim(p).join(name),
            Err(_) => path.to_path_buf(),
        },
        _ => path.to_path_buf(),
    }
}

/// Repo-relative, forward-slash path of `file` under `root`.
/// Case-insensitive on Windows, where drive letters and separators vary.
pub fn relative_path(root: &Path, file: &Path) -> Option<String> {
    fn norm(p: &Path) -> String {
        let s = p.to_string_lossy().replace('\\', "/");
        let s = s.strip_prefix("//?/").unwrap_or(&s).to_string();
        s.trim_end_matches('/').to_string()
    }
    let r = norm(root);
    let f = norm(file);
    let (rc, fc) = if cfg!(windows) {
        (r.to_ascii_lowercase(), f.to_ascii_lowercase())
    } else {
        (r, f.clone())
    };
    if fc.len() > rc.len() && fc.starts_with(&rc) && fc.as_bytes()[rc.len()] == b'/' {
        Some(f[rc.len() + 1..].to_string())
    } else {
        None
    }
}

/// Decodes a git C-quoted path (`"a\tb\303\251"`). Unquoted input is returned as is.
pub fn unquote(s: &str) -> String {
    let Some(inner) = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return s.to_string();
    };
    let bytes = inner.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b != b'\\' || i + 1 >= bytes.len() {
            out.push(b);
            i += 1;
            continue;
        }
        let n = bytes[i + 1];
        i += 2;
        match n {
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'a' => out.push(0x07),
            b'b' => out.push(0x08),
            b'f' => out.push(0x0c),
            b'v' => out.push(0x0b),
            b'0'..=b'7' => {
                let mut v = (n - b'0') as u32;
                let mut k = 0;
                while k < 2 && i < bytes.len() && (b'0'..=b'7').contains(&bytes[i]) {
                    v = v * 8 + (bytes[i] - b'0') as u32;
                    i += 1;
                    k += 1;
                }
                out.push(v as u8);
            }
            other => out.push(other),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unquotes() {
        assert_eq!(unquote("plain.rs"), "plain.rs");
        assert_eq!(unquote(r#""a\tb.rs""#), "a\tb.rs");
        assert_eq!(unquote(r#""caf\303\251.rs""#), "café.rs");
        assert_eq!(unquote(r#""q\"x\\y""#), "q\"x\\y");
    }

    #[test]
    fn relative_paths() {
        let root = Path::new("/repo");
        assert_eq!(relative_path(root, Path::new("/repo/src/a.rs")).as_deref(), Some("src/a.rs"));
        assert_eq!(relative_path(root, Path::new("/repository/a.rs")), None);
        assert_eq!(relative_path(root, Path::new("/repo")), None);
        if cfg!(windows) {
            assert_eq!(
                relative_path(Path::new("C:/gh/repo"), Path::new(r"c:\gh\repo\src\a.rs")).as_deref(),
                Some("src/a.rs")
            );
        }
    }
}
