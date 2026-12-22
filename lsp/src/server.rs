//! The LSP server: document tracking, blame cache, and the request handlers
//! (hover, code actions, code lens, document links, executeCommand).
//!
//! ZedLens only adds what Zed lacks. Inline blame, the commit view, the Git
//! Graph (history and search), diff hunks for uncommitted changes, and line
//! permalinks for GitHub, GitLab, Bitbucket Cloud and Gitea are left to Zed's
//! built-in Git support.
//!
//! Requests are handled one at a time on the main thread; every handler is a
//! few short git calls behind caches.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{self, BufReader, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{json, Value};
use url::Url;

use crate::autolinks::{self, Autolink, RefKind};
use crate::blame::{self, Blame, BlameLine, BlameOptions, Commit};
use crate::blocks;
use crate::diff;
use crate::format::{self, Ctx};
use crate::git::{self, Git};
use crate::history::{self, LogEntry, LOG_FORMAT};
use crate::http::Http;
use crate::integrations::{self, Api, Cached, Lookups, PrState, TokenCache};
use crate::md;
use crate::remotes::{self, RemoteProvider, Resource};
use crate::reports::{self, Doc, RepoStatus, RowRef};
use crate::rpc;
use crate::settings::Settings;

const CMD_COPY_SHA: &str = "lens.copySha";
const CMD_COPY_MESSAGE: &str = "lens.copyMessage";
const CMD_OPEN_COMMIT: &str = "lens.openCommitOnRemote";
const CMD_OPEN_FILE: &str = "lens.openFileOnRemote";
const CMD_OPEN_LINE: &str = "lens.openLineOnRemote";
const CMD_OPEN_BRANCH: &str = "lens.openBranchOnRemote";
const CMD_OPEN_COMPARE: &str = "lens.openCompareOnRemote";
const CMD_CREATE_PR: &str = "lens.createPullRequestOnRemote";
const CMD_COPY_REMOTE_URL: &str = "lens.copyRemoteUrl";
const CMD_SHOW_AUTHORS: &str = "lens.showFileAuthors";
const CMD_LINE_HISTORY: &str = "lens.showLineHistory";
const CMD_FILE_TIMELINE: &str = "lens.showFileTimeline";
const CMD_BRANCH_COMPARISON: &str = "lens.showBranchComparison";
const CMD_HOTSPOTS: &str = "lens.showHotspots";
const CMD_CONTRIBUTORS: &str = "lens.showContributors";
const CMD_OPEN_REVISION: &str = "lens.openFileAtRevision";
const CMD_OPEN_PREVIOUS_REVISION: &str = "lens.openFileBeforeRevision";
const CMD_FILE_CHANGES: &str = "lens.showFileChangesInCommit";
const CMD_DIFF_WITH_BASE: &str = "lens.diffFileWithBase";
const CMD_OPEN_WORKING_FILE: &str = "lens.openFile";
const CMD_REFRESH: &str = "lens.refresh";
const CMD_LAUNCHPAD: &str = "lens.showLaunchpad";
const CMD_START_REVIEW: &str = "lens.startReview";
const CMD_START_WORK: &str = "lens.startWork";
const CMD_OPEN_URL: &str = "lens.openUrl";
const CMD_COPY_TEXT: &str = "lens.copyText";
const CMD_PATCH_COMMIT: &str = "lens.createPatchFromCommit";
const CMD_PATCH_BRANCH: &str = "lens.createPatchFromBranch";
const CMD_PATCH_WORKING: &str = "lens.createPatchFromWorkingChanges";
const CMD_APPLY_PATCH: &str = "lens.applyPatch";
const CMD_SHARE_PATCH: &str = "lens.sharePatch";
const CMD_GROUP_STATUS: &str = "lens.showRepositoryGroups";
const CMD_FETCH: &str = "lens.fetch";

const COMMANDS: &[&str] = &[
    CMD_COPY_SHA,
    CMD_COPY_MESSAGE,
    CMD_OPEN_COMMIT,
    CMD_OPEN_FILE,
    CMD_OPEN_LINE,
    CMD_OPEN_BRANCH,
    CMD_OPEN_COMPARE,
    CMD_CREATE_PR,
    CMD_COPY_REMOTE_URL,
    CMD_SHOW_AUTHORS,
    CMD_LINE_HISTORY,
    CMD_FILE_TIMELINE,
    CMD_BRANCH_COMPARISON,
    CMD_HOTSPOTS,
    CMD_CONTRIBUTORS,
    CMD_OPEN_REVISION,
    CMD_OPEN_PREVIOUS_REVISION,
    CMD_FILE_CHANGES,
    CMD_DIFF_WITH_BASE,
    CMD_OPEN_WORKING_FILE,
    CMD_REFRESH,
    CMD_LAUNCHPAD,
    CMD_START_REVIEW,
    CMD_START_WORK,
    CMD_OPEN_URL,
    CMD_COPY_TEXT,
    CMD_PATCH_COMMIT,
    CMD_PATCH_BRANCH,
    CMD_PATCH_WORKING,
    CMD_APPLY_PATCH,
    CMD_SHARE_PATCH,
    CMD_GROUP_STATUS,
    CMD_FETCH,
];

const BLAME_CACHE_SIZE: usize = 50;
const FAILURE_TTL: Duration = Duration::from_secs(60);
const REPO_INFO_TTL: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct FileCtx {
    path: PathBuf,
    root: PathBuf,
    /// Repo-relative, forward slashes.
    rel: String,
}

struct RepoInfo {
    fetched: Instant,
    user_name: Option<String>,
    user_email: Option<String>,
    branch: Option<String>,
    head: Option<String>,
    /// Remote name and its hosting provider.
    provider: Option<(String, RemoteProvider)>,
    /// Default branch name of that remote (`refs/remotes/<remote>/HEAD`, else
    /// `main`/`master`), without the remote prefix.
    default_branch: Option<String>,
    /// Ref the branch comparison and "diff with base" use, e.g. `origin/main`.
    base_ref: Option<String>,
    autolinks: Arc<Vec<Autolink>>,
}

/// What a command acts on: a repository, usually a file in it, and the open
/// document when the command came from an editor (not a generated document).
struct Target {
    root: PathBuf,
    file: Option<FileCtx>,
    uri: Option<String>,
}

impl Target {
    fn file(&self) -> Result<&FileCtx, String> {
        self.file.as_ref().ok_or_else(|| "this action needs a file".to_string())
    }
}

/// A file at a commit, and the same file at the commit's parent.
struct RevTarget {
    sha: String,
    path: String,
    /// `(sha, path)` before the change; `None` when the commit added the file.
    prev: Option<(String, String)>,
}

/// Work finished on a background thread, applied on the main loop.
type Job = Box<dyn FnOnce(&mut Server) -> Result<(), String> + Send>;

enum Event {
    Message(Value),
    Job(Job),
    /// The client closed stdin.
    Closed,
}

/// Write operations run only after the user picks a button in a
/// `window/showMessageRequest`; each git command is logged first.
enum Choice {
    Git(Plan),
    Share { root: PathBuf, path: PathBuf },
}

struct Plan {
    /// `(working directory, git arguments)`, run in order.
    runs: Vec<(PathBuf, Vec<String>)>,
    /// Keep going after a failed command (e.g. fetching many repositories).
    keep_going: bool,
    success: String,
    /// Show the branch comparison of this repository afterwards.
    then_compare: Option<PathBuf>,
}

enum BlameError {
    NotInRepo,
    /// Unsaved buffer above `blame.sizeThresholdAfterEdit`.
    Paused,
    Failed,
}

#[derive(Default)]
struct ClientCaps {
    configuration: bool,
    watch_dynamic: bool,
    code_lens_refresh: bool,
    work_done_progress: bool,
}

pub struct Server {
    settings: Settings,
    git: Git,
    caps: ClientCaps,
    /// Open documents: uri → full text (full sync).
    docs: HashMap<String, String>,
    /// Directory → repository root.
    roots: HashMap<PathBuf, Option<PathBuf>>,
    /// LRU, most recently used last: (path, key, blame).
    blames: Vec<(PathBuf, String, Arc<Blame>)>,
    failures: HashMap<(PathBuf, String), Instant>,
    messages: HashMap<String, String>,
    diffs: HashMap<String, String>,
    repos: HashMap<PathBuf, Arc<RepoInfo>>,
    /// Generated documents (by `path_key`): repository root and line → reference.
    reports: HashMap<String, (PathBuf, HashMap<usize, RowRef>)>,
    temp_dir: PathBuf,
    /// Folders the client opened (for actions on files outside any repository).
    workspace_roots: Vec<PathBuf>,
    http: Http,
    tokens: TokenCache,
    lookups: Lookups,
    /// `window/showMessageRequest` ids → the choices offered.
    pending: HashMap<i64, Vec<(String, Choice)>>,
    /// Where background work hands its result back to the main loop; `None`
    /// until `run` starts it (and in tests), which makes background work run inline.
    jobs: Option<mpsc::Sender<Event>>,
    progress_id: u64,
    next_id: i64,
    config_request: Option<i64>,
    shutdown_requested: bool,
    out: Box<dyn Write + Send>,
    #[cfg(feature = "clipboard")]
    clipboard: Option<arboard::Clipboard>,
}

impl Server {
    pub fn new() -> Self {
        Server {
            settings: Settings::default(),
            git: Git::default(),
            caps: ClientCaps::default(),
            docs: HashMap::new(),
            roots: HashMap::new(),
            blames: Vec::new(),
            failures: HashMap::new(),
            messages: HashMap::new(),
            diffs: HashMap::new(),
            repos: HashMap::new(),
            reports: HashMap::new(),
            temp_dir: git::long_path(&std::env::temp_dir()).join("lens-lsp"),
            workspace_roots: Vec::new(),
            http: Http::new(Duration::from_millis(Settings::default().integrations.timeout_ms)),
            tokens: TokenCache::default(),
            lookups: Lookups::default(),
            pending: HashMap::new(),
            jobs: None,
            progress_id: 0,
            next_id: 0,
            config_request: None,
            shutdown_requested: false,
            out: Box::new(io::stdout()),
            #[cfg(feature = "clipboard")]
            clipboard: None,
        }
    }

    /// Runs until `exit`; returns the process exit code. A reader thread feeds
    /// client messages into the same queue that background jobs report to, so
    /// slow work (network, `git fetch`) never holds up hovers and lenses.
    pub fn run(mut self) -> i32 {
        let (tx, rx) = mpsc::channel();
        self.jobs = Some(tx.clone());
        std::thread::spawn(move || {
            let mut reader = BufReader::new(io::stdin().lock());
            loop {
                match rpc::read_message(&mut reader) {
                    Ok(Some(msg)) => {
                        if tx.send(Event::Message(msg)).is_err() {
                            return;
                        }
                    }
                    Ok(None) => {
                        let _ = tx.send(Event::Closed);
                        return;
                    }
                    Err(e) => {
                        eprintln!("lens-lsp: failed to read message: {e}");
                        let _ = tx.send(Event::Closed);
                        return;
                    }
                }
            }
        });
        while let Ok(event) = rx.recv() {
            match event {
                Event::Message(msg) => {
                    if msg.get("method").and_then(Value::as_str) == Some("exit") {
                        return if self.shutdown_requested { 0 } else { 1 };
                    }
                    self.dispatch(msg);
                }
                Event::Job(job) => match catch_unwind(AssertUnwindSafe(|| job(&mut self))) {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => self.show_message(1, &format!("ZedLens: {e}")),
                    Err(_) => eprintln!("lens-lsp: internal error in a background job"),
                },
                Event::Closed => return 1,
            }
        }
        1
    }

    /// Runs `work` on its own thread, with a progress indicator in the client,
    /// then `finish` on the main loop. Without an event loop both run inline.
    fn background<T: Send + 'static>(
        &mut self,
        title: &str,
        work: impl FnOnce() -> T + Send + 'static,
        finish: impl FnOnce(&mut Server, T) -> Result<(), String> + Send + 'static,
    ) {
        let Some(tx) = self.jobs.clone() else {
            let result = work();
            if let Err(e) = finish(self, result) {
                self.show_message(1, &format!("ZedLens: {e}"));
            }
            return;
        };
        let token = self.progress_begin(title);
        std::thread::spawn(move || {
            let result = work();
            let job: Job = Box::new(move |s: &mut Server| {
                s.progress_end(token);
                finish(s, result)
            });
            let _ = tx.send(Event::Job(job));
        });
    }

    fn progress_begin(&mut self, title: &str) -> Option<String> {
        if !self.caps.work_done_progress {
            return None;
        }
        self.progress_id += 1;
        let token = format!("lens-lsp-{}", self.progress_id);
        self.send_request("window/workDoneProgress/create", json!({ "token": token }));
        self.notify("$/progress", json!({ "token": token, "value": { "kind": "begin", "title": title, "cancellable": false } }));
        Some(token)
    }

    fn progress_end(&mut self, token: Option<String>) {
        if let Some(token) = token {
            self.notify("$/progress", json!({ "token": token, "value": { "kind": "end" } }));
        }
    }

    // ---------------------------------------------------------------- transport

    fn dispatch(&mut self, msg: Value) {
        let method = msg.get("method").and_then(Value::as_str).map(str::to_string);
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        match (method, id) {
            (Some(method), Some(id)) => {
                let result = catch_unwind(AssertUnwindSafe(|| self.handle_request(&method, &params)));
                let response = match result {
                    Ok(Ok(value)) => json!({ "jsonrpc": "2.0", "id": id, "result": value }),
                    Ok(Err((code, message))) => {
                        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
                    }
                    Err(_) => {
                        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32603, "message": format!("lens-lsp: internal error in {method}") } })
                    }
                };
                self.send(&response);
            }
            (Some(method), None) => {
                if catch_unwind(AssertUnwindSafe(|| self.handle_notification(&method, &params))).is_err() {
                    eprintln!("lens-lsp: internal error in {method}");
                }
            }
            (None, Some(id)) => self.handle_response(&id, &msg),
            (None, None) => {}
        }
    }

    fn send(&mut self, msg: &Value) {
        if let Err(e) = rpc::write_message(&mut self.out, msg) {
            eprintln!("lens-lsp: failed to write message: {e}");
        }
    }

    fn send_request(&mut self, method: &str, params: Value) -> i64 {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        id
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    /// `kind`: 1 error, 2 warning, 3 info, 4 log.
    fn show_message(&mut self, kind: u8, message: &str) {
        self.notify("window/showMessage", json!({ "type": kind, "message": message }));
    }

    fn handle_request(&mut self, method: &str, p: &Value) -> Result<Value, (i64, String)> {
        match method {
            "initialize" => Ok(self.initialize(p)),
            "shutdown" => {
                self.shutdown_requested = true;
                Ok(Value::Null)
            }
            "textDocument/hover" => Ok(self.hover(p)),
            "textDocument/codeAction" => Ok(self.code_actions(p)),
            "textDocument/codeLens" => Ok(self.code_lens(p)),
            "textDocument/documentLink" => Ok(self.document_links(p)),
            "workspace/executeCommand" => {
                self.execute_command(p);
                Ok(Value::Null)
            }
            _ => Err((-32601, format!("lens-lsp does not handle {method}"))),
        }
    }

    fn handle_notification(&mut self, method: &str, p: &Value) {
        match method {
            "initialized" => {
                self.request_configuration();
                if self.caps.watch_dynamic {
                    self.send_request(
                        "client/registerCapability",
                        json!({ "registrations": [{
                            "id": "lens-lsp-git-watch",
                            "method": "workspace/didChangeWatchedFiles",
                            "registerOptions": { "watchers": [
                                { "globPattern": "**/.git/HEAD" },
                                { "globPattern": "**/.git/index" },
                                { "globPattern": "**/.git/refs/**" }
                            ] }
                        }] }),
                    );
                }
            }
            "workspace/didChangeConfiguration" => {
                let settings = &p["settings"];
                if settings.as_object().is_some_and(|o| !o.is_empty()) {
                    self.apply_settings(settings);
                } else {
                    self.request_configuration();
                }
            }
            "textDocument/didOpen" => {
                if let (Some(uri), Some(text)) = (
                    p["textDocument"]["uri"].as_str(),
                    p["textDocument"]["text"].as_str(),
                ) {
                    self.docs.insert(uri.to_string(), text.to_string());
                }
            }
            "textDocument/didChange" => {
                let uri = p["textDocument"]["uri"].as_str();
                let text = p["contentChanges"]
                    .as_array()
                    .and_then(|changes| changes.last())
                    .and_then(|c| c["text"].as_str());
                if let (Some(uri), Some(text)) = (uri, text) {
                    self.docs.insert(uri.to_string(), text.to_string());
                }
            }
            "textDocument/didClose" => {
                if let Some(uri) = p["textDocument"]["uri"].as_str() {
                    self.docs.remove(uri);
                }
            }
            "textDocument/didSave" => {
                // Clean blames are keyed by mtime, so a save re-blames by itself.
                self.failures.clear();
                self.refresh();
            }
            "workspace/didChangeWatchedFiles" => {
                self.repos.clear();
                self.blames.clear();
                self.failures.clear();
                self.refresh();
            }
            _ => {}
        }
    }

    fn handle_response(&mut self, id: &Value, msg: &Value) {
        if let Some(choices) = id.as_i64().and_then(|id| self.pending.remove(&id)) {
            let picked = msg["result"]["title"].as_str().unwrap_or("");
            if let Some((_, choice)) = choices.into_iter().find(|(title, _)| title == picked) {
                if let Err(e) = self.run_choice(choice) {
                    self.show_message(1, &format!("ZedLens: {e}"));
                }
            }
            return;
        }
        if id.as_i64().is_some() && id.as_i64() == self.config_request {
            self.config_request = None;
            if let Some(first) = msg["result"].get(0) {
                if !first.is_null() {
                    let first = first.clone();
                    self.apply_settings(&first);
                }
            }
        }
    }

    // ---------------------------------------------------------------- lifecycle

    fn initialize(&mut self, p: &Value) -> Value {
        // Apply init options while all client caps are still false, so that
        // `apply_settings` sends no refresh requests before the initialize response.
        if let Some(opts) = p.get("initializationOptions").filter(|o| !o.is_null()) {
            let opts = opts.clone();
            self.apply_settings(&opts);
        }
        let folders = p["workspaceFolders"].as_array().cloned().unwrap_or_default();
        self.workspace_roots = folders
            .iter()
            .filter_map(|f| f["uri"].as_str())
            .chain(p["rootUri"].as_str())
            .filter_map(|u| Url::parse(u).ok()?.to_file_path().ok())
            .collect();
        let caps = &p["capabilities"]["workspace"];
        self.caps = ClientCaps {
            configuration: caps["configuration"].as_bool().unwrap_or(false),
            watch_dynamic: caps["didChangeWatchedFiles"]["dynamicRegistration"].as_bool().unwrap_or(false),
            code_lens_refresh: caps["codeLens"]["refreshSupport"].as_bool().unwrap_or(false),
            work_done_progress: p["capabilities"]["window"]["workDoneProgress"].as_bool().unwrap_or(false),
        };
        json!({
            "capabilities": {
                "textDocumentSync": { "openClose": true, "change": 1, "save": { "includeText": false } },
                "hoverProvider": true,
                "codeActionProvider": true,
                "codeLensProvider": { "resolveProvider": false },
                "documentLinkProvider": { "resolveProvider": false },
                "executeCommandProvider": { "commands": COMMANDS }
            },
            "serverInfo": { "name": "lens-lsp", "version": env!("CARGO_PKG_VERSION") }
        })
    }

    fn request_configuration(&mut self) {
        if self.caps.configuration {
            let id = self.send_request("workspace/configuration", json!({ "items": [{ "section": "lens-lsp" }] }));
            self.config_request = Some(id);
        }
    }

    fn apply_settings(&mut self, value: &Value) {
        match Settings::from_value(value) {
            Ok(settings) => {
                self.git = Git::new(settings.git.path.as_deref());
                self.http = Http::new(Duration::from_millis(settings.integrations.timeout_ms.max(1000)));
                self.settings = settings;
                self.blames.clear();
                self.failures.clear();
                self.repos.clear();
                self.roots.clear();
                self.tokens.lock().map(|mut t| t.clear()).ok();
                self.lookups.clear();
                self.refresh();
            }
            Err(e) => self.show_message(2, &format!("ZedLens: invalid settings: {e}")),
        }
    }

    fn refresh(&mut self) {
        if self.caps.code_lens_refresh {
            self.send_request("workspace/codeLens/refresh", Value::Null);
        }
    }

    // ---------------------------------------------------------------- git data

    fn file_ctx(&mut self, uri: &str) -> Option<FileCtx> {
        let url = Url::parse(uri).ok()?;
        if url.scheme() != "file" {
            return None;
        }
        let path = url.to_file_path().ok()?;
        if self.is_temp(&path) {
            return None;
        }
        let dir = path.parent()?.to_path_buf();
        let root = match self.roots.get(&dir) {
            Some(root) => root.clone(),
            None => {
                let root = if dir.is_dir() { self.git.repo_root(&dir) } else { None };
                self.roots.insert(dir, root.clone());
                root
            }
        }?;
        // git reports long paths; the editor may use 8.3 short names or a subst drive.
        let rel = git::relative_path(&root, &path)
            .or_else(|| git::relative_path(&git::long_path(&root), &git::long_path(&path)))?;
        Some(FileCtx { path, root, rel })
    }

    /// Whether `path` is one of our generated documents or revision snapshots.
    fn is_temp(&self, path: &Path) -> bool {
        path.starts_with(&self.temp_dir) || path_key(path).starts_with(&format!("{}/", path_key(&self.temp_dir)))
    }

    fn doc_text(&self, uri: &str, path: &Path) -> Option<String> {
        match self.docs.get(uri) {
            Some(text) => Some(text.clone()),
            None => fs::read_to_string(path).ok(),
        }
    }

    fn line_text(&self, uri: &str, path: &Path, line0: usize) -> Option<String> {
        let text = self.doc_text(uri, path)?;
        let line = text.split('\n').nth(line0)?;
        Some(line.strip_suffix('\r').unwrap_or(line).to_string())
    }

    fn repo_info(&mut self, root: &Path) -> Arc<RepoInfo> {
        if let Some(info) = self.repos.get(root) {
            if info.fetched.elapsed() < REPO_INFO_TTL {
                return info.clone();
            }
        }
        let g = &self.git;
        let user_name = g.value(root, ["config", "user.name"]);
        let user_email = g.value(root, ["config", "user.email"]);
        let branch = g
            .value(root, ["rev-parse", "--abbrev-ref", "HEAD"])
            .filter(|b| b != "HEAD");
        let head = g.value(root, ["rev-parse", "HEAD"]);
        let upstream = g.value(root, ["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]);
        let upstream_remote = upstream
            .as_deref()
            .and_then(|u| u.split_once('/'))
            .map(|(remote, _)| remote.to_string());

        let mut remote_list: Vec<(String, String)> = Vec::new();
        for line in g.run(root, ["remote", "-v"], None).unwrap_or_default().lines() {
            let mut parts = line.split_whitespace();
            if let (Some(name), Some(url), Some("(fetch)")) = (parts.next(), parts.next(), parts.next()) {
                remote_list.push((name.to_string(), url.to_string()));
            }
        }
        let rank = |name: &str| -> u8 {
            if Some(name) == upstream_remote.as_deref() {
                0
            } else if name == "origin" {
                1
            } else if name == "upstream" {
                2
            } else {
                3
            }
        };
        remote_list.sort_by(|a, b| rank(a.0.as_str()).cmp(&rank(b.0.as_str())).then_with(|| a.0.cmp(&b.0)));
        let provider = remote_list.iter().find_map(|(name, url)| {
            remotes::match_provider(url, &self.settings.remotes).map(|p| (name.clone(), p))
        });
        let remote = provider
            .as_ref()
            .map(|(name, _)| name.clone())
            .or(upstream_remote)
            .or_else(|| remote_list.first().map(|(name, _)| name.clone()));
        let exists = |r: &str| g.run(root, ["rev-parse", "--verify", "--quiet", r], None).is_ok();
        let mut default_branch = remote.as_ref().and_then(|name| {
            let remote_head = format!("refs/remotes/{name}/HEAD");
            g.value(root, ["symbolic-ref", "--short", remote_head.as_str()])
                .and_then(|s| s.split_once('/').map(|(_, b)| b.to_string()))
        });
        let mut base_ref = match (&remote, &default_branch) {
            (Some(r), Some(b)) => Some(format!("{r}/{b}")),
            _ => None,
        };
        if base_ref.is_none() {
            // No `<remote>/HEAD` (e.g. a remote added after `git init`): try the usual names.
            for name in ["main", "master"] {
                let candidates = [
                    remote.as_ref().map(|r| (format!("refs/remotes/{r}/{name}"), format!("{r}/{name}"))),
                    Some((format!("refs/heads/{name}"), name.to_string())),
                ];
                if let Some((_, short)) = candidates.into_iter().flatten().find(|(full, _)| exists(full)) {
                    default_branch = Some(name.to_string());
                    base_ref = Some(short);
                    break;
                }
            }
        }
        let autolinks = Arc::new(autolinks::compile(
            provider.as_ref().map(|(_, p)| p),
            &self.settings.autolinks,
        ));

        let info = Arc::new(RepoInfo {
            fetched: Instant::now(),
            user_name,
            user_email,
            branch,
            head,
            provider,
            default_branch,
            base_ref,
            autolinks,
        });
        self.repos.insert(root.to_path_buf(), info.clone());
        info
    }

    fn blame_for(&mut self, uri: &str) -> Result<(FileCtx, Arc<Blame>, bool), BlameError> {
        let ctx = self.file_ctx(uri).ok_or(BlameError::NotInRepo)?;
        let disk = fs::read(&ctx.path).ok();

        // Zed may normalise line endings, so compare buffer and disk modulo CRLF,
        // and restore the on-disk style before piping a dirty buffer to git.
        let contents: Option<String> = match (self.docs.get(uri), &disk) {
            (Some(text), Some(bytes)) => {
                let disk_text = String::from_utf8_lossy(bytes);
                if text.as_str() == disk_text || normalize_eol(text) == normalize_eol(&disk_text) {
                    None
                } else {
                    Some(to_eol(text, disk_text.contains("\r\n")))
                }
            }
            (Some(text), None) => Some(normalize_eol(text)),
            (None, _) => None,
        };
        let dirty = contents.is_some();

        let key = match &contents {
            Some(text) => {
                if text.lines().count() > self.settings.blame.size_threshold_after_edit {
                    return Err(BlameError::Paused);
                }
                let mut h = DefaultHasher::new();
                text.hash(&mut h);
                format!("dirty:{:x}", h.finish())
            }
            None => {
                let meta = fs::metadata(&ctx.path).map_err(|_| BlameError::Failed)?;
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let head = self.repo_info(&ctx.root).head.clone().unwrap_or_default();
                format!("disk:{mtime}:{}:{head}", meta.len())
            }
        };

        if let Some(pos) = self.blames.iter().position(|(p, k, _)| *p == ctx.path && *k == key) {
            let entry = self.blames.remove(pos);
            let blame = entry.2.clone();
            self.blames.push(entry);
            return Ok((ctx, blame, dirty));
        }
        let fail_key = (ctx.path.clone(), key.clone());
        if let Some(at) = self.failures.get(&fail_key) {
            if at.elapsed() < FAILURE_TTL {
                return Err(BlameError::Failed);
            }
        }

        let crlf_on_disk = disk.as_ref().is_some_and(|b| b.windows(2).any(|w| w == b"\r\n"));
        let opts = BlameOptions {
            ignore_whitespace: self.settings.git.ignore_whitespace,
            custom_args: self.settings.git.custom_blame_args.clone(),
            crlf_input: crlf_on_disk,
        };
        match blame::run_blame(&self.git, &ctx.root, &ctx.rel, contents.as_deref().map(str::as_bytes), &opts) {
            Ok(blame) => {
                let blame = Arc::new(blame);
                // Keep one blame per path: older versions are never asked for again.
                self.blames.retain(|(p, _, _)| *p != ctx.path);
                self.blames.push((ctx.path.clone(), key, blame.clone()));
                if self.blames.len() > BLAME_CACHE_SIZE {
                    self.blames.remove(0);
                }
                Ok((ctx, blame, dirty))
            }
            Err(e) => {
                eprintln!("lens-lsp: blame failed for {}: {e}", ctx.rel);
                self.failures.insert(fail_key, Instant::now());
                Err(BlameError::Failed)
            }
        }
    }

    fn commit_message(&mut self, root: &Path, sha: &str) -> String {
        if let Some(m) = self.messages.get(sha) {
            return m.clone();
        }
        let message = self
            .git
            .run(root, ["show", "-s", "--format=%B", sha], None)
            .map(|m| m.trim_end().to_string())
            .unwrap_or_default();
        self.messages.insert(sha.to_string(), message.clone());
        message
    }

    /// Cached `git diff -U0 <a> <b>` for two revision specs.
    fn diff_between(&mut self, root: &Path, a: &str, b: &str) -> Option<String> {
        let key = format!("{a}\0{b}");
        if let Some(d) = self.diffs.get(&key) {
            return Some(d.clone());
        }
        let d = self
            .git
            .run(root, ["diff", "-U0", "--no-color", "--no-ext-diff", a, b], None)
            .ok()?;
        if self.diffs.len() > 500 {
            self.diffs.clear();
        }
        self.diffs.insert(key, d.clone());
        Some(d)
    }

    fn is_you(commit: &Commit, info: &RepoInfo) -> bool {
        if commit.is_uncommitted() {
            return true;
        }
        match (&info.user_email, &info.user_name) {
            (Some(email), _) if !commit.author_mail.is_empty() => commit.author_mail.eq_ignore_ascii_case(email),
            (_, Some(name)) => commit.author == *name,
            _ => false,
        }
    }

    // ---------------------------------------------------------------- hover

    fn hover(&mut self, p: &Value) -> Value {
        if !self.settings.hovers.enabled {
            return Value::Null;
        }
        let Some(uri) = p["textDocument"]["uri"].as_str() else {
            return Value::Null;
        };
        let line0 = p["position"]["line"].as_u64().unwrap_or(0) as usize;
        let (ctx, blame, _) = match self.blame_for(uri) {
            Ok(x) => x,
            Err(BlameError::Paused) => {
                return markdown_hover(
                    "**ZedLens:** blame is paused for this large file while it has unsaved changes. Save to refresh.",
                )
            }
            Err(BlameError::NotInRepo | BlameError::Failed) => return Value::Null,
        };
        let Some((commit, line)) = blame.line(line0) else {
            return Value::Null;
        };
        // Uncommitted lines are already covered by Zed's diff hunks and inline blame.
        if commit.is_uncommitted() {
            return Value::Null;
        }
        let commit = commit.clone();
        let md = self.hover_markdown(uri, &ctx, &blame, &commit, line, line0);
        markdown_hover(&md)
    }

    /// One header line (`sha · author · ago · age · remote link`), then optionally
    /// the full message (`hovers.details`, off by default because Zed's inline
    /// blame already shows it), then the diff hunk that introduced the line.
    fn hover_markdown(
        &mut self,
        uri: &str,
        ctx: &FileCtx,
        blame: &Blame,
        commit: &Commit,
        line: BlameLine,
        line0: usize,
    ) -> String {
        let info = self.repo_info(&ctx.root);
        let now = now_secs();
        let author = if Self::is_you(commit, &info) {
            "You".to_string()
        } else {
            md::escape(&commit.author)
        };
        let commit_link = info.provider.as_ref().and_then(|(_, provider)| {
            provider
                .url(Resource::Commit { sha: &commit.sha })
                .map(|url| (provider.name.clone(), url))
        });

        let mut md = match &commit_link {
            Some((_, url)) => format!("[`{}`]({url})", commit.short_sha()),
            None => format!("`{}`", commit.short_sha()),
        };
        md.push_str(&format!(" · **{author}** · {}", format::relative(commit.author_time, now)));
        if self.settings.hovers.age {
            let badge = format::age_badge(
                commit.author_time,
                &blame.line_times(),
                now,
                self.settings.heatmap.age_threshold_days,
            );
            md.push_str(&format!(" · {badge}"));
        }
        if let Some((name, url)) = &commit_link {
            md.push_str(&format!(" · [Open on {name}]({url})"));
        }
        md.push_str("\n\n");
        if let Some(lines) = self.hover_integrations(&ctx.root, commit, &info) {
            md.push_str(&lines);
            md.push_str("\n\n");
        }

        if self.settings.hovers.details {
            md.push_str(&format!("{}\n\n", format::absolute(commit.author_time, &self.settings.dates.format)));
            let message = self.commit_message(&ctx.root, &commit.sha);
            let message = if message.is_empty() { commit.summary.clone() } else { message };
            md.push_str(&md::message(&message, &info.autolinks));
            md.push_str("\n\n");
        }
        if self.settings.hovers.changes {
            let changes = self.line_changes(uri, ctx, commit, line, line0);
            md.push_str(&changes);
        }
        md
    }

    /// Integration lines for the hover: the pull request that brought the
    /// commit in, and the titles of up to three issues its summary references.
    /// Lookups run in the background; the hover waits `hoverWaitMs` at most and
    /// otherwise shows them on the next hover.
    fn hover_integrations(&mut self, root: &Path, commit: &Commit, info: &RepoInfo) -> Option<String> {
        if !self.settings.integrations.hovers {
            return None;
        }
        let api = self.api(root).ok()?;
        let refs: Vec<(RefKind, String)> = autolinks::references(&commit.summary, &info.autolinks).into_iter().take(3).collect();
        let pr_key = format!("pr:{}:{}", api.web_url(), commit.sha);
        let ref_key = |k: RefKind, id: &str| format!("ref:{}:{k:?}:{id}", api.web_url());
        let lookups = self.lookups.clone();
        let mut keys = vec![pr_key.clone()];
        let (a, sha) = (api.clone(), commit.sha.clone());
        let mut pr_result = lookups.get_or_start(&pr_key, move || a.prs_for_commit(&sha).map(Cached::Prs));
        let mut ref_results: Vec<(String, Option<Result<Cached, String>>)> = Vec::new();
        for (kind, id) in &refs {
            let key = ref_key(*kind, id);
            let (a, kind, id) = (api.clone(), *kind, id.clone());
            let r = lookups.get_or_start(&key, move || a.reference(kind, &id).map(Cached::Reference));
            keys.push(key.clone());
            ref_results.push((key, r));
        }
        if pr_result.is_none() || ref_results.iter().any(|(_, r)| r.is_none()) {
            let deadline = Instant::now() + Duration::from_millis(self.settings.integrations.hover_wait_ms);
            lookups.wait(&keys, deadline);
            if pr_result.is_none() {
                pr_result = lookups.peek(&pr_key);
            }
            for (key, r) in ref_results.iter_mut() {
                if r.is_none() {
                    *r = lookups.peek(key);
                }
            }
        }

        let mut lines = Vec::new();
        let mut pr_id = None;
        if let Some(Ok(Cached::Prs(prs))) = &pr_result {
            let pr = prs.iter().find(|p| p.state == PrState::Merged).or_else(|| prs.first());
            if let Some(pr) = pr {
                pr_id = Some(pr.id.clone());
                let state = match (pr.state, pr.draft) {
                    (PrState::Merged, _) => "merged",
                    (PrState::Closed, _) => "closed",
                    (PrState::Open, true) => "draft",
                    (PrState::Open, false) => "open",
                };
                lines.push(format!(
                    "via {} {} · {state}",
                    md::link(&format!("#{}", pr.id), &pr.url),
                    md::text(&pr.title, &info.autolinks)
                ));
            }
        }
        for ((kind, id), (_, r)) in refs.iter().zip(&ref_results) {
            if *kind == RefKind::PullRequest && pr_id.as_deref() == Some(id.as_str()) {
                continue;
            }
            if let Some(Ok(Cached::Reference(r))) = r {
                if !r.title.is_empty() {
                    lines.push(format!("{} {} · {}", md::link(&format!("#{}", r.id), &r.url), md::escape(&r.title), md::escape(&r.state)));
                }
            }
        }
        (!lines.is_empty()).then(|| lines.join("  \n"))
    }

    /// The integration client for the repository's hosting remote.
    fn api(&mut self, root: &Path) -> Result<Api, String> {
        if !self.settings.integrations.enabled {
            return Err("host integrations are off; set `integrations.enabled` to true in `lsp.lens-lsp.settings`".into());
        }
        let info = self.repo_info(root);
        let (_, provider) = info.provider.as_ref().ok_or("no remote with a supported host")?;
        // Servers the user configured may receive env-var tokens (see `resolve_auth`).
        let trusted: Vec<String> = self.settings.remotes.iter().filter_map(|r| r.domain.clone()).collect();
        Api::new(provider, &self.settings.integrations, self.http.clone(), &self.tokens, &trusted)
    }

    /// The "changes" part of the hover: the diff hunk of the commit that
    /// introduced the line (`previous ⟷ commit`). Committed lines only.
    fn line_changes(&mut self, uri: &str, ctx: &FileCtx, commit: &Commit, line: BlameLine, line0: usize) -> String {
        let (hunk, label) = match (&commit.previous_sha, &commit.previous_path) {
            (Some(prev), Some(prev_path)) => {
                let a = format!("{prev}:{prev_path}");
                let b = format!("{}:{}", commit.sha, commit.filename);
                let hunk = self
                    .diff_between(&ctx.root, &a, &b)
                    .and_then(|d| diff::hunk_for_line(&d, line.original_line));
                let label = format!("Changes `{}` ⟷ `{}`", &prev[..prev.len().min(7)], commit.short_sha());
                (hunk, label)
            }
            _ => (None, format!("Added in `{}`", commit.short_sha())),
        };
        let body = match hunk {
            Some(h) => {
                let h = diff::truncate_hunk(&h, self.settings.hovers.max_diff_lines);
                // Drop the `@@ … @@` header line.
                h.split_once('\n').map(|(_, rest)| rest.to_string()).unwrap_or(h)
            }
            None => format!("+ {}", self.line_text(uri, &ctx.path, line0).unwrap_or_default()),
        };
        let fence = if body.contains("```") { "````" } else { "```" };
        format!("{label}\n{fence}diff\n{body}\n{fence}\n")
    }

    // ---------------------------------------------------------------- code actions

    fn code_actions(&mut self, p: &Value) -> Value {
        let Some(uri) = p["textDocument"]["uri"].as_str() else {
            return json!([]);
        };
        let start = p["range"]["start"]["line"].as_u64().unwrap_or(0) as usize;
        let mut end = p["range"]["end"]["line"].as_u64().unwrap_or(start as u64) as usize;
        if end > start && p["range"]["end"]["character"].as_u64() == Some(0) {
            end -= 1; // a selection ending at column 0 excludes that line
        }
        if let Some(actions) = self.report_actions(uri, start) {
            return Value::Array(actions);
        }
        let mut actions: Vec<Value> = Vec::new();
        let groups = self.settings.code_actions.clone();
        if groups.workflow && is_patch_uri(uri) {
            actions.extend(self.patch_actions(uri, None));
        }
        let Some(ctx) = self.file_ctx(uri) else {
            return Value::Array(actions);
        };
        let blame = self.blame_for(uri).ok().map(|(_, b, _)| b);
        let info = self.repo_info(&ctx.root);
        let args = json!({ "uri": uri, "line": start, "endLine": end });
        let mut push = |title: String, command: &str| actions.push(action(&title, command, args.clone()));

        let committed = blame
            .as_ref()
            .and_then(|b| b.line(start))
            .map(|(c, _)| c.clone())
            .filter(|c| !c.is_uncommitted());
        if let Some(commit) = &committed {
            // "Show commit" is left to Zed's commit view (gutter or inline blame).
            let short = commit.short_sha().to_string();
            push(format!("ZedLens: Copy SHA {short}"), CMD_COPY_SHA);
            push("ZedLens: Copy Commit Message".into(), CMD_COPY_MESSAGE);
            if let (true, Some((_, provider))) = (groups.remote, &info.provider) {
                push(format!("ZedLens: Open Commit on {}", provider.name), CMD_OPEN_COMMIT);
            }
            if groups.history {
                push(format!("ZedLens: Show File Changes in {short}"), CMD_FILE_CHANGES);
                push(format!("ZedLens: Open File at Revision {short}"), CMD_OPEN_REVISION);
                if commit.previous_sha.is_some() {
                    push(format!("ZedLens: Open File Before {short}"), CMD_OPEN_PREVIOUS_REVISION);
                }
            }
        }
        if groups.history {
            let title = if end > start {
                format!("ZedLens: Show History of Lines {}–{}", start + 1, end + 1)
            } else {
                "ZedLens: Show Line History".into()
            };
            push(title, CMD_LINE_HISTORY);
            push("ZedLens: Show File Timeline".into(), CMD_FILE_TIMELINE);
            if let Some(base) = &info.base_ref {
                push(format!("ZedLens: Diff File with {base}"), CMD_DIFF_WITH_BASE);
            }
        }
        if let (true, Some((_, provider))) = (groups.remote, &info.provider) {
            let name = provider.name.clone();
            // Zed's `editor: open/copy permalink to line` already covers GitHub,
            // GitLab, Bitbucket Cloud and Gitea; only offer line links for other hosts.
            if !provider.kind.has_zed_permalinks() {
                let lines = if end > start { "Lines" } else { "Line" };
                push(format!("ZedLens: Open {lines} on {name}"), CMD_OPEN_LINE);
                push(format!("ZedLens: Open File on {name}"), CMD_OPEN_FILE);
                push(format!("ZedLens: Copy Remote {lines} URL"), CMD_COPY_REMOTE_URL);
            }
            if let Some(branch) = &info.branch {
                push(format!("ZedLens: Open Branch {branch} on {name}"), CMD_OPEN_BRANCH);
                if let Some(base) = info.default_branch.as_ref().filter(|b| *b != branch) {
                    push(format!("ZedLens: Open Comparison {base}...{branch} on {name}"), CMD_OPEN_COMPARE);
                    if provider.url(Resource::CreatePullRequest { base, head: branch }).is_some() {
                        push(format!("ZedLens: Create Pull Request on {name}"), CMD_CREATE_PR);
                    }
                }
            }
        }
        if groups.history && blame.is_some() {
            push("ZedLens: Show File Authors".into(), CMD_SHOW_AUTHORS);
        }
        if groups.repository {
            if let Some(base) = &info.base_ref {
                let head = info.branch.clone().unwrap_or_else(|| "HEAD".into());
                push(format!("ZedLens: Show Branch Comparison ({head} ⟷ {base})"), CMD_BRANCH_COMPARISON);
            }
            push("ZedLens: Show Repository Hotspots".into(), CMD_HOTSPOTS);
            push("ZedLens: Show Contributors".into(), CMD_CONTRIBUTORS);
        }
        if groups.workflow {
            if let Some(commit) = &committed {
                push(format!("ZedLens: Create Patch from Commit {}", commit.short_sha()), CMD_PATCH_COMMIT);
            }
            if let (Some(branch), Some(_)) = (&info.branch, &info.base_ref) {
                if info.default_branch.as_ref() != Some(branch) {
                    push(format!("ZedLens: Create Patch from Branch {branch}"), CMD_PATCH_BRANCH);
                }
            }
            push("ZedLens: Create Patch from Uncommitted Changes".into(), CMD_PATCH_WORKING);
            let integrated = self.settings.integrations.enabled
                && info.provider.as_ref().is_some_and(|(_, p)| integrations::supports(p.kind));
            if integrated {
                push("ZedLens: Show Launchpad".into(), CMD_LAUNCHPAD);
            }
            let root_key = path_key(&ctx.root);
            for (name, paths) in &self.settings.repository_groups {
                if integrated && paths.iter().any(|p| path_key(Path::new(p)) == root_key) {
                    actions.push(action(&format!("ZedLens: Show Launchpad for Group {name}"), CMD_LAUNCHPAD, json!({ "group": name })));
                }
            }
            if !self.settings.repository_groups.is_empty() {
                actions.push(action("ZedLens: Show Repository Groups", CMD_GROUP_STATUS, json!({})));
            }
        }
        Value::Array(actions)
    }

    /// Apply / share actions for a `.patch` or `.diff` file. The target
    /// repository is `root`, else the file's own repository, else the first
    /// workspace folder that is a repository.
    fn patch_actions(&mut self, uri: &str, root: Option<PathBuf>) -> Vec<Value> {
        let Some(path) = Url::parse(uri).ok().and_then(|u| u.to_file_path().ok()) else {
            return Vec::new();
        };
        let root = root
            .or_else(|| self.file_ctx(uri).map(|c| c.root))
            .or_else(|| self.workspace_roots.clone().iter().find_map(|r| self.git.repo_root(r)));
        let Some(root) = root else {
            return Vec::new();
        };
        let args = json!({ "path": path.to_string_lossy(), "root": root.to_string_lossy() });
        let mut actions = vec![action(&format!("ZedLens: Apply Patch to {}", repo_name(&root)), CMD_APPLY_PATCH, args.clone())];
        if self.settings.integrations.enabled {
            if let Ok(api) = self.api(&root) {
                if api.can_share() {
                    let title = match api.kind {
                        remotes::ProviderKind::GitLab => "ZedLens: Share Patch as Private GitLab Snippet",
                        _ => "ZedLens: Share Patch as Secret GitHub Gist",
                    };
                    actions.push(action(title, CMD_SHARE_PATCH, args));
                }
            }
        }
        actions
    }

    /// Code actions on a row of a generated document (and on generated patches).
    fn report_actions(&mut self, uri: &str, line: usize) -> Option<Vec<Value>> {
        let path = Url::parse(uri).ok()?.to_file_path().ok()?;
        let (doc_root, rows) = self.reports.get(&path_key(&path))?;
        let doc_root = doc_root.clone();
        let row = rows.get(&line).cloned();
        let mut actions = Vec::new();
        if is_patch_uri(uri) {
            actions.extend(self.patch_actions(uri, Some(doc_root.clone())));
        }
        let Some(row) = row else {
            return Some(actions);
        };
        let root = row.root.clone().unwrap_or(doc_root);
        let root_s = root.to_string_lossy().to_string();
        let info = self.repo_info(&root);
        let args = json!({ "root": root_s, "sha": row.sha, "file": row.file });
        let mut push = |title: String, command: &str| actions.push(action(&title, command, args.clone()));
        if let Some(sha) = &row.sha {
            let short = &sha[..sha.len().min(7)];
            push(format!("ZedLens: Copy SHA {short}"), CMD_COPY_SHA);
            push("ZedLens: Copy Commit Message".into(), CMD_COPY_MESSAGE);
            if let Some((_, provider)) = &info.provider {
                push(format!("ZedLens: Open Commit on {}", provider.name), CMD_OPEN_COMMIT);
            }
            if row.file.is_some() {
                push(format!("ZedLens: Show File Changes in {short}"), CMD_FILE_CHANGES);
                push(format!("ZedLens: Open File at Revision {short}"), CMD_OPEN_REVISION);
                push(format!("ZedLens: Open File Before {short}"), CMD_OPEN_PREVIOUS_REVISION);
            }
            push(format!("ZedLens: Create Patch from Commit {short}"), CMD_PATCH_COMMIT);
        }
        if let Some(file) = &row.file {
            if root.join(file).is_file() {
                push(format!("ZedLens: Open {file}"), CMD_OPEN_WORKING_FILE);
                push("ZedLens: Show File Timeline".into(), CMD_FILE_TIMELINE);
                if let (None, Some(base)) = (&row.sha, &info.base_ref) {
                    push(format!("ZedLens: Diff File with {base}"), CMD_DIFF_WITH_BASE);
                }
            }
        }
        if let Some(pr) = &row.pr {
            let pr_args = json!({
                "root": root_s,
                "pr": { "id": pr.id, "title": pr.title, "url": pr.url, "source": pr.source, "fetchRef": pr.fetch_ref }
            });
            actions.push(action(&format!("ZedLens: Open Pull Request #{}", pr.id), CMD_OPEN_URL, json!({ "url": pr.url })));
            actions.push(action("ZedLens: Copy Pull Request Link", CMD_COPY_TEXT, json!({ "text": pr.url, "what": "link" })));
            actions.push(action(&format!("ZedLens: Start Review of #{} (check out)", pr.id), CMD_START_REVIEW, pr_args));
        }
        if let Some(issue) = &row.issue {
            let issue_args = json!({ "root": root_s, "issue": { "id": issue.id, "title": issue.title, "url": issue.url } });
            actions.push(action(&format!("ZedLens: Open Issue #{}", issue.id), CMD_OPEN_URL, json!({ "url": issue.url })));
            actions.push(action("ZedLens: Copy Issue Link", CMD_COPY_TEXT, json!({ "text": issue.url, "what": "link" })));
            actions.push(action(&format!("ZedLens: Start Work on #{} (new branch)", issue.id), CMD_START_WORK, issue_args));
        }
        if let Some(group) = &row.group {
            let roots: Vec<String> = self.settings.repository_groups.get(group).cloned().unwrap_or_default();
            actions.push(action(&format!("ZedLens: Fetch All Repositories in {group}"), CMD_FETCH, json!({ "roots": roots })));
            if self.settings.integrations.enabled {
                actions.push(action(&format!("ZedLens: Show Launchpad for Group {group}"), CMD_LAUNCHPAD, json!({ "group": group })));
            }
        }
        let is_repo_row = row.root.is_some() && row.pr.is_none() && row.issue.is_none() && row.sha.is_none() && row.file.is_none();
        if is_repo_row && root.is_dir() {
            let name = repo_name(&root);
            actions.push(action(&format!("ZedLens: Fetch {name}"), CMD_FETCH, json!({ "roots": [root_s] })));
            if self.settings.integrations.enabled {
                actions.push(action(&format!("ZedLens: Show Launchpad for {name}"), CMD_LAUNCHPAD, json!({ "root": root_s })));
            }
            if info.base_ref.is_some() {
                actions.push(action(&format!("ZedLens: Show Branch Comparison for {name}"), CMD_BRANCH_COMPARISON, json!({ "root": root_s })));
            }
        }
        Some(actions)
    }

    // ---------------------------------------------------------------- code lens

    fn code_lens(&mut self, p: &Value) -> Value {
        let Some(uri) = p["textDocument"]["uri"].as_str() else {
            return json!([]);
        };
        if !self.settings.code_lens.enabled {
            return json!([]);
        }
        let (ctx, blame) = match self.blame_for(uri) {
            Ok((ctx, blame, _)) => (ctx, blame),
            Err(BlameError::Paused) => {
                return json!([lens(
                    0,
                    "ZedLens: unsaved changes, blame paused until you save",
                    CMD_REFRESH,
                    json!({ "uri": uri })
                )])
            }
            Err(_) => return json!([]),
        };
        let info = self.repo_info(&ctx.root);
        let settings = self.settings.code_lens.clone();
        let mut lenses = Vec::new();
        // Zed only renders lenses that carry a command.
        let recent_command = if info.provider.is_some() { CMD_OPEN_COMMIT } else { CMD_COPY_SHA };

        if settings.recent_change {
            if let Some(c) = blame.most_recent() {
                let title = self.recent_change_title(c, &info);
                lenses.push(lens(0, &title, recent_command, json!({ "uri": uri, "sha": c.sha })));
            }
        }
        if settings.authors {
            let authors = blame.authors();
            if !authors.is_empty() {
                lenses.push(lens(0, &authors_title(&authors), CMD_SHOW_AUTHORS, json!({ "uri": uri })));
            }
        }
        if settings.blocks {
            let text = self.doc_text(uri, &ctx.path).unwrap_or_default();
            for (first, last) in blocks::top_level_blocks(&text, settings.min_block_lines) {
                // The file-level lenses already sit on line 0.
                if first == 0 {
                    continue;
                }
                if settings.recent_change {
                    if let Some(c) = blame.most_recent_in(first, last) {
                        let title = self.recent_change_title(c, &info);
                        lenses.push(lens(first, &title, recent_command, json!({ "uri": uri, "sha": c.sha })));
                    }
                }
                if settings.authors {
                    let authors = blame.authors_in(first, last);
                    if !authors.is_empty() {
                        let args = json!({ "uri": uri, "line": first, "endLine": last });
                        lenses.push(lens(first, &authors_title(&authors), CMD_LINE_HISTORY, args));
                    }
                }
            }
        }
        Value::Array(lenses)
    }

    fn recent_change_title(&self, c: &Commit, info: &RepoInfo) -> String {
        let fctx = Ctx {
            commit: c,
            message: None,
            is_you: Self::is_you(c, info),
            now: now_secs(),
            date_style: self.settings.dates.style,
            date_format: &self.settings.dates.format,
        };
        format::format(&self.settings.code_lens.recent_change_format, &fctx).replace(['\n', '\r'], " ")
    }

    // ---------------------------------------------------------------- document links

    /// Links in generated documents (Zed only follows them in the editor when
    /// they are document links; the Markdown preview follows them by itself).
    fn document_links(&mut self, p: &Value) -> Value {
        static LINK: OnceLock<Regex> = OnceLock::new();
        let re = LINK.get_or_init(|| {
            Regex::new(r#"\[(?:[^\]\\]|\\.)*\]\(((?:https?|file)://[^)\s]+)(?:\s+"[^"]*")?\)"#).expect("valid regex")
        });
        let Some(uri) = p["textDocument"]["uri"].as_str() else {
            return json!([]);
        };
        let Some(path) = Url::parse(uri).ok().and_then(|u| u.to_file_path().ok()) else {
            return json!([]);
        };
        if !self.reports.contains_key(&path_key(&path)) {
            return json!([]);
        }
        let Some(text) = self.doc_text(uri, &path) else {
            return json!([]);
        };
        let mut links = Vec::new();
        for (n, line) in text.lines().enumerate() {
            for caps in re.captures_iter(line) {
                let (Some(whole), Some(target)) = (caps.get(0), caps.get(1)) else {
                    continue;
                };
                let col = |byte: usize| line[..byte].encode_utf16().count();
                links.push(json!({
                    "range": {
                        "start": { "line": n, "character": col(whole.start()) },
                        "end": { "line": n, "character": col(whole.end()) }
                    },
                    "target": target.as_str()
                }));
            }
        }
        Value::Array(links)
    }

    // ---------------------------------------------------------------- commands

    fn execute_command(&mut self, p: &Value) {
        let command = p["command"].as_str().unwrap_or("").to_string();
        let arg = p["arguments"].get(0).cloned().unwrap_or(Value::Null);
        if let Err(e) = self.run_command(&command, &arg) {
            self.show_message(1, &format!("ZedLens: {e}"));
        }
    }

    fn run_command(&mut self, command: &str, arg: &Value) -> Result<(), String> {
        match command {
            CMD_REFRESH => {
                self.blames.clear();
                self.failures.clear();
                self.repos.clear();
                self.tokens.lock().map(|mut t| t.clear()).ok();
                self.lookups.clear();
                self.refresh();
                return Ok(());
            }
            CMD_OPEN_URL => {
                let url = arg["url"].as_str().filter(|u| u.starts_with("https://") || u.starts_with("http://"));
                self.open_url(url.ok_or("missing link")?);
                return Ok(());
            }
            CMD_COPY_TEXT => {
                let text = arg["text"].as_str().ok_or("nothing to copy")?.to_string();
                self.copy(&text, arg["what"].as_str().unwrap_or("text"));
                return Ok(());
            }
            CMD_GROUP_STATUS => return self.show_group_status(),
            CMD_FETCH => return self.confirm_fetch(arg),
            CMD_LAUNCHPAD if arg["group"].is_string() => {
                let group = arg["group"].as_str().unwrap_or_default().to_string();
                let paths = self
                    .settings
                    .repository_groups
                    .get(&group)
                    .cloned()
                    .ok_or_else(|| format!("no repository group {group}"))?;
                let roots: Vec<PathBuf> = paths.iter().filter_map(|p| self.git.repo_root(Path::new(p))).collect();
                return self.show_launchpad(&roots, &format!("group {group}"));
            }
            _ => {}
        }
        let t = self.target(arg)?;
        let line = arg["line"].as_u64().unwrap_or(0) as usize;
        let end_line = arg["endLine"].as_u64().map(|v| v as usize).unwrap_or(line).max(line);

        match command {
            CMD_COPY_SHA | CMD_COPY_MESSAGE | CMD_OPEN_COMMIT => {
                let sha = self.commit_sha(&t, arg, line)?;
                match command {
                    CMD_COPY_SHA => self.copy(&sha, "SHA"),
                    CMD_COPY_MESSAGE => {
                        let message = self.commit_message(&t.root, &sha);
                        self.copy(&message, "commit message");
                    }
                    _ => {
                        let url = self.remote_url(&t.root, Resource::Commit { sha: &sha })?;
                        self.open_url(&url);
                    }
                }
                Ok(())
            }
            CMD_OPEN_FILE | CMD_OPEN_LINE | CMD_COPY_REMOTE_URL => {
                let ctx = t.file()?;
                let info = self.repo_info(&t.root);
                let head = info.head.clone().ok_or("the repository has no commits")?;
                let (start, end) = if command == CMD_OPEN_FILE {
                    (None, None)
                } else {
                    (Some(line as u32 + 1), Some(end_line as u32 + 1))
                };
                let url = self.remote_url(
                    &t.root,
                    Resource::File { rev: &head, is_branch: false, file: &ctx.rel, start, end },
                )?;
                if command == CMD_COPY_REMOTE_URL {
                    self.copy(&url, "remote URL");
                } else {
                    self.open_url(&url);
                }
                Ok(())
            }
            CMD_OPEN_BRANCH | CMD_OPEN_COMPARE | CMD_CREATE_PR => {
                let info = self.repo_info(&t.root);
                let branch = info.branch.clone().ok_or("HEAD is detached; no current branch")?;
                let base = info.default_branch.clone().unwrap_or_else(|| "main".into());
                let resource = match command {
                    CMD_OPEN_BRANCH => Resource::Branch { branch: &branch },
                    CMD_OPEN_COMPARE => Resource::Compare { base: &base, head: &branch },
                    _ => Resource::CreatePullRequest { base: &base, head: &branch },
                };
                let url = self.remote_url(&t.root, resource)?;
                self.open_url(&url);
                Ok(())
            }
            CMD_SHOW_AUTHORS => {
                let uri = t.uri.as_deref().ok_or("this action needs an open file")?;
                let rel = t.file()?.rel.clone();
                let (_, blame, _) = self.blame_for(uri).map_err(|_| "could not blame this file")?;
                let authors = blame.authors();
                let total: usize = authors.iter().map(|(_, n)| n).sum();
                let mut md = format!("# Authors of {}\n\n| Author | Lines | Share |\n|---|---:|---:|\n", md::code(&rel));
                for (name, n) in &authors {
                    let share = if total == 0 { 0.0 } else { *n as f64 * 100.0 / total as f64 };
                    md.push_str(&format!("| {} | {n} | {share:.1}% |\n", md::escape(name)));
                }
                let path = self.write_temp(&format!("authors-{}.md", md::sanitize(&rel)), &md)?;
                self.open_document(&path)
            }
            CMD_LINE_HISTORY => self.show_line_history(&t, line, end_line),
            CMD_FILE_TIMELINE => self.show_file_timeline(&t),
            CMD_BRANCH_COMPARISON => self.show_branch_comparison(&t.root),
            CMD_HOTSPOTS => self.show_hotspots(&t.root),
            CMD_CONTRIBUTORS => self.show_contributors(&t.root),
            CMD_OPEN_REVISION | CMD_OPEN_PREVIOUS_REVISION | CMD_FILE_CHANGES => {
                let rev = self.rev_target(&t, arg, line)?;
                let short = rev.sha[..rev.sha.len().min(7)].to_string();
                match command {
                    CMD_OPEN_REVISION => self.open_snapshot(&t.root, &rev.sha, &rev.path),
                    CMD_OPEN_PREVIOUS_REVISION => {
                        let (prev, prev_path) = rev
                            .prev
                            .ok_or_else(|| format!("{} was added in {short}; there is no earlier revision", rev.path))?;
                        self.open_snapshot(&t.root, &prev, &prev_path)
                    }
                    _ => {
                        let mut args = vec![
                            "show",
                            "-M",
                            "--format=fuller",
                            "--no-color",
                            "--no-ext-diff",
                            rev.sha.as_str(),
                            "--",
                        ];
                        if let Some((_, prev_path)) = rev.prev.as_ref().filter(|(_, p)| *p != rev.path) {
                            args.push(prev_path.as_str());
                        }
                        args.push(rev.path.as_str());
                        let out = self.git.run(&t.root, args, None)?;
                        let name = format!("changes-{short}-{}.diff", md::sanitize(&rev.path));
                        let path = self.write_temp(&name, &out)?;
                        self.open_document(&path)
                    }
                }
            }
            CMD_DIFF_WITH_BASE => {
                let ctx = t.file()?.clone();
                let info = self.repo_info(&t.root);
                let base = info.base_ref.clone().ok_or("no default branch found to compare with")?;
                let merge_base = self
                    .git
                    .value(&t.root, ["merge-base", base.as_str(), "HEAD"])
                    .ok_or_else(|| format!("HEAD and {base} have no common history"))?;
                let out = self.git.run(
                    &t.root,
                    ["diff", "-M", "--no-color", "--no-ext-diff", merge_base.as_str(), "--", ctx.rel.as_str()],
                    None,
                )?;
                if out.trim().is_empty() {
                    self.show_message(3, &format!("ZedLens: {} has no changes since it branched from {base}", ctx.rel));
                    return Ok(());
                }
                let header = format!(
                    "# ZedLens: {} in the working tree (saved changes) vs. its merge base with {base} ({})\n\n",
                    ctx.rel,
                    &merge_base[..merge_base.len().min(7)]
                );
                let name = format!("vs-{}-{}.diff", md::sanitize(&base), md::sanitize(&ctx.rel));
                let path = self.write_temp(&name, &(header + &out))?;
                self.open_document(&path)
            }
            CMD_OPEN_WORKING_FILE => {
                let path = t.file()?.path.clone();
                self.open_document(&path)
            }
            CMD_LAUNCHPAD => {
                let name = repo_name(&t.root);
                self.show_launchpad(std::slice::from_ref(&t.root), &name)
            }
            CMD_START_REVIEW => self.start_review(&t.root, &arg["pr"]),
            CMD_START_WORK => self.start_work(&t.root, &arg["issue"]),
            CMD_PATCH_COMMIT => {
                let sha = self.commit_sha(&t, arg, line)?;
                self.patch_from_commit(&t.root, &sha)
            }
            CMD_PATCH_BRANCH => self.patch_from_branch(&t.root),
            CMD_PATCH_WORKING => self.patch_from_working(&t.root),
            CMD_APPLY_PATCH | CMD_SHARE_PATCH => {
                let path = PathBuf::from(arg["path"].as_str().ok_or("missing patch file")?);
                if command == CMD_APPLY_PATCH {
                    self.apply_patch(&t.root, &path)
                } else {
                    self.confirm_share(&t.root, &path)
                }
            }
            other => Err(format!("unknown command {other}")),
        }
    }

    // ---------------------------------------------------------------- write operations

    /// Asks before a write operation: one button per choice, plus Cancel.
    fn confirm(&mut self, message: &str, choices: Vec<(String, Choice)>) {
        let mut buttons: Vec<Value> = choices.iter().map(|(title, _)| json!({ "title": title })).collect();
        buttons.push(json!({ "title": "Cancel" }));
        let id = self.send_request("window/showMessageRequest", json!({ "type": 3, "message": message, "actions": buttons }));
        self.pending.insert(id, choices);
    }

    fn run_choice(&mut self, choice: Choice) -> Result<(), String> {
        match choice {
            Choice::Git(plan) => {
                let Plan { runs, keep_going, success, then_compare } = plan;
                let title = format!("ZedLens: git {}", runs.first().and_then(|(_, a)| a.first()).cloned().unwrap_or_default());
                let git = self.git.clone();
                self.background(
                    &title,
                    move || {
                        let mut errors = Vec::new();
                        for (cwd, args) in &runs {
                            eprintln!("lens-lsp: running `git {}` in {}", args.join(" "), cwd.display());
                            if let Err(e) = git.run(cwd, args.iter(), None) {
                                errors.push(format!("`git {}` failed in {}: {}", args.join(" "), repo_name(cwd), first_lines(&e, 3)));
                                if !keep_going {
                                    return (errors, true);
                                }
                            }
                        }
                        (errors, false)
                    },
                    move |s, (errors, stopped)| {
                        s.after_write();
                        if stopped {
                            return Err(errors.join("; "));
                        }
                        if errors.is_empty() {
                            s.show_message(3, &format!("ZedLens: {success}"));
                        } else {
                            s.show_message(2, &format!("ZedLens: {success}, but {} failed: {}", errors.len(), errors.join("; ")));
                        }
                        match then_compare {
                            Some(root) => s.show_branch_comparison(&root),
                            None => Ok(()),
                        }
                    },
                );
                Ok(())
            }
            Choice::Share { root, path } => {
                let api = self.api(&root)?;
                let bytes = fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                // Gists and snippets are text; uploading a lossy copy would corrupt the patch.
                let content = String::from_utf8(bytes)
                    .map_err(|_| format!("{} is not UTF-8 text, so it can't be shared as a gist or snippet", path.display()))?;
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "patch.diff".into());
                self.background(
                    &format!("ZedLens: sharing {name}"),
                    move || {
                        let url = api.share_patch(&name, &format!("{name} (shared from ZedLens)"), &content);
                        (name, url)
                    },
                    |s, (name, url)| {
                        let url = url?;
                        eprintln!("lens-lsp: shared {name} as {url}");
                        s.copy(&url, "share link");
                        Ok(())
                    },
                );
                Ok(())
            }
        }
    }

    /// Caches that a write operation may have made stale.
    fn after_write(&mut self) {
        self.repos.clear();
        self.blames.clear();
        self.failures.clear();
        self.messages.clear();
        self.refresh();
    }

    fn branch_exists(&self, root: &Path, branch: &str) -> bool {
        let full = format!("refs/heads/{branch}");
        self.git.run(root, ["rev-parse", "--verify", "--quiet", full.as_str()], None).is_ok()
    }

    fn check_branch_name(&self, root: &Path, branch: &str) -> Result<(), String> {
        // Names can contain host data (a pull request's source branch); never let one read as an option.
        if branch.is_empty() || branch.starts_with('-') {
            return Err(format!("`{branch}` is not a valid branch name; adjust `startWork` templates"));
        }
        self.git
            .run(root, ["check-ref-format", "--branch", branch], None)
            .map(|_| ())
            .map_err(|_| format!("`{branch}` is not a valid branch name; adjust `startWork` templates"))
    }

    fn worktree_path(&self, root: &Path, branch: &str) -> Result<PathBuf, String> {
        let dir = match &self.settings.start_work.worktree_directory {
            Some(d) if !d.is_empty() => PathBuf::from(d),
            _ => root.parent().map(|p| p.join("worktrees")).ok_or("the repository has no parent folder")?,
        };
        let path = dir.join(format!("{}-{}", repo_name(root), md::sanitize(branch)));
        if path.exists() {
            return Err(format!("{} already exists", path.display()));
        }
        Ok(path)
    }

    fn switch_choice(root: &Path, branch: &str) -> Vec<(String, Choice)> {
        vec![(
            format!("Switch to {branch}"),
            Choice::Git(Plan {
                runs: vec![(root.to_path_buf(), vec!["switch".into(), branch.into()])],
                keep_going: false,
                success: format!("switched to {branch}"),
                then_compare: None,
            }),
        )]
    }

    /// Fetches a pull request into a new local branch and checks it out (or
    /// adds a worktree for it), after confirmation.
    fn start_review(&mut self, root: &Path, pr: &Value) -> Result<(), String> {
        let id = pr["id"].as_str().ok_or("missing pull request")?.to_string();
        let title = pr["title"].as_str().unwrap_or_default().to_string();
        let source = pr["source"].as_str().unwrap_or_default().to_string();
        let fetch_ref = pr["fetchRef"].as_str().filter(|r| !r.is_empty()).ok_or("this pull request has no source to fetch")?.to_string();
        let info = self.repo_info(root);
        let remote = info.provider.as_ref().map(|(name, _)| name.clone()).ok_or("no remote with a supported host")?;
        let branch = expand(
            &self.settings.start_work.review_branch_template,
            &[("id", &id), ("slug", &slug(&title)), ("source", &source), ("prefix", &self.settings.start_work.prefix)],
        );
        self.check_branch_name(root, &branch)?;
        if self.branch_exists(root, &branch) {
            self.confirm(&format!("Branch {branch} already exists. Switch to it?"), Self::switch_choice(root, &branch));
            return Ok(());
        }
        let worktree = self.worktree_path(root, &branch)?;
        let fetch = vec!["fetch".to_string(), remote.clone(), format!("{fetch_ref}:refs/heads/{branch}")];
        let choices = vec![
            (
                "Check Out".to_string(),
                Choice::Git(Plan {
                    runs: vec![(root.to_path_buf(), fetch.clone()), (root.to_path_buf(), vec!["switch".into(), branch.clone()])],
                    keep_going: false,
                    success: format!("checked out #{id} as {branch}"),
                    then_compare: Some(root.to_path_buf()),
                }),
            ),
            (
                "Create Worktree".to_string(),
                Choice::Git(Plan {
                    runs: vec![
                        (root.to_path_buf(), fetch),
                        (root.to_path_buf(), vec!["worktree".into(), "add".into(), worktree.to_string_lossy().into(), branch.clone()]),
                    ],
                    keep_going: false,
                    success: format!(
                        "created worktree {} for #{id}; switch to it with Zed's worktree picker (`git: worktree`)",
                        worktree.display()
                    ),
                    then_compare: Some(worktree.clone()),
                }),
            ),
        ];
        self.confirm(
            &format!("Start review of #{id} \"{title}\"? This fetches {fetch_ref} from {remote} into a new branch {branch}."),
            choices,
        );
        Ok(())
    }

    /// Creates a branch (or worktree) for an issue from the default branch,
    /// after confirmation.
    fn start_work(&mut self, root: &Path, issue: &Value) -> Result<(), String> {
        let id = issue["id"].as_str().ok_or("missing issue")?.to_string();
        let title = issue["title"].as_str().unwrap_or_default().to_string();
        let s = &self.settings.start_work;
        let branch = expand(&s.branch_template, &[("id", &id), ("slug", &slug(&title)), ("prefix", &s.prefix)]);
        self.check_branch_name(root, &branch)?;
        if self.branch_exists(root, &branch) {
            self.confirm(&format!("Branch {branch} already exists. Switch to it?"), Self::switch_choice(root, &branch));
            return Ok(());
        }
        let base = self.repo_info(root).base_ref.clone().unwrap_or_else(|| "HEAD".into());
        let worktree = self.worktree_path(root, &branch)?;
        let choices = vec![
            (
                "Create Branch".to_string(),
                Choice::Git(Plan {
                    runs: vec![(root.to_path_buf(), vec!["switch".into(), "--no-track".into(), "-c".into(), branch.clone(), base.clone()])],
                    keep_going: false,
                    success: format!("created and switched to {branch} (from {base})"),
                    then_compare: None,
                }),
            ),
            (
                "Create Worktree".to_string(),
                Choice::Git(Plan {
                    runs: vec![(
                        root.to_path_buf(),
                        vec![
                            "worktree".into(),
                            "add".into(),
                            "--no-track".into(),
                            "-b".into(),
                            branch.clone(),
                            worktree.to_string_lossy().into(),
                            base.clone(),
                        ],
                    )],
                    keep_going: false,
                    success: format!(
                        "created worktree {} on {branch}; switch to it with Zed's worktree picker (`git: worktree`)",
                        worktree.display()
                    ),
                    then_compare: None,
                }),
            ),
        ];
        self.confirm(&format!("Start work on #{id} \"{title}\"? This creates the branch {branch} from {base}."), choices);
        Ok(())
    }

    fn confirm_fetch(&mut self, arg: &Value) -> Result<(), String> {
        let roots: Vec<PathBuf> = arg["roots"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).map(PathBuf::from).filter(|p| p.is_dir()).collect())
            .unwrap_or_default();
        if roots.is_empty() {
            return Err("no repositories to fetch".into());
        }
        let n = roots.len();
        let what = if n == 1 { repo_name(&roots[0]) } else { format!("{n} repositories") };
        let runs = roots.into_iter().map(|r| (r, vec!["fetch".to_string(), "--all".into()])).collect();
        self.confirm(
            &format!("Fetch {what}? This runs `git fetch --all`; nothing is merged, rebased or deleted."),
            vec![(
                "Fetch".into(),
                Choice::Git(Plan { runs, keep_going: true, success: format!("fetched {what}"), then_compare: None }),
            )],
        );
        Ok(())
    }

    // ---------------------------------------------------------------- patches

    fn patches_dir(&self) -> PathBuf {
        match &self.settings.patches.directory {
            Some(d) if !d.is_empty() => PathBuf::from(d),
            _ => self.temp_dir.join("patches"),
        }
    }

    /// Saves a patch byte for byte, remembers its repository (for Apply/Share), opens it.
    fn save_patch(&mut self, root: &Path, name: &str, content: &[u8], what: &str) -> Result<(), String> {
        if content.iter().all(u8::is_ascii_whitespace) {
            return Err(format!("{what}: nothing to put in a patch"));
        }
        let dir = self.patches_dir();
        fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let path = dir.join(name);
        fs::write(&path, content).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        self.reports.insert(path_key(&path), (root.to_path_buf(), HashMap::new()));
        self.show_message(3, &format!("ZedLens: saved {what} to {}", path.display()));
        self.open_document(&path)
    }

    fn patch_from_commit(&mut self, root: &Path, sha: &str) -> Result<(), String> {
        let out = self.git.run_bytes(root, ["format-patch", "-1", "--stdout", "--no-color", sha], None)?;
        let subject = self.git.value(root, ["log", "-1", "--format=%s", sha]).unwrap_or_default();
        let name = format!("{}-{}.patch", &sha[..sha.len().min(7)], slug(&subject));
        self.save_patch(root, &name, &out, &format!("commit {}", &sha[..sha.len().min(7)]))
    }

    fn patch_from_branch(&mut self, root: &Path) -> Result<(), String> {
        let info = self.repo_info(root);
        let base = info.base_ref.clone().ok_or("no default branch found to compare with")?;
        let branch = info.branch.clone().unwrap_or_else(|| "HEAD".into());
        let merge_base = self
            .git
            .value(root, ["merge-base", base.as_str(), "HEAD"])
            .ok_or_else(|| format!("HEAD and {base} have no common history"))?;
        let range = format!("{merge_base}..HEAD");
        let out = self.git.run_bytes(root, ["format-patch", "--stdout", "--no-color", range.as_str()], None)?;
        let name = format!("{}-since-{}.patch", md::sanitize(&branch), md::sanitize(&base));
        self.save_patch(root, &name, &out, &format!("commits on {branch} since {base}"))
    }

    fn patch_from_working(&mut self, root: &Path) -> Result<(), String> {
        let out = self.git.run_bytes(root, ["diff", "--binary", "--no-color", "--no-ext-diff", "HEAD"], None)?;
        let stamp = format::absolute(now_secs(), "%Y%m%d-%H%M%S");
        let name = format!("uncommitted-{}-{stamp}.patch", md::sanitize(&repo_name(root)));
        self.save_patch(root, &name, &out, "uncommitted changes (tracked files)")
    }

    /// Checks that a patch applies (plainly, else with a three-way merge), then
    /// asks how to apply it.
    fn apply_patch(&mut self, root: &Path, path: &Path) -> Result<(), String> {
        let p = path.to_string_lossy().to_string();
        let three_way = match self.git.run(root, ["apply", "--check", p.as_str()], None) {
            Ok(_) => false,
            Err(plain) => match self.git.run(root, ["apply", "--check", "--3way", p.as_str()], None) {
                Ok(_) => true,
                Err(_) => return Err(format!("the patch does not apply to {}: {}", repo_name(root), first_lines(&plain, 3))),
            },
        };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let text = fs::read_to_string(path).unwrap_or_default();
        let mbox = text.starts_with("From ") && text.contains("\nSubject: ");
        let mut apply_args = vec!["apply".to_string()];
        if three_way {
            apply_args.push("--3way".into());
        }
        apply_args.push(p.clone());
        let mut choices = vec![(
            "Apply to Working Tree".to_string(),
            Choice::Git(Plan {
                runs: vec![(root.to_path_buf(), apply_args)],
                keep_going: false,
                success: format!("applied {name}; review the changes in Zed's Project Diff (`git: diff`)"),
                then_compare: None,
            }),
        )];
        if mbox {
            choices.push((
                "Apply as Commits".to_string(),
                Choice::Git(Plan {
                    runs: vec![(root.to_path_buf(), vec!["am".into(), "--3way".into(), p])],
                    keep_going: false,
                    success: format!("applied {name} as commits (`git am --abort` undoes a stopped run)"),
                    then_compare: None,
                }),
            ));
        }
        let how = if three_way { "with a three-way merge" } else { "cleanly" };
        self.confirm(&format!("Apply {name} to {}? It applies {how}.", repo_name(root)), choices);
        Ok(())
    }

    fn confirm_share(&mut self, root: &Path, path: &Path) -> Result<(), String> {
        let api = self.api(root)?;
        if !api.can_share() {
            return Err(format!("sharing needs a GitHub or GitLab token; {} has none", api.name));
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let (what, who) = match api.kind {
            remotes::ProviderKind::GitLab => ("a private snippet", "people with access to your GitLab account"),
            _ => ("a secret gist", "anyone who has the link"),
        };
        self.confirm(
            &format!("Upload {name} to {} as {what}? It can be seen by {who}.", api.name),
            vec![("Share".into(), Choice::Share { root: root.to_path_buf(), path: path.to_path_buf() })],
        );
        Ok(())
    }

    // ---------------------------------------------------------------- launchpad and groups

    fn show_launchpad(&mut self, roots: &[PathBuf], title: &str) -> Result<(), String> {
        let first = roots.first().cloned().ok_or("no repositories")?;
        let mut jobs = Vec::new();
        for root in roots {
            let info = self.repo_info(root);
            let host = info.provider.as_ref().map(|(_, p)| p.name.clone()).unwrap_or_else(|| "no host".into());
            jobs.push((repo_name(root), root.clone(), host, self.api(root)));
        }
        if let [(_, _, _, Err(e))] = jobs.as_slice() {
            return Err(e.clone());
        }
        let (title, many) = (title.to_string(), roots.len() > 1);
        self.background(
            &format!("ZedLens: loading Launchpad for {title}"),
            move || {
                std::thread::scope(|s| {
                    let handles: Vec<_> = jobs
                        .into_iter()
                        .map(|(name, root, host, api)| {
                            s.spawn(move || reports::LaunchpadRepo { name, root, host, data: api.and_then(|a| a.launchpad()) })
                        })
                        .collect();
                    handles.into_iter().filter_map(|h| h.join().ok()).collect::<Vec<_>>()
                })
            },
            move |s, repos| {
                let info = s.repo_info(&first);
                let mut ctx = s.report_ctx(&first, &info);
                if many {
                    ctx.autolinks = &[];
                }
                let doc = reports::launchpad(&ctx, &title, &repos);
                s.publish(&first, &format!("launchpad-{}.md", md::sanitize(&title)), doc)
            },
        );
        Ok(())
    }

    fn repo_status(&self, path: &Path) -> RepoStatus {
        let mut s = RepoStatus { name: repo_name(path), root: path.to_path_buf(), ..Default::default() };
        let Some(root) = path.is_dir().then(|| self.git.repo_root(path)).flatten() else {
            return s;
        };
        s.exists = true;
        if let Ok(out) = self.git.run(&root, ["status", "--porcelain=v2", "--branch"], None) {
            reports::parse_status_v2(&out, &mut s);
        }
        s.last_fetch = self
            .git
            .value(&root, ["rev-parse", "--git-path", "FETCH_HEAD"])
            .map(|p| root.join(p))
            .and_then(|p| fs::metadata(p).ok()?.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64);
        s.last_commit = self.git.value(&root, ["log", "-1", "--format=%ct"]).and_then(|t| t.parse().ok());
        s.root = root;
        s
    }

    fn show_group_status(&mut self) -> Result<(), String> {
        let groups: Vec<(String, Vec<RepoStatus>)> = self
            .settings
            .repository_groups
            .iter()
            .map(|(name, paths)| (name.clone(), paths.iter().map(|p| self.repo_status(Path::new(p))).collect()))
            .collect();
        let ctx = reports::Ctx {
            root: &self.temp_dir,
            provider: None,
            autolinks: &[],
            now: now_secs(),
            date_format: &self.settings.dates.format,
        };
        let doc = reports::group_status(&ctx, &groups);
        let root = self.temp_dir.clone();
        self.publish(&root, "repository-groups.md", doc)
    }

    /// The command's repository and file: from `uri` (an editor) or from
    /// `root`/`file` (a row of a generated document).
    fn target(&mut self, arg: &Value) -> Result<Target, String> {
        if let Some(uri) = arg["uri"].as_str() {
            let ctx = self.file_ctx(uri).ok_or("this file is not in a git repository")?;
            return Ok(Target {
                root: ctx.root.clone(),
                file: Some(ctx),
                uri: Some(uri.to_string()),
            });
        }
        let root = PathBuf::from(arg["root"].as_str().ok_or("missing document")?);
        let file = arg["file"].as_str().map(|rel| FileCtx {
            path: root.join(rel),
            root: root.clone(),
            rel: rel.to_string(),
        });
        Ok(Target { root, file, uri: None })
    }

    /// `arg.sha`, or the commit that last changed `line` of the open document.
    fn commit_sha(&mut self, t: &Target, arg: &Value, line: usize) -> Result<String, String> {
        if let Some(sha) = arg["sha"].as_str() {
            return Ok(sha.to_string());
        }
        let uri = t.uri.as_deref().ok_or("no commit given")?;
        let (_, blame, _) = self.blame_for(uri).map_err(|_| "could not blame this file")?;
        let commit = blame.line(line).map(|(c, _)| c.clone()).ok_or("no blame information for this line")?;
        if commit.is_uncommitted() {
            return Err("this line has uncommitted changes".into());
        }
        Ok(commit.sha)
    }

    /// The file at the commit that last changed `line` (or at `arg.sha`), and at
    /// that commit's parent. Uncommitted lines use the file's latest commit.
    fn rev_target(&mut self, t: &Target, arg: &Value, line: usize) -> Result<RevTarget, String> {
        let ctx = t.file()?.clone();
        let parent_of = |git: &Git, sha: &str| {
            let spec = format!("{sha}^");
            git.value(&t.root, ["rev-parse", "--verify", "--quiet", spec.as_str()])
        };
        if let Some(sha) = arg["sha"].as_str() {
            let prev = parent_of(&self.git, sha).map(|p| (p, ctx.rel.clone()));
            return Ok(RevTarget { sha: sha.into(), path: ctx.rel, prev });
        }
        let uri = t.uri.as_deref().ok_or("no commit given")?;
        let (_, blame, _) = self.blame_for(uri).map_err(|_| "could not blame this file")?;
        if let Some((c, _)) = blame.line(line).filter(|(c, _)| !c.is_uncommitted()) {
            let prev = c.previous_sha.clone().zip(c.previous_path.clone());
            return Ok(RevTarget { sha: c.sha.clone(), path: c.filename.clone(), prev });
        }
        let sha = self
            .git
            .value(&t.root, ["log", "-1", "--format=%H", "--", ctx.rel.as_str()])
            .ok_or("this file has no commits yet")?;
        let prev = parent_of(&self.git, &sha).map(|p| (p, ctx.rel.clone()));
        Ok(RevTarget { sha, path: ctx.rel, prev })
    }

    /// Writes `path` as of `sha` to a read-only temp file (keeping the file name,
    /// so Zed picks the right language) and opens it.
    fn open_snapshot(&mut self, root: &Path, sha: &str, path: &str) -> Result<(), String> {
        let spec = format!("{sha}:{path}");
        let content = self
            .git
            .run(root, ["show", spec.as_str()], None)
            .map_err(|_| format!("{path} does not exist at {}", &sha[..sha.len().min(7)]))?;
        let name = path.rsplit('/').next().unwrap_or(path);
        let rel = format!("rev/{}/{name}", &sha[..sha.len().min(12)]);
        let file = self.temp_dir.join(&rel);
        if let Ok(meta) = fs::metadata(&file) {
            let mut perms = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            fs::set_permissions(&file, perms).ok();
        }
        let file = self.write_temp(&rel, &content)?;
        if let Ok(meta) = fs::metadata(&file) {
            let mut perms = meta.permissions();
            perms.set_readonly(true);
            fs::set_permissions(&file, perms).ok();
        }
        self.open_document(&file)
    }

    // ---------------------------------------------------------------- generated documents

    /// Writes a generated document, remembers its rows for code actions, opens it.
    fn publish(&mut self, root: &Path, name: &str, doc: Doc) -> Result<(), String> {
        let path = self.write_temp(name, &doc.text())?;
        self.reports.insert(path_key(&path), (root.to_path_buf(), doc.rows));
        self.open_document(&path)
    }

    fn show_line_history(&mut self, t: &Target, line0: usize, end0: usize) -> Result<(), String> {
        let ctx = t.file()?.clone();
        let (start, end) = (line0 as u32 + 1, end0 as u32 + 1);
        let head_spec = format!("HEAD:{}", ctx.rel);
        let head = self
            .git
            .run_bytes(&ctx.root, ["show", head_spec.as_str()], None)
            .map_err(|_| "this file has no committed history yet")?;
        let head_lines = head.split(|&b| b == b'\n').count().saturating_sub(usize::from(head.ends_with(b"\n"))) as u32;
        // Line numbers come from the editor: with unsaved edits, diff HEAD against the buffer.
        let buffer = t.uri.as_deref().filter(|uri| self.is_unsaved(uri, &ctx.path)).and_then(|uri| self.docs.get(uri).cloned());
        let diff = match &buffer {
            Some(text) => {
                let dir = self.temp_dir.join("line-map");
                fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                let (a, b) = (dir.join("head"), dir.join("buffer"));
                fs::write(&a, &head).map_err(|e| e.to_string())?;
                fs::write(&b, text).map_err(|e| e.to_string())?;
                let d = self.git.diff_files(&ctx.root, &a, &b);
                fs::remove_file(&a).ok();
                fs::remove_file(&b).ok();
                d?
            }
            None => self
                .git
                .run(&ctx.root, ["diff", "-U0", "--no-color", "--no-ext-diff", "HEAD", "--", ctx.rel.as_str()], None)
                .unwrap_or_default(),
        };
        let (hs, he) = history::map_range_to_head(&diff, start, end).ok_or("these lines are not committed yet")?;
        let he = he.min(head_lines);
        if hs > he {
            return Err("these lines are not committed yet".into());
        }
        let max = self.settings.line_history.max_commits.max(1);
        let out = self.git.run(
            &ctx.root,
            [
                "log".to_string(),
                format!("-L{hs},{he}:{}", ctx.rel),
                "-n".into(),
                max.to_string(),
                LOG_FORMAT.into(),
                "--no-color".into(),
                "--no-ext-diff".into(),
            ],
            None,
        )?;
        let entries = history::parse_log(&out);
        let info = self.repo_info(&ctx.root);
        let doc = reports::line_history(
            &self.report_ctx(&ctx.root, &info),
            &reports::LineHistory {
                rel: &ctx.rel,
                lines: (start, end),
                head_lines: ((hs, he) != (start, end)).then_some((hs, he)),
                note: buffer.is_some().then_some("Line numbers include your unsaved edits."),
                entries: &entries,
                max_commits: max,
                max_diff_lines: self.settings.line_history.max_diff_lines,
            },
        );
        let name = format!("line-history-{}-L{start}-{end}.md", md::sanitize(&ctx.rel));
        self.publish(&ctx.root, &name, doc)
    }

    fn show_file_timeline(&mut self, t: &Target) -> Result<(), String> {
        let ctx = t.file()?.clone();
        let max = self.settings.file_timeline.max_commits.max(1);
        let max_s = max.to_string();
        let out = self.git.run(
            &ctx.root,
            [
                "log",
                "--follow",
                "-M",
                "--numstat",
                "-n",
                max_s.as_str(),
                LOG_FORMAT,
                "--",
                ctx.rel.as_str(),
            ],
            None,
        )?;
        let entries = history::parse_log(&out);
        let info = self.repo_info(&ctx.root);
        let doc = reports::file_timeline(&self.report_ctx(&ctx.root, &info), &ctx.rel, &entries, max);
        self.publish(&ctx.root, &format!("timeline-{}.md", md::sanitize(&ctx.rel)), doc)
    }

    fn show_branch_comparison(&mut self, root: &Path) -> Result<(), String> {
        let info = self.repo_info(root);
        let base = info
            .base_ref
            .clone()
            .ok_or("no default branch found to compare with (fetch the remote, or create `main`)")?;
        let head = info.branch.clone().unwrap_or_else(|| "HEAD".into());
        let g = self.git.clone();
        let range = format!("{base}...HEAD");
        let counts = g.value(root, ["rev-list", "--left-right", "--count", range.as_str()]).unwrap_or_default();
        let mut counts = counts.split_whitespace().map(|n| n.parse::<usize>().unwrap_or(0));
        let (behind, ahead) = (counts.next().unwrap_or(0), counts.next().unwrap_or(0));
        let max = self.settings.comparison.max_commits.max(1).to_string();
        let log = |range: &str| -> Vec<LogEntry> {
            g.run(root, ["log", "-n", max.as_str(), LOG_FORMAT, range], None)
                .map(|o| history::parse_log(&o))
                .unwrap_or_default()
        };
        let ahead_commits = log(&format!("{base}..HEAD"));
        let behind_commits = log(&format!("HEAD..{base}"));
        let merge_base = g.value(root, ["merge-base", base.as_str(), "HEAD"]);
        let merge_base_entry = merge_base.as_deref().and_then(|mb| {
            g.run(root, ["log", "-1", LOG_FORMAT, mb], None)
                .ok()
                .and_then(|o| history::parse_log(&o).into_iter().next())
        });
        let files = match &merge_base {
            Some(mb) => {
                let ns = g.run(root, ["diff", "--name-status", "-z", "-M", mb.as_str(), "HEAD"], None).unwrap_or_default();
                let num = g.run(root, ["diff", "--numstat", "-z", "-M", mb.as_str(), "HEAD"], None).unwrap_or_default();
                reports::changed_files(&ns, &num)
            }
            None => Vec::new(),
        };
        let mut remote_links = Vec::new();
        if let (Some((_, provider)), Some(branch), Some(default)) = (&info.provider, &info.branch, &info.default_branch) {
            if branch != default {
                if let Some(url) = provider.url(Resource::Compare { base: default, head: branch }) {
                    remote_links.push((format!("Open comparison on {}", provider.name), url));
                }
                if let Some(url) = provider.url(Resource::CreatePullRequest { base: default, head: branch }) {
                    remote_links.push((format!("Create pull request on {}", provider.name), url));
                }
            }
        }
        let doc = reports::branch_comparison(
            &self.report_ctx(root, &info),
            &reports::Comparison {
                head: &head,
                base: &base,
                ahead,
                behind,
                merge_base: merge_base_entry.as_ref(),
                ahead_commits: &ahead_commits,
                behind_commits: &behind_commits,
                files: &files,
                max_files: self.settings.comparison.max_files,
                remote_links,
            },
        );
        let name = format!("compare-{}-{}.md", md::sanitize(&head), md::sanitize(&base));
        self.publish(root, &name, doc)
    }

    /// Commits in the hotspot window, with `--numstat`; and whether the limit cut it short.
    fn recent_log(&self, root: &Path) -> Result<(Vec<LogEntry>, bool), String> {
        let h = &self.settings.hotspots;
        let max = h.max_commits.max(1);
        let out = self.git.run(
            root,
            [
                "log".to_string(),
                "--no-merges".into(),
                "-M".into(),
                "--numstat".into(),
                format!("--since={}", h.window),
                "-n".into(),
                max.to_string(),
                LOG_FORMAT.into(),
                "HEAD".into(),
            ],
            None,
        )?;
        let entries = history::parse_log(&out);
        let capped = entries.len() >= max;
        Ok((entries, capped))
    }

    fn show_hotspots(&mut self, root: &Path) -> Result<(), String> {
        let (entries, capped) = self.recent_log(root)?;
        let existing: HashSet<String> = self
            .git
            .run(root, ["ls-files", "-z"], None)?
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let (files, dirs) = reports::aggregate_hotspots(&entries, &existing, now_secs());
        let repo = repo_name(root);
        let info = self.repo_info(root);
        let doc = reports::hotspots(
            &self.report_ctx(root, &info),
            &reports::Hotspots {
                repo: &repo,
                window: &self.settings.hotspots.window,
                commits: entries.len(),
                capped,
                files: &files,
                dirs: &dirs,
                top: self.settings.hotspots.top.max(1),
            },
        );
        self.publish(root, &format!("hotspots-{}.md", md::sanitize(&repo)), doc)
    }

    fn show_contributors(&mut self, root: &Path) -> Result<(), String> {
        let shortlog = self.git.run(root, ["shortlog", "-sne", "--no-merges", "HEAD"], None)?;
        let (recent, _) = self.recent_log(root)?;
        let list = reports::contributors(&shortlog, &recent);
        let repo = repo_name(root);
        let info = self.repo_info(root);
        let doc = reports::contributors_doc(&self.report_ctx(root, &info), &repo, &self.settings.hotspots.window, &list);
        self.publish(root, &format!("contributors-{}.md", md::sanitize(&repo)), doc)
    }

    fn report_ctx<'a>(&'a self, root: &'a Path, info: &'a RepoInfo) -> reports::Ctx<'a> {
        reports::Ctx {
            root,
            provider: info.provider.as_ref().map(|(_, p)| p),
            autolinks: &info.autolinks,
            now: now_secs(),
            date_format: &self.settings.dates.format,
        }
    }

    /// Whether the open buffer differs from the file on disk (ignoring line endings).
    fn is_unsaved(&self, uri: &str, path: &Path) -> bool {
        match (self.docs.get(uri), fs::read(path).ok()) {
            (Some(text), Some(bytes)) => normalize_eol(text) != normalize_eol(&String::from_utf8_lossy(&bytes)),
            (Some(_), None) => true,
            (None, _) => false,
        }
    }

    fn remote_url(&mut self, root: &Path, resource: Resource) -> Result<String, String> {
        let info = self.repo_info(root);
        let (_, provider) = info
            .provider
            .as_ref()
            .ok_or("no remote with a supported host; add one to the `remotes` setting")?;
        provider
            .url(resource)
            .ok_or_else(|| format!("{} has no URL template for this link", provider.name))
    }

    fn write_temp(&self, name: &str, content: &str) -> Result<PathBuf, String> {
        let path = self.temp_dir.join(name);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        fs::write(&path, content).map_err(|e| e.to_string())?;
        Ok(path)
    }

    fn open_document(&mut self, path: &Path) -> Result<(), String> {
        let uri = Url::from_file_path(path).map_err(|_| format!("bad path {}", path.display()))?;
        self.send_request("window/showDocument", json!({ "uri": uri.as_str(), "takeFocus": true }));
        Ok(())
    }

    fn open_url(&mut self, url: &str) {
        self.send_request("window/showDocument", json!({ "uri": url, "external": true }));
    }

    fn copy(&mut self, text: &str, what: &str) {
        #[cfg(feature = "clipboard")]
        {
            if self.clipboard.is_none() {
                self.clipboard = arboard::Clipboard::new().ok();
            }
            if let Some(clipboard) = self.clipboard.as_mut() {
                match clipboard.set_text(text.to_string()) {
                    Ok(()) => {
                        self.show_message(3, &format!("ZedLens: copied {what}"));
                        return;
                    }
                    Err(e) => eprintln!("lens-lsp: clipboard failed: {e}"),
                }
            }
        }
        // No clipboard (e.g. SSH remote): show the text so it can be copied by hand.
        self.show_message(3, &format!("ZedLens {what}: {text}"));
    }
}

fn markdown_hover(md: &str) -> Value {
    json!({ "contents": { "kind": "markdown", "value": md } })
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn normalize_eol(s: &str) -> String {
    s.replace("\r\n", "\n")
}

fn to_eol(s: &str, crlf: bool) -> String {
    let lf = normalize_eol(s);
    if crlf {
        lf.replace('\n', "\r\n")
    } else {
        lf
    }
}

/// A code action that runs `command` with one argument.
fn action(title: &str, command: &str, arg: Value) -> Value {
    json!({ "title": title, "command": { "title": title, "command": command, "arguments": [arg] } })
}

fn is_patch_uri(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    lower.ends_with(".patch") || lower.ends_with(".diff")
}

/// Branch-friendly form of a title: lowercase ASCII words joined by `-`, at most 40 characters.
fn slug(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let mut out = out.trim_end_matches('-').to_string();
    if out.len() > 40 {
        out.truncate(40);
        if let Some(i) = out.rfind('-').filter(|&i| i > 20) {
            out.truncate(i);
        }
    }
    out
}

/// Replaces `${name}` in a branch template; empty parts leave no stray separators.
fn expand(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (name, value) in vars {
        out = out.replace(&format!("${{{name}}}"), value);
    }
    let mut cleaned = out.replace("//", "/").replace("-/", "/").replace("/-", "/");
    while cleaned.contains("--") {
        cleaned = cleaned.replace("--", "-");
    }
    cleaned.trim_matches(['-', '/']).to_string()
}

fn first_lines(s: &str, n: usize) -> String {
    s.lines().filter(|l| !l.trim().is_empty()).take(n).collect::<Vec<_>>().join(" ")
}

/// A code lens on `line` (Zed only renders lenses that carry a command).
fn lens(line: usize, title: &str, command: &str, arg: Value) -> Value {
    json!({
        "range": { "start": { "line": line, "character": 0 }, "end": { "line": line, "character": 0 } },
        "command": { "title": title, "command": command, "arguments": [arg] }
    })
}

/// "3 authors (Alice and others)" from `(author, lines)`, most lines first.
fn authors_title(authors: &[(String, usize)]) -> String {
    let top = authors.first().map(|(name, _)| name.as_str()).unwrap_or("?");
    match authors.len() {
        1 => format!("1 author ({top})"),
        2 => format!("2 authors ({top} and one other)"),
        n => format!("{n} authors ({top} and others)"),
    }
}

/// Comparable form of a path: canonical long form, `/` separators, and
/// case-insensitive on Windows.
fn path_key(path: &Path) -> String {
    let s = git::long_path(path).to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

fn repo_name(root: &Path) -> String {
    root.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repository".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn eol_helpers() {
        assert_eq!(to_eol("a\nb\r\nc", true), "a\r\nb\r\nc");
        assert_eq!(to_eol("a\r\nb", false), "a\nb");
    }

    #[test]
    fn lens_titles_and_keys() {
        assert_eq!(authors_title(&[("A".into(), 3)]), "1 author (A)");
        assert_eq!(authors_title(&[("A".into(), 3), ("B".into(), 1)]), "2 authors (A and one other)");
        assert_eq!(path_key(Path::new("/tmp/lens-lsp/x.md")), "/tmp/lens-lsp/x.md");
        if cfg!(windows) {
            assert_eq!(path_key(Path::new(r"C:\Temp\lens-lsp\X.md")), "c:/temp/lens-lsp/x.md");
        }
    }

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Sink {
        /// Messages the server sent, oldest first.
        fn messages(&self) -> Vec<Value> {
            let buf = self.0.lock().unwrap().clone();
            let mut r = io::Cursor::new(buf);
            std::iter::from_fn(|| rpc::read_message(&mut r).ok().flatten()).collect()
        }
    }

    /// Runs `git` in `dir` with a fixed identity and dates; panics on failure.
    fn git(dir: &Path, args: &[&str], date: &str) {
        let mut all = vec!["-c", "user.name=Test User", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"];
        all.extend_from_slice(args);
        let out = std::process::Command::new("git")
            .args(&all)
            .current_dir(dir)
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// End to end on a scratch repository: every generated document and
    /// revision command, the code actions on a generated document's rows, and
    /// document links.
    #[test]
    fn commands_on_a_real_repository() {
        if Git::default().run(Path::new("."), ["--version"], None).is_err() {
            return;
        }
        let base = std::env::temp_dir().join(format!("lens-lsp-server-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo = base.join("repo");
        fs::create_dir_all(repo.join("src")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"], "2026-01-01T10:00:00");
        git(&repo, &["remote", "add", "origin", "https://github.com/o/r.git"], "2026-01-01T10:00:00");
        let mut text: String = (1..=12).map(|i| format!("line {i}\n")).collect();
        fs::write(repo.join("src/old.rs"), &text).unwrap();
        git(&repo, &["add", "."], "2026-01-01T10:00:00");
        git(&repo, &["commit", "-q", "-m", "Add old.rs"], "2026-01-01T10:00:00");
        git(&repo, &["mv", "src/old.rs", "src/a.rs"], "2026-02-01T10:00:00");
        git(&repo, &["commit", "-q", "-m", "Rename to a.rs"], "2026-02-01T10:00:00");
        git(&repo, &["switch", "-q", "-c", "feature"], "2026-03-01T10:00:00");
        text = text.replace("line 3\n", "line three, see #7\n");
        fs::write(repo.join("src/a.rs"), &text).unwrap();
        git(&repo, &["commit", "-q", "-am", "Change line 3 (#7)"], "2026-03-01T10:00:00");

        let sink = Sink::default();
        let mut server = Server::new();
        server.out = Box::new(sink.clone());
        server.temp_dir = base.join("out");
        let uri = Url::from_file_path(repo.join("src/a.rs")).unwrap().to_string();
        let opened = |sink: &Sink| -> PathBuf {
            let msg = sink.messages().into_iter().rev().find(|m| m["method"] == "window/showDocument").unwrap();
            Url::parse(msg["params"]["uri"].as_str().unwrap()).unwrap().to_file_path().unwrap()
        };
        let run = |server: &mut Server, command: &str, arg: Value| {
            server.run_command(command, &arg).unwrap_or_else(|e| panic!("{command}: {e}"));
        };

        run(&mut server, CMD_LINE_HISTORY, json!({ "uri": uri, "line": 2, "endLine": 2 }));
        let doc_path = opened(&sink);
        let doc = fs::read_to_string(&doc_path).unwrap();
        // `-L` follows the rename but skips the pure-rename commit (it didn't change the line).
        assert!(doc.contains("**2 commits** changed these lines"), "{doc}");
        assert!(doc.contains("[\\#7](https://github.com/o/r/issues/7)"), "{doc}");
        assert!(doc.contains("as `src/old.rs`"), "{doc}");
        assert!(doc.contains("+line three, see #7"), "{doc}");

        // Rows of the generated document carry their own actions.
        let row = doc.lines().position(|l| l.contains("Change line 3")).unwrap();
        let doc_uri = Url::from_file_path(&doc_path).unwrap().to_string();
        let actions = server.code_actions(&json!({
            "textDocument": { "uri": doc_uri },
            "range": { "start": { "line": row, "character": 0 }, "end": { "line": row, "character": 0 } }
        }));
        let titles: Vec<&str> = actions.as_array().unwrap().iter().map(|a| a["title"].as_str().unwrap()).collect();
        assert!(titles.iter().any(|t| t.starts_with("ZedLens: Open File Before")), "{titles:?}");
        let links = server.document_links(&json!({ "textDocument": { "uri": doc_uri } }));
        assert!(links.as_array().unwrap().iter().any(|l| l["target"] == "https://github.com/o/r/issues/7"));

        let before = actions
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["title"].as_str().unwrap().starts_with("ZedLens: Open File Before"))
            .unwrap()["command"]["arguments"][0]
            .clone();
        run(&mut server, CMD_OPEN_PREVIOUS_REVISION, before);
        assert_eq!(fs::read_to_string(opened(&sink)).unwrap(), (1..=12).map(|i| format!("line {i}\n")).collect::<String>());

        run(&mut server, CMD_FILE_TIMELINE, json!({ "uri": uri }));
        let doc = fs::read_to_string(opened(&sink)).unwrap();
        assert!(doc.contains("**3 commits** · **1 author**"), "{doc}");

        run(&mut server, CMD_FILE_CHANGES, json!({ "uri": uri, "line": 2 }));
        let doc = fs::read_to_string(opened(&sink)).unwrap();
        assert!(doc.contains("-line 3") && doc.contains("+line three"), "{doc}");

        run(&mut server, CMD_BRANCH_COMPARISON, json!({ "uri": uri }));
        let doc = fs::read_to_string(opened(&sink)).unwrap();
        assert!(doc.contains("`feature` is **1 commit ahead** of and **0 behind** `main`"), "{doc}");
        assert!(doc.contains("| M | [src/a.rs]"), "{doc}");

        run(&mut server, CMD_DIFF_WITH_BASE, json!({ "uri": uri }));
        let doc = fs::read_to_string(opened(&sink)).unwrap();
        assert!(doc.contains("merge base with main") && doc.contains("+line three"), "{doc}");

        server.settings.hotspots.window = "10 years".into();
        run(&mut server, CMD_HOTSPOTS, json!({ "uri": uri }));
        let doc = fs::read_to_string(opened(&sink)).unwrap();
        assert!(doc.contains("| 1 | [src/a.rs]"), "{doc}");
        run(&mut server, CMD_CONTRIBUTORS, json!({ "uri": uri }));
        let doc = fs::read_to_string(opened(&sink)).unwrap();
        assert!(doc.contains("| 1 | Test User &lt;test@example.com&gt; | 3 | 100.0% |"), "{doc}");

        // Block lenses: the 12-line file is one block starting at line 0, so only file lenses.
        let lenses = server.code_lens(&json!({ "textDocument": { "uri": uri } }));
        assert_eq!(lenses.as_array().unwrap().len(), 2);

        // Answers the most recent confirmation prompt with `button`.
        let answer = |server: &mut Server, sink: &Sink, button: &str| {
            let prompt = sink.messages().into_iter().rev().find(|m| m["method"] == "window/showMessageRequest").unwrap();
            let titles: Vec<&str> = prompt["params"]["actions"].as_array().unwrap().iter().map(|a| a["title"].as_str().unwrap()).collect();
            assert!(titles.contains(&button) && titles.contains(&"Cancel"), "{titles:?}");
            server.handle_response(&prompt["id"], &json!({ "result": { "title": button } }));
        };
        let last_message = |sink: &Sink| -> String {
            let m = sink.messages().into_iter().rev().find(|m| m["method"] == "window/showMessage").unwrap();
            m["params"]["message"].as_str().unwrap().to_string()
        };

        // Patch from the feature commit, applied as a commit to a clone that lacks it.
        run(&mut server, CMD_PATCH_COMMIT, json!({ "uri": uri, "line": 2 }));
        let patch = opened(&sink);
        assert!(fs::read_to_string(&patch).unwrap().contains("Subject: [PATCH] Change line 3 (#7)"));
        let clone = base.join("clone");
        git(&base, &["clone", "-q", "-b", "main", repo.to_str().unwrap(), clone.to_str().unwrap()], "2026-04-01T10:00:00");
        git(&clone, &["config", "user.name", "Test User"], "2026-04-01T10:00:00");
        git(&clone, &["config", "user.email", "test@example.com"], "2026-04-01T10:00:00");
        let patch_uri = Url::from_file_path(&patch).unwrap().to_string();
        let titles: Vec<String> = server
            .code_actions(&json!({ "textDocument": { "uri": patch_uri }, "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } } }))
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["title"].as_str().unwrap().to_string())
            .collect();
        assert!(titles.contains(&"ZedLens: Apply Patch to repo".to_string()), "{titles:?}");
        run(&mut server, CMD_APPLY_PATCH, json!({ "root": clone.to_string_lossy(), "path": patch.to_string_lossy() }));
        answer(&mut server, &sink, "Apply as Commits");
        let log = Git::default().run(&clone, ["log", "-1", "--format=%s"], None).unwrap();
        assert_eq!(log.trim(), "Change line 3 (#7)", "{}", last_message(&sink));

        // Start Work creates a branch from the default branch after confirmation.
        run(&mut server, CMD_START_WORK, json!({ "root": clone.to_string_lossy(), "issue": { "id": "12", "title": "Fix: the Thing!" } }));
        answer(&mut server, &sink, "Create Branch");
        let head = Git::default().run(&clone, ["rev-parse", "--abbrev-ref", "HEAD"], None).unwrap();
        assert_eq!(head.trim(), "feature/12-fix-the-thing");
        assert!(last_message(&sink).contains("created and switched to feature/12-fix-the-thing"));

        // Repository groups: status document and a confirmed fetch.
        server.settings.repository_groups.insert(
            "team".into(),
            vec![repo.to_string_lossy().into(), clone.to_string_lossy().into(), base.join("missing").to_string_lossy().into()],
        );
        run(&mut server, CMD_GROUP_STATUS, json!({}));
        let doc_path = opened(&sink);
        let doc = fs::read_to_string(&doc_path).unwrap();
        assert!(doc.contains("## team (3 repositories)") && doc.contains("`feature/12-fix-the-thing`"), "{doc}");
        assert!(doc.contains("_not a git repository:"), "{doc}");
        let row = doc.lines().position(|l| l.contains("[clone]")).unwrap();
        let doc_uri = Url::from_file_path(&doc_path).unwrap().to_string();
        let actions = server.code_actions(&json!({
            "textDocument": { "uri": doc_uri },
            "range": { "start": { "line": row, "character": 0 }, "end": { "line": row, "character": 0 } }
        }));
        let fetch = actions.as_array().unwrap().iter().find(|a| a["title"] == "ZedLens: Fetch clone").unwrap()["command"]["arguments"][0].clone();
        run(&mut server, CMD_FETCH, fetch);
        answer(&mut server, &sink, "Fetch");
        assert_eq!(last_message(&sink), "ZedLens: fetched clone");

        // Line History maps line numbers from the unsaved buffer: two new lines on top
        // put the changed line (HEAD line 3) on buffer line 5.
        server.docs.insert(uri.clone(), format!("new a\nnew b\n{text}"));
        run(&mut server, CMD_LINE_HISTORY, json!({ "uri": uri, "line": 4, "endLine": 4 }));
        let doc = fs::read_to_string(opened(&sink)).unwrap();
        assert!(doc.contains("lines 3–3 in `HEAD`") && doc.contains("include your unsaved edits"), "{doc}");
        assert!(doc.contains("+line three, see #7"), "{doc}");
        let err = server.run_command(CMD_LINE_HISTORY, &json!({ "uri": uri, "line": 0, "endLine": 1 })).unwrap_err();
        assert!(err.contains("not committed yet"), "{err}");
        server.docs.remove(&uri);

        // Integrations are off by default.
        let err = server.run_command(CMD_LAUNCHPAD, &json!({ "uri": uri })).unwrap_err();
        assert!(err.contains("integrations are off"), "{err}");
        fs::remove_dir_all(&base).ok();
    }

    /// Patches keep non-UTF-8 text (here Latin-1) byte for byte.
    #[test]
    fn patches_keep_original_bytes() {
        if Git::default().run(Path::new("."), ["--version"], None).is_err() {
            return;
        }
        let base = std::env::temp_dir().join(format!("lens-lsp-patch-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo = base.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"], "2026-01-01T10:00:00");
        fs::write(repo.join("menu.txt"), b"caf\xe9\n").unwrap();
        git(&repo, &["add", "."], "2026-01-01T10:00:00");
        git(&repo, &["commit", "-q", "-m", "menu"], "2026-01-01T10:00:00");
        fs::write(repo.join("menu.txt"), b"caf\xe9 au lait\n").unwrap();

        let sink = Sink::default();
        let mut server = Server::new();
        server.out = Box::new(sink.clone());
        server.temp_dir = base.join("out");
        server.run_command(CMD_PATCH_WORKING, &json!({ "root": repo.to_string_lossy() })).unwrap();
        let msg = sink.messages().into_iter().rev().find(|m| m["method"] == "window/showDocument").unwrap();
        let patch = Url::parse(msg["params"]["uri"].as_str().unwrap()).unwrap().to_file_path().unwrap();
        let bytes = fs::read(&patch).unwrap();
        assert!(bytes.windows(13).any(|w| w == b"+caf\xe9 au lait"), "{}", String::from_utf8_lossy(&bytes));
        fs::remove_dir_all(&base).ok();
    }

    /// With an event loop, background work reports back as a job, between
    /// progress begin/end notifications.
    #[test]
    fn background_jobs_finish_on_the_main_loop() {
        let sink = Sink::default();
        let mut server = Server::new();
        server.out = Box::new(sink.clone());
        server.caps.work_done_progress = true;
        let (tx, rx) = mpsc::channel();
        server.jobs = Some(tx);
        server.background("ZedLens: test", || 41 + 1, |s, n| {
            s.show_message(3, &format!("got {n}"));
            Ok(())
        });
        let Ok(Event::Job(job)) = rx.recv_timeout(Duration::from_secs(10)) else {
            panic!("no job");
        };
        assert!(!sink.messages().iter().any(|m| m["method"] == "window/showMessage"));
        job(&mut server).unwrap();
        let methods: Vec<String> = sink.messages().iter().map(|m| m["method"].as_str().unwrap_or("").to_string()).collect();
        assert_eq!(methods, ["window/workDoneProgress/create", "$/progress", "$/progress", "window/showMessage"]);
        assert_eq!(sink.messages()[2]["params"]["value"]["kind"], "end");
    }

    #[test]
    fn branch_names() {
        assert_eq!(slug("Fix: the Thing!"), "fix-the-thing");
        assert_eq!(slug("Ünïcode only"), "n-code-only");
        assert_eq!(slug("a very long title that keeps going and going and going"), "a-very-long-title-that-keeps-going-and");
        assert_eq!(expand("${prefix}/${id}-${slug}", &[("prefix", "feature"), ("id", "12"), ("slug", "")]), "feature/12");
        assert_eq!(expand("${prefix}/${id}-${slug}", &[("prefix", ""), ("id", "AB1"), ("slug", "x")]), "AB1-x");
        assert!(is_patch_uri("file:///c:/x/A.PATCH") && !is_patch_uri("file:///x.rs"));
    }
}
