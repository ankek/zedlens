//! Host integrations: pull requests for a commit, issue / pull request / work
//! item titles, and the Launchpad data (your open pull requests and issues).
//!
//! Supported: GitHub (and Enterprise), GitLab (and self-managed), Azure DevOps,
//! Bitbucket Cloud, Bitbucket Server/Data Center, Gitea/Forgejo, Gitee. Gerrit,
//! Google Source and custom remotes have no integration.
//!
//! Endpoints follow each host's public REST API (GitHub also GraphQL for the
//! Launchpad). Every response goes through a `parse_*` function so the shapes
//! are unit-tested; the hosts not yet checked against a live server are listed
//! in the README's known limitations.

use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::DateTime;
use serde_json::{json, Value};

use crate::autolinks::RefKind;
use crate::http::{Auth, Http};
use crate::remotes::{enc_component, ProviderKind, RemoteProvider};
use crate::settings::{HostAuth, IntegrationSettings};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrState {
    #[default]
    Open,
    Merged,
    Closed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Checks {
    #[default]
    Unknown,
    Pending,
    Passing,
    Failing,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Review {
    #[default]
    Unknown,
    Required,
    Approved,
    ChangesRequested,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PullRequest {
    pub id: String,
    pub title: String,
    pub url: String,
    pub state: PrState,
    pub draft: bool,
    pub author: String,
    pub source: String,
    pub target: String,
    pub updated: Option<i64>,
    pub checks: Checks,
    pub review: Review,
    pub conflicts: bool,
    /// Relations to the current user (Launchpad only).
    pub mine: bool,
    pub review_requested: bool,
    pub assigned: bool,
    /// What to fetch from the remote to check the pull request out.
    pub fetch_ref: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reference {
    pub kind: Option<RefKind>,
    pub id: String,
    pub title: String,
    pub url: String,
    pub state: String,
    pub updated: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct Launchpad {
    pub prs: Vec<PullRequest>,
    pub issues: Vec<Reference>,
}

/// One repository on one host, ready to call.
#[derive(Clone)]
pub struct Api {
    pub kind: ProviderKind,
    /// Display name, e.g. "GitHub".
    pub name: String,
    /// Web URL of the repository.
    web: String,
    /// REST base of the repository.
    api: String,
    /// Host-level REST root (GitHub GraphQL URL, Azure collection, ...).
    root: String,
    path: String,
    auth: Option<Auth>,
    http: Http,
    /// Where the token came from, so a rejected token can be dropped.
    tokens: TokenCache,
    token_key: String,
}

pub fn supports(kind: ProviderKind) -> bool {
    !matches!(kind, ProviderKind::Gerrit | ProviderKind::GoogleSource | ProviderKind::Custom)
}

impl Api {
    /// `trusted_domains`: servers the user configured (e.g. in `remotes`), which
    /// may receive env-var tokens besides each host's public site.
    pub fn new(
        p: &RemoteProvider,
        settings: &IntegrationSettings,
        http: Http,
        tokens: &TokenCache,
        trusted_domains: &[String],
    ) -> Result<Api, String> {
        if !supports(p.kind) {
            return Err(format!("{} has no integration", p.name));
        }
        let proto = &p.protocol;
        let domain = &p.domain;
        let (api, root) = match p.kind {
            ProviderKind::GitHub if domain == "github.com" => {
                (format!("https://api.github.com/repos/{}", p.path), "https://api.github.com".to_string())
            }
            ProviderKind::GitHub => (
                format!("{proto}://{domain}/api/v3/repos/{}", p.path),
                format!("{proto}://{domain}/api"),
            ),
            ProviderKind::GitLab => (
                format!("{proto}://{domain}/api/v4/projects/{}", enc_component(&p.path)),
                format!("{proto}://{domain}/api/v4"),
            ),
            ProviderKind::AzureDevOps => {
                let (collection, project, repo) = azure_parts(proto, domain, &p.path)
                    .ok_or_else(|| format!("cannot read the Azure DevOps project from {}", p.base_url()))?;
                (
                    format!("{collection}/{project}/_apis/git/repositories/{repo}"),
                    format!("{collection}\n{project}"),
                )
            }
            ProviderKind::Bitbucket => (
                format!("https://api.bitbucket.org/2.0/repositories/{}", p.path),
                "https://api.bitbucket.org/2.0".to_string(),
            ),
            ProviderKind::BitbucketServer => {
                let (context, repo) = bitbucket_server_parts(&p.path)
                    .ok_or_else(|| format!("cannot read the Bitbucket project from {}", p.base_url()))?;
                let root = format!("{proto}://{domain}/{context}rest/api/1.0");
                (format!("{root}/{repo}"), root)
            }
            ProviderKind::Gitea => (
                format!("{proto}://{domain}/api/v1/repos/{}", p.path),
                format!("{proto}://{domain}/api/v1"),
            ),
            ProviderKind::Gitee => (
                format!("{proto}://{domain}/api/v5/repos/{}", p.path),
                format!("{proto}://{domain}/api/v5"),
            ),
            _ => unreachable!("checked by supports()"),
        };
        let auth = resolve_auth(p.kind, domain, settings, trusted_domains, tokens);
        Ok(Api {
            kind: p.kind,
            name: p.name.clone(),
            web: p.base_url(),
            api,
            root,
            path: p.path.clone(),
            auth,
            http,
            tokens: tokens.clone(),
            token_key: format!("{:?}:{domain}", p.kind),
        })
    }

    /// Web URL of the repository (also a cache-key prefix).
    pub fn web_url(&self) -> &str {
        &self.web
    }

    /// Public github.com data can be read without a token; everything else needs one.
    fn require_auth(&self) -> Result<Option<&Auth>, String> {
        match (&self.auth, self.kind) {
            (Some(a), _) => Ok(Some(a)),
            (None, ProviderKind::GitHub) if self.api.starts_with("https://api.github.com/") => Ok(None),
            (None, _) => Err(no_token_message(self.kind, &self.name)),
        }
    }

    fn get(&self, url: &str) -> Result<Value, String> {
        let auth = self.require_auth()?;
        self.http.get(url, auth).map_err(|e| self.on_error(e, auth.is_some()))
    }

    fn post(&self, url: &str, body: &Value) -> Result<Value, String> {
        let auth = self.require_auth()?;
        self.http.post(url, auth, body).map_err(|e| self.on_error(e, auth.is_some()))
    }

    /// Drops a rejected token (so an expired CLI token is fetched again) and
    /// explains 404s that are really missing credentials.
    fn on_error(&self, e: String, had_token: bool) -> String {
        if had_token && e.contains("HTTP 401") {
            if let Ok(mut c) = self.tokens.lock() {
                c.remove(&self.token_key);
            }
        }
        if !had_token && e.contains("HTTP 404") {
            format!("{e} (a private repository needs a token: {})", no_token_message(self.kind, &self.name))
        } else {
            e
        }
    }

    /// Pull requests that contain (or merged) `sha`.
    pub fn prs_for_commit(&self, sha: &str) -> Result<Vec<PullRequest>, String> {
        let list = |v: Value, f: &dyn Fn(&Value) -> PullRequest| -> Vec<PullRequest> {
            items(&v).iter().map(f).collect()
        };
        Ok(match self.kind {
            ProviderKind::GitHub => list(self.get(&format!("{}/commits/{sha}/pulls", self.api))?, &parse_github_pr),
            ProviderKind::GitLab => list(
                self.get(&format!("{}/repository/commits/{sha}/merge_requests", self.api))?,
                &parse_gitlab_mr,
            ),
            ProviderKind::AzureDevOps => {
                let body = json!({ "queries": [{ "type": "commit", "items": [sha] }] });
                let v = self.post(&format!("{}/pullrequestquery?api-version=7.1", self.api), &body)?;
                let found = v["results"][0][sha].clone();
                list(found, &|pr| parse_azure_pr(pr, &self.web, None))
            }
            ProviderKind::Bitbucket => {
                list(self.get(&format!("{}/commit/{sha}/pullrequests", self.api))?, &parse_bitbucket_pr)
            }
            ProviderKind::BitbucketServer => list(
                self.get(&format!("{}/commits/{sha}/pull-requests", self.api))?,
                &parse_bitbucket_server_pr,
            ),
            // Gitea returns the pull request that merged the commit (404 when none).
            ProviderKind::Gitea => match self.get(&format!("{}/commits/{sha}/pull", self.api)) {
                Ok(v) if v.is_object() => vec![parse_gitea_pr(&v)],
                Ok(_) => vec![],
                Err(e) if e.contains("HTTP 404") => vec![],
                Err(e) => return Err(e),
            },
            // Gitee has no commit → pull request endpoint.
            _ => vec![],
        })
    }

    /// Title and state of an issue, pull request or work item.
    pub fn reference(&self, kind: RefKind, id: &str) -> Result<Reference, String> {
        let id_enc = enc_component(id);
        let (v, is_pr) = match (self.kind, kind) {
            (ProviderKind::GitHub | ProviderKind::Gitea, _) => (self.get(&format!("{}/issues/{id_enc}", self.api))?, false),
            (ProviderKind::GitLab, RefKind::PullRequest) => (self.get(&format!("{}/merge_requests/{id_enc}", self.api))?, true),
            (ProviderKind::GitLab, _) => (self.get(&format!("{}/issues/{id_enc}", self.api))?, false),
            (ProviderKind::AzureDevOps, RefKind::PullRequest) => {
                let v = self.get(&format!("{}/pullrequests/{id_enc}?api-version=7.1", self.api))?;
                let pr = parse_azure_pr(&v, &self.web, None);
                return Ok(pr_reference(&pr));
            }
            (ProviderKind::AzureDevOps, _) => {
                let (collection, project) = self.root.split_once('\n').unwrap_or((&self.root, ""));
                let v = self.get(&format!("{collection}/{project}/_apis/wit/workitems/{id_enc}?api-version=7.1"))?;
                return Ok(parse_azure_work_item(&v, collection, project));
            }
            (ProviderKind::Bitbucket, RefKind::PullRequest) => {
                return Ok(pr_reference(&parse_bitbucket_pr(&self.get(&format!("{}/pullrequests/{id_enc}", self.api))?)))
            }
            (ProviderKind::Bitbucket, _) => (self.get(&format!("{}/issues/{id_enc}", self.api))?, false),
            (ProviderKind::BitbucketServer, _) => {
                let v = self.get(&format!("{}/pull-requests/{id_enc}", self.api))?;
                return Ok(pr_reference(&parse_bitbucket_server_pr(&v)));
            }
            (ProviderKind::Gitee, RefKind::PullRequest) => {
                return Ok(pr_reference(&parse_gitee_pr(&self.get(&format!("{}/pulls/{id_enc}", self.api))?)))
            }
            (ProviderKind::Gitee, _) => {
                let owner = self.path.split('/').next().unwrap_or_default();
                (self.get(&format!("{}/repos/{owner}/issues/{id_enc}", self.root))?, false)
            }
            _ => return Err(format!("{} has no integration", self.name)),
        };
        Ok(parse_issue(&v, kind, is_pr))
    }

    /// Your open pull requests (authored, review requested, assigned) and
    /// your open issues in this repository.
    pub fn launchpad(&self) -> Result<Launchpad, String> {
        if self.auth.is_none() {
            return Err(no_token_message(self.kind, &self.name));
        }
        match self.kind {
            ProviderKind::GitHub => self.github_launchpad(),
            ProviderKind::GitLab => {
                let me = str_at(&self.get(&format!("{}/user", self.root))?, "username").to_string();
                let mrs = |filter: &str| -> Result<Vec<PullRequest>, String> {
                    let url = format!("{}/merge_requests?state=opened&per_page=50&{filter}={}", self.api, enc_component(&me));
                    Ok(items(&self.get(&url)?).iter().map(parse_gitlab_mr).collect())
                };
                let mut prs = Vec::new();
                merge_into(&mut prs, mrs("author_username")?, |p| p.mine = true);
                merge_into(&mut prs, mrs("reviewer_username")?, |p| p.review_requested = true);
                merge_into(&mut prs, mrs("assignee_username")?, |p| p.assigned = true);
                let url = format!("{}/issues?state=opened&per_page=50&assignee_username={}", self.api, enc_component(&me));
                let issues = items(&self.get(&url)?).iter().map(|v| parse_issue(v, RefKind::Issue, false)).collect();
                Ok(Launchpad { prs, issues })
            }
            ProviderKind::AzureDevOps => {
                let (collection, project) = self.root.split_once('\n').unwrap_or((&self.root, ""));
                let me = str_at(&self.get(&format!("{collection}/_apis/connectionData"))?, "authenticatedUser.id").to_string();
                let prs_by = |criteria: &str| -> Result<Vec<PullRequest>, String> {
                    let url = format!(
                        "{}/pullrequests?searchCriteria.status=active&searchCriteria.{criteria}={me}&$top=50&api-version=7.1",
                        self.api
                    );
                    Ok(items(&self.get(&url)?).iter().map(|v| parse_azure_pr(v, &self.web, Some(&me))).collect())
                };
                let mut prs = Vec::new();
                merge_into(&mut prs, prs_by("creatorId")?, |p| p.mine = true);
                merge_into(&mut prs, prs_by("reviewerId")?, |_| {});
                let wiql = json!({ "query": "SELECT [System.Id] FROM WorkItems WHERE [System.AssignedTo] = @Me AND [System.TeamProject] = @project AND [System.State] NOT IN ('Closed', 'Done', 'Removed', 'Resolved', 'Completed') ORDER BY [System.ChangedDate] DESC" });
                let found = self.post(&format!("{collection}/{project}/_apis/wit/wiql?$top=50&api-version=7.1"), &wiql)?;
                let ids: Vec<String> = found["workItems"]
                    .as_array()
                    .map(|a| a.iter().take(50).map(|w| id_at(w, "id")).collect())
                    .unwrap_or_default();
                let issues = if ids.is_empty() {
                    Vec::new()
                } else {
                    let url = format!(
                        "{collection}/{project}/_apis/wit/workitems?ids={}&fields=System.Title,System.State,System.ChangedDate&api-version=7.1",
                        ids.join(",")
                    );
                    items(&self.get(&url)?).iter().map(|v| parse_azure_work_item(v, collection, project)).collect()
                };
                Ok(Launchpad { prs, issues })
            }
            ProviderKind::Bitbucket => {
                let uuid = str_at(&self.get(&format!("{}/user", self.root))?, "uuid").to_string();
                let query = |q: String| -> Result<Vec<PullRequest>, String> {
                    let url = format!(
                        "{}/pullrequests?state=OPEN&pagelen=50&fields=%2Bvalues.participants&q={}",
                        self.api,
                        enc_component(&q)
                    );
                    Ok(items(&self.get(&url)?).iter().map(|v| parse_bitbucket_pr_for(v, &uuid)).collect())
                };
                let mut prs = Vec::new();
                merge_into(&mut prs, query(format!("author.uuid=\"{uuid}\""))?, |p| p.mine = true);
                merge_into(&mut prs, query(format!("reviewers.uuid=\"{uuid}\""))?, |_| {});
                // The issue tracker is optional per repository.
                let q = format!("assignee.uuid=\"{uuid}\" AND (state=\"new\" OR state=\"open\")");
                let issues = match self.get(&format!("{}/issues?pagelen=50&q={}", self.api, enc_component(&q))) {
                    Ok(v) => items(&v).iter().map(|v| parse_issue(v, RefKind::Issue, false)).collect(),
                    Err(e) if e.contains("HTTP 404") => Vec::new(),
                    Err(e) => return Err(e),
                };
                Ok(Launchpad { prs, issues })
            }
            ProviderKind::BitbucketServer => {
                let in_repo = |v: &Value| {
                    // Clone URLs often carry the project key in lower case; the API returns it upper case.
                    let r = &v["toRef"]["repository"];
                    let key = str_at(r, "project.key");
                    let slug = str_at(r, "slug");
                    self.api.to_lowercase().ends_with(&format!("/projects/{key}/repos/{slug}").to_lowercase())
                };
                let dashboard = |role: &str, extra: &str| -> Result<Vec<PullRequest>, String> {
                    let url = format!("{}/dashboard/pull-requests?state=OPEN&role={role}&limit=50{extra}", self.root);
                    Ok(items(&self.get(&url)?).iter().filter(|v| in_repo(v)).map(parse_bitbucket_server_pr).collect())
                };
                let mut prs = Vec::new();
                merge_into(&mut prs, dashboard("AUTHOR", "")?, |p| p.mine = true);
                merge_into(&mut prs, dashboard("REVIEWER", "&participantStatus=UNAPPROVED")?, |p| p.review_requested = true);
                Ok(Launchpad { prs, issues: Vec::new() })
            }
            ProviderKind::Gitea | ProviderKind::Gitee => {
                let me = str_at(&self.get(&format!("{}/user", self.root))?, "login").to_string();
                let (pulls_url, issues_url) = if self.kind == ProviderKind::Gitea {
                    (
                        format!("{}/pulls?state=open&limit=50", self.api),
                        format!("{}/issues?state=open&type=issues&assigned_by={}&limit=50", self.api, enc_component(&me)),
                    )
                } else {
                    (
                        format!("{}/pulls?state=open&per_page=50", self.api),
                        format!("{}/issues?state=open&assignee={}&per_page=50", self.api, enc_component(&me)),
                    )
                };
                let parse = if self.kind == ProviderKind::Gitea { parse_gitea_pr } else { parse_gitee_pr };
                let mut prs = Vec::new();
                for v in items(&self.get(&pulls_url)?) {
                    let mut pr = parse(v);
                    let has = |key: &str| {
                        v[key].as_array().is_some_and(|a| a.iter().any(|u| str_at(u, "login") == me))
                    };
                    pr.mine = str_at(v, "user.login") == me;
                    pr.review_requested = !pr.mine && has(if self.kind == ProviderKind::Gitea { "requested_reviewers" } else { "assignees" });
                    pr.assigned = !pr.mine && has(if self.kind == ProviderKind::Gitea { "assignees" } else { "testers" });
                    if pr.mine || pr.review_requested || pr.assigned {
                        prs.push(pr);
                    }
                }
                let issues = items(&self.get(&issues_url)?).iter().map(|v| parse_issue(v, RefKind::Issue, false)).collect();
                Ok(Launchpad { prs, issues })
            }
            _ => Err(format!("{} has no integration", self.name)),
        }
    }

    fn github_launchpad(&self) -> Result<Launchpad, String> {
        let repo = format!("repo:{}", self.path);
        let graphql = if self.root == "https://api.github.com" {
            "https://api.github.com/graphql".to_string()
        } else {
            format!("{}/graphql", self.root)
        };
        let query = r#"query($authored: String!, $review: String!, $assigned: String!, $issues: String!) {
  authored: search(query: $authored, type: ISSUE, first: 50) { nodes { ...pr } }
  review: search(query: $review, type: ISSUE, first: 50) { nodes { ...pr } }
  assigned: search(query: $assigned, type: ISSUE, first: 50) { nodes { ...pr } }
  issues: search(query: $issues, type: ISSUE, first: 50) { nodes { ... on Issue { number title url state updatedAt } } }
}
fragment pr on PullRequest {
  number title url state isDraft updatedAt mergeable reviewDecision headRefName baseRefName
  author { login }
  commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }
}"#;
        let body = json!({
            "query": query,
            "variables": {
                "authored": format!("is:pr is:open author:@me {repo}"),
                "review": format!("is:pr is:open review-requested:@me {repo}"),
                "assigned": format!("is:pr is:open assignee:@me {repo}"),
                "issues": format!("is:issue is:open assignee:@me {repo}"),
            }
        });
        let v = self.post(&graphql, &body)?;
        parse_github_launchpad(&v)
    }

    /// Uploads a patch as a secret GitHub gist or a private GitLab snippet;
    /// returns its web URL.
    pub fn share_patch(&self, name: &str, description: &str, content: &str) -> Result<String, String> {
        if self.auth.is_none() {
            return Err(no_token_message(self.kind, &self.name));
        }
        match self.kind {
            ProviderKind::GitHub => {
                let gists = if self.root == "https://api.github.com" {
                    "https://api.github.com/gists".to_string()
                } else {
                    format!("{}/v3/gists", self.root)
                };
                let body = json!({ "description": description, "public": false, "files": { name: { "content": content } } });
                let v = self.post(&gists, &body)?;
                Ok(str_at(&v, "html_url").to_string())
            }
            ProviderKind::GitLab => {
                let body = json!({
                    "title": description,
                    "visibility": "private",
                    "files": [{ "file_path": name, "content": content }]
                });
                let v = self.post(&format!("{}/snippets", self.root), &body)?;
                Ok(str_at(&v, "web_url").to_string())
            }
            _ => Err(format!("sharing patches is supported on GitHub and GitLab, not {}", self.name)),
        }
    }

    pub fn can_share(&self) -> bool {
        matches!(self.kind, ProviderKind::GitHub | ProviderKind::GitLab) && self.auth.is_some()
    }
}

fn no_token_message(kind: ProviderKind, name: &str) -> String {
    let hint = match kind {
        ProviderKind::GitHub => "set GITHUB_TOKEN (github.com) or GH_ENTERPRISE_TOKEN (GitHub Enterprise), or sign in with `gh auth login`",
        ProviderKind::GitLab => "set GITLAB_TOKEN or sign in with `glab auth login`",
        ProviderKind::AzureDevOps => "set AZURE_DEVOPS_EXT_PAT or sign in with `az login`",
        ProviderKind::Bitbucket => "set BITBUCKET_TOKEN (an access token, or `user:app-password`)",
        ProviderKind::BitbucketServer => "set BITBUCKET_SERVER_TOKEN (an HTTP access token)",
        ProviderKind::Gitea => "set GITEA_TOKEN (your server) or CODEBERG_TOKEN (codeberg.org)",
        ProviderKind::Gitee => "set GITEE_TOKEN",
        _ => "",
    };
    let hint = if hint.is_empty() { String::new() } else { format!("{hint}; ") };
    format!(
        "no {name} token: {hint}a self-hosted server must also be listed in `integrations.<host>.domains` (or `remotes`) before it gets a token; then restart the language server"
    )
}

// ------------------------------------------------------------------ tokens

/// Cached tokens by `kind:domain`: the token (`None` = nothing found), when it
/// was looked up, and whether it came from a CLI (those expire).
pub type TokenCache = Arc<Mutex<HashMap<String, (Option<Auth>, Instant, bool)>>>;

/// CLI tokens (`az`, `glab` OAuth) are short-lived; look them up again after this.
const CLI_TOKEN_TTL: Duration = Duration::from_secs(30 * 60);

/// The public site of each host. Default env-var tokens are only ever sent there.
fn is_public_host(kind: ProviderKind, domain: &str) -> bool {
    match kind {
        ProviderKind::GitHub => domain == "github.com",
        ProviderKind::GitLab => domain == "gitlab.com",
        ProviderKind::AzureDevOps => domain == "dev.azure.com" || domain.ends_with(".visualstudio.com"),
        ProviderKind::Bitbucket => domain == "bitbucket.org",
        ProviderKind::Gitea => domain == "codeberg.org",
        ProviderKind::Gitee => domain == "gitee.com",
        _ => false,
    }
}

fn host_auth(kind: ProviderKind, s: &IntegrationSettings) -> &HostAuth {
    match kind {
        ProviderKind::GitHub => &s.github,
        ProviderKind::GitLab => &s.gitlab,
        ProviderKind::AzureDevOps => &s.azure_dev_ops,
        ProviderKind::Bitbucket => &s.bitbucket,
        ProviderKind::BitbucketServer => &s.bitbucket_server,
        ProviderKind::Gitea => &s.gitea,
        _ => &s.gitee,
    }
}

/// Env vars tried when `tokenEnv` isn't set. `public` is the host's public
/// site; otherwise the caller has checked that the user listed the server.
fn default_envs(kind: ProviderKind, public: bool) -> &'static [&'static str] {
    match (kind, public) {
        (ProviderKind::GitHub, true) => &["GITHUB_TOKEN", "GH_TOKEN"],
        // The same names `gh` uses for GitHub Enterprise.
        (ProviderKind::GitHub, false) => &["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"],
        (ProviderKind::GitLab, _) => &["GITLAB_TOKEN"],
        (ProviderKind::AzureDevOps, _) => &["AZURE_DEVOPS_EXT_PAT", "AZURE_DEVOPS_PAT"],
        (ProviderKind::Bitbucket, true) => &["BITBUCKET_TOKEN"],
        (ProviderKind::BitbucketServer, false) => &["BITBUCKET_SERVER_TOKEN"],
        // A self-hosted server's token never goes to codeberg.org, and vice versa.
        (ProviderKind::Gitea, true) => &["CODEBERG_TOKEN"],
        (ProviderKind::Gitea, false) => &["GITEA_TOKEN", "FORGEJO_TOKEN"],
        (ProviderKind::Gitee, _) => &["GITEE_TOKEN"],
        _ => &[],
    }
}

/// Finds a token for `domain`. An env-var token is only used for the host's
/// public site, or for a server the user listed (`integrations.<host>.domains`
/// or a `remotes` entry): a remote whose name merely looks like a known host
/// never receives it. `gh` and `glab` tokens are per host by construction.
fn resolve_auth(
    kind: ProviderKind,
    domain: &str,
    s: &IntegrationSettings,
    trusted_domains: &[String],
    cache: &TokenCache,
) -> Option<Auth> {
    let key = format!("{kind:?}:{domain}");
    if let Some((found, at, from_cli)) = cache.lock().ok()?.get(&key) {
        if !*from_cli || at.elapsed() < CLI_TOKEN_TTL {
            return found.clone();
        }
    }
    let cfg = host_auth(kind, s);
    let public = is_public_host(kind, domain);
    let listed = cfg.domains.iter().chain(trusted_domains).any(|d| d.eq_ignore_ascii_case(domain));
    let trusted = public || listed;
    let from_env = match &cfg.token_env {
        Some(name) if trusted => std::env::var(name).ok(),
        Some(_) => None,
        None if trusted => default_envs(kind, public).iter().find_map(|n| std::env::var(n).ok()),
        None => None,
    }
    .map(|t| t.trim().to_string())
    .filter(|t| !t.is_empty());
    let default_cli = matches!(kind, ProviderKind::GitHub | ProviderKind::GitLab | ProviderKind::AzureDevOps);
    let (auth, from_cli) = match from_env {
        Some(t) => (Some(env_auth(kind, t)), false),
        // `az` tokens are not per host, so only for Azure DevOps' own domains.
        None if cfg.use_cli.unwrap_or(default_cli) && (kind != ProviderKind::AzureDevOps || public) => {
            (cli_token(kind, domain), true)
        }
        None => (None, false),
    };
    if let Ok(mut c) = cache.lock() {
        c.insert(key, (auth.clone(), Instant::now(), from_cli));
    }
    auth
}

fn env_auth(kind: ProviderKind, token: String) -> Auth {
    match kind {
        ProviderKind::AzureDevOps => Auth::Basic(String::new(), token),
        ProviderKind::Bitbucket => match token.split_once(':') {
            Some((user, pass)) => Auth::Basic(user.to_string(), pass.to_string()),
            None => Auth::Bearer(token),
        },
        ProviderKind::Gitea => Auth::Token(token),
        ProviderKind::Gitee => Auth::Query("access_token", token),
        _ => Auth::Bearer(token),
    }
}

/// Azure DevOps' resource id for Microsoft Entra tokens.
const AZURE_DEVOPS_RESOURCE: &str = "499b84ac-1321-427f-aa17-267ca6975798";

fn cli_token(kind: ProviderKind, domain: &str) -> Option<Auth> {
    let token = match kind {
        ProviderKind::GitHub => run_cli("gh", &["auth", "token", "--hostname", domain]),
        ProviderKind::GitLab => run_cli("glab", &["config", "get", "token", "--host", domain]),
        ProviderKind::AzureDevOps => run_cli(
            "az",
            &["account", "get-access-token", "--resource", AZURE_DEVOPS_RESOURCE, "--query", "accessToken", "--output", "tsv"],
        ),
        _ => None,
    }?;
    Some(Auth::Bearer(token))
}

/// Runs a host CLI without a shell and returns its trimmed stdout on success.
fn run_cli(program: &str, args: &[&str]) -> Option<String> {
    let candidates: Vec<String> = if cfg!(windows) {
        vec![format!("{program}.exe"), format!("{program}.cmd")]
    } else {
        vec![program.to_string()]
    };
    for candidate in candidates {
        let mut cmd = Command::new(&candidate);
        cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let Ok(out) = cmd.output() else {
            continue;
        };
        let token = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return (out.status.success() && !token.is_empty() && !token.contains(char::is_whitespace)).then_some(token);
    }
    None
}

// ------------------------------------------------------------------ cache

#[derive(Clone, Debug)]
pub enum Cached {
    Prs(Vec<PullRequest>),
    Reference(Reference),
}

enum Slot {
    Pending,
    Ready(Instant, Result<Cached, String>),
}

/// Background lookups with a short-lived cache, so a hover can wait a little
/// for a result and otherwise show it on the next hover.
#[derive(Clone, Default)]
pub struct Lookups {
    slots: Arc<Mutex<HashMap<String, Slot>>>,
}

const OK_TTL: Duration = Duration::from_secs(15 * 60);
const ERR_TTL: Duration = Duration::from_secs(2 * 60);

impl Lookups {
    /// The cached result for `key`, or `None` after starting `job` in the
    /// background (unless it is already running).
    pub fn get_or_start(
        &self,
        key: &str,
        job: impl FnOnce() -> Result<Cached, String> + Send + 'static,
    ) -> Option<Result<Cached, String>> {
        let mut slots = self.slots.lock().ok()?;
        match slots.get(key) {
            Some(Slot::Ready(at, r)) => {
                let ttl = if r.is_ok() { OK_TTL } else { ERR_TTL };
                if at.elapsed() < ttl {
                    return Some(r.clone());
                }
            }
            Some(Slot::Pending) => return None,
            None => {}
        }
        slots.insert(key.to_string(), Slot::Pending);
        drop(slots);
        let slots = self.slots.clone();
        let key = key.to_string();
        std::thread::spawn(move || {
            let result = job();
            if let Err(e) = &result {
                eprintln!("lens-lsp: integration lookup failed: {e}");
            }
            if let Ok(mut s) = slots.lock() {
                if s.len() > 2000 {
                    s.retain(|_, v| matches!(v, Slot::Pending));
                }
                s.insert(key, Slot::Ready(Instant::now(), result));
            }
        });
        None
    }

    /// The cached result for `key`, without starting anything.
    pub fn peek(&self, key: &str) -> Option<Result<Cached, String>> {
        match self.slots.lock().ok()?.get(key)? {
            Slot::Ready(_, r) => Some(r.clone()),
            Slot::Pending => None,
        }
    }

    /// Polls `keys` until all are ready or `deadline` passes.
    pub fn wait(&self, keys: &[String], deadline: Instant) {
        while Instant::now() < deadline {
            let pending = self
                .slots
                .lock()
                .map(|s| keys.iter().any(|k| matches!(s.get(k), Some(Slot::Pending))))
                .unwrap_or(false);
            if !pending {
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    pub fn clear(&self) {
        if let Ok(mut s) = self.slots.lock() {
            s.retain(|_, v| matches!(v, Slot::Pending));
        }
    }
}

// ------------------------------------------------------------------ JSON helpers

/// String at a dotted path ("" when missing or not a string).
fn str_at<'a>(v: &'a Value, path: &str) -> &'a str {
    path.split('.').fold(v, |v, k| &v[k]).as_str().unwrap_or("")
}

/// Number or string at a dotted path, as a string.
fn id_at(v: &Value, path: &str) -> String {
    let x = path.split('.').fold(v, |v, k| &v[k]);
    match x {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

fn bool_at(v: &Value, path: &str) -> bool {
    path.split('.').fold(v, |v, k| &v[k]).as_bool().unwrap_or(false)
}

fn time_at(v: &Value, path: &str) -> Option<i64> {
    let x = path.split('.').fold(v, |v, k| &v[k]);
    match x {
        Value::String(s) => DateTime::parse_from_rfc3339(s).ok().map(|d| d.timestamp()),
        // Bitbucket Server: epoch milliseconds.
        Value::Number(n) => n.as_i64().map(|ms| ms / 1000),
        _ => None,
    }
}

/// The list in a response: the array itself, or `values` / `value`.
fn items(v: &Value) -> &[Value] {
    v.as_array()
        .or_else(|| v["values"].as_array())
        .or_else(|| v["value"].as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn strip_heads(r: &str) -> String {
    r.strip_prefix("refs/heads/").unwrap_or(r).to_string()
}

/// Adds `more` to `list`, merging duplicates (same id) and applying `mark`.
fn merge_into(list: &mut Vec<PullRequest>, more: Vec<PullRequest>, mark: impl Fn(&mut PullRequest)) {
    for mut pr in more {
        match list.iter_mut().find(|p| p.id == pr.id) {
            Some(existing) => mark(existing),
            None => {
                mark(&mut pr);
                list.push(pr);
            }
        }
    }
}

fn pr_reference(pr: &PullRequest) -> Reference {
    Reference {
        kind: Some(RefKind::PullRequest),
        id: pr.id.clone(),
        title: pr.title.clone(),
        url: pr.url.clone(),
        state: match (pr.state, pr.draft) {
            (PrState::Merged, _) => "merged".into(),
            (PrState::Closed, _) => "closed".into(),
            (PrState::Open, true) => "draft".into(),
            (PrState::Open, false) => "open".into(),
        },
        updated: pr.updated,
    }
}

// ------------------------------------------------------------------ parsers

/// GitHub/Gitea/GitLab/Gitee/Bitbucket issue (or GitHub PR via the issues API).
pub fn parse_issue(v: &Value, kind: RefKind, is_pr: bool) -> Reference {
    let is_pr = is_pr || !v["pull_request"].is_null();
    let merged = !v["pull_request"]["merged_at"].is_null() || str_at(v, "state") == "merged";
    let id = ["number", "iid", "id"]
        .iter()
        .map(|k| id_at(v, k))
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    let url = [
        str_at(v, "pull_request.html_url"),
        str_at(v, "html_url"),
        str_at(v, "web_url"),
        str_at(v, "links.html.href"),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .unwrap_or("")
    .to_string();
    Reference {
        // The host's answer wins: GitHub serves pull requests through the issues API too.
        kind: Some(if is_pr {
            RefKind::PullRequest
        } else if kind == RefKind::PullRequest {
            RefKind::Issue
        } else {
            kind
        }),
        id,
        title: str_at(v, "title").to_string(),
        url,
        state: if merged { "merged".into() } else { str_at(v, "state").to_lowercase().replace("opened", "open") },
        updated: time_at(v, "updated_at").or_else(|| time_at(v, "updated_on")),
    }
}

pub fn parse_github_pr(v: &Value) -> PullRequest {
    let id = id_at(v, "number");
    PullRequest {
        title: str_at(v, "title").into(),
        url: str_at(v, "html_url").into(),
        state: if !v["merged_at"].is_null() {
            PrState::Merged
        } else if str_at(v, "state") == "closed" {
            PrState::Closed
        } else {
            PrState::Open
        },
        draft: bool_at(v, "draft"),
        author: str_at(v, "user.login").into(),
        source: str_at(v, "head.ref").into(),
        target: str_at(v, "base.ref").into(),
        updated: time_at(v, "updated_at"),
        fetch_ref: format!("pull/{id}/head"),
        id,
        ..Default::default()
    }
}

fn parse_github_graphql_pr(v: &Value) -> Option<PullRequest> {
    let id = id_at(v, "number");
    if id.is_empty() {
        return None;
    }
    let rollup = v["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["state"].as_str().unwrap_or("");
    Some(PullRequest {
        title: str_at(v, "title").into(),
        url: str_at(v, "url").into(),
        state: match str_at(v, "state") {
            "MERGED" => PrState::Merged,
            "CLOSED" => PrState::Closed,
            _ => PrState::Open,
        },
        draft: bool_at(v, "isDraft"),
        author: str_at(v, "author.login").into(),
        source: str_at(v, "headRefName").into(),
        target: str_at(v, "baseRefName").into(),
        updated: time_at(v, "updatedAt"),
        checks: match rollup {
            "SUCCESS" => Checks::Passing,
            "FAILURE" | "ERROR" => Checks::Failing,
            "PENDING" | "EXPECTED" => Checks::Pending,
            _ => Checks::Unknown,
        },
        review: match str_at(v, "reviewDecision") {
            "APPROVED" => Review::Approved,
            "CHANGES_REQUESTED" => Review::ChangesRequested,
            "REVIEW_REQUIRED" => Review::Required,
            _ => Review::Unknown,
        },
        conflicts: str_at(v, "mergeable") == "CONFLICTING",
        fetch_ref: format!("pull/{id}/head"),
        id,
        ..Default::default()
    })
}

pub fn parse_github_launchpad(v: &Value) -> Result<Launchpad, String> {
    if let Some(errors) = v["errors"].as_array().filter(|e| !e.is_empty()) {
        return Err(format!("GitHub GraphQL: {}", str_at(&errors[0], "message")));
    }
    let nodes = |k: &str| v["data"][k]["nodes"].as_array().cloned().unwrap_or_default();
    let mut prs = Vec::new();
    let parse = |k: &str| nodes(k).iter().filter_map(parse_github_graphql_pr).collect::<Vec<_>>();
    merge_into(&mut prs, parse("authored"), |p| p.mine = true);
    merge_into(&mut prs, parse("review"), |p| p.review_requested = true);
    merge_into(&mut prs, parse("assigned"), |p| p.assigned = true);
    let issues = nodes("issues")
        .iter()
        .filter(|n| !id_at(n, "number").is_empty())
        .map(|n| Reference {
            kind: Some(RefKind::Issue),
            id: id_at(n, "number"),
            title: str_at(n, "title").into(),
            url: str_at(n, "url").into(),
            state: str_at(n, "state").to_lowercase(),
            updated: time_at(n, "updatedAt"),
        })
        .collect();
    Ok(Launchpad { prs, issues })
}

pub fn parse_gitlab_mr(v: &Value) -> PullRequest {
    let id = id_at(v, "iid");
    let status = str_at(v, "detailed_merge_status");
    PullRequest {
        title: str_at(v, "title").into(),
        url: str_at(v, "web_url").into(),
        state: match str_at(v, "state") {
            "merged" => PrState::Merged,
            "closed" | "locked" => PrState::Closed,
            _ => PrState::Open,
        },
        draft: bool_at(v, "draft") || bool_at(v, "work_in_progress"),
        author: str_at(v, "author.username").into(),
        source: str_at(v, "source_branch").into(),
        target: str_at(v, "target_branch").into(),
        updated: time_at(v, "updated_at"),
        checks: match status {
            "ci_still_running" => Checks::Pending,
            "ci_must_pass" => Checks::Failing,
            "mergeable" => Checks::Passing,
            _ => Checks::Unknown,
        },
        review: match status {
            "not_approved" => Review::Required,
            "requested_changes" => Review::ChangesRequested,
            "mergeable" => Review::Approved,
            _ => Review::Unknown,
        },
        conflicts: bool_at(v, "has_conflicts") || status == "conflict",
        fetch_ref: format!("merge-requests/{id}/head"),
        id,
        ..Default::default()
    }
}

/// Azure DevOps pull request; with `me`, the review state is from my point of view.
pub fn parse_azure_pr(v: &Value, web: &str, me: Option<&str>) -> PullRequest {
    let id = id_at(v, "pullRequestId");
    let votes: Vec<(String, i64)> = v["reviewers"]
        .as_array()
        .map(|a| a.iter().map(|r| (str_at(r, "id").to_string(), r["vote"].as_i64().unwrap_or(0))).collect())
        .unwrap_or_default();
    let review = if votes.iter().any(|(_, vote)| *vote < 0) {
        Review::ChangesRequested
    } else if !votes.is_empty() && votes.iter().all(|(_, vote)| *vote >= 5) {
        Review::Approved
    } else if votes.is_empty() {
        Review::Unknown
    } else {
        Review::Required
    };
    let source = strip_heads(str_at(v, "sourceRefName"));
    let review_requested = me.is_some_and(|me| votes.iter().any(|(id, vote)| id == me && *vote == 0))
        && me.is_some_and(|me| str_at(v, "createdBy.id") != me);
    PullRequest {
        title: str_at(v, "title").into(),
        url: format!("{web}/pullrequest/{id}"),
        state: match str_at(v, "status") {
            "completed" => PrState::Merged,
            "abandoned" => PrState::Closed,
            _ => PrState::Open,
        },
        draft: bool_at(v, "isDraft"),
        author: str_at(v, "createdBy.displayName").into(),
        target: strip_heads(str_at(v, "targetRefName")),
        updated: time_at(v, "creationDate"),
        review,
        conflicts: str_at(v, "mergeStatus") == "conflicts",
        review_requested,
        fetch_ref: format!("refs/heads/{source}"),
        source,
        id,
        ..Default::default()
    }
}

pub fn parse_azure_work_item(v: &Value, collection: &str, project: &str) -> Reference {
    let id = id_at(v, "id");
    Reference {
        kind: Some(RefKind::WorkItem),
        url: format!("{collection}/{project}/_workitems/edit/{id}"),
        title: v["fields"]["System.Title"].as_str().unwrap_or("").into(),
        state: v["fields"]["System.State"].as_str().unwrap_or("").to_lowercase(),
        updated: v["fields"]["System.ChangedDate"]
            .as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.timestamp()),
        id,
    }
}

pub fn parse_bitbucket_pr(v: &Value) -> PullRequest {
    parse_bitbucket_pr_for(v, "")
}

fn parse_bitbucket_pr_for(v: &Value, me: &str) -> PullRequest {
    let id = id_at(v, "id");
    let participants = v["participants"].as_array().cloned().unwrap_or_default();
    let reviewer_states: Vec<String> = participants
        .iter()
        .filter(|p| str_at(p, "role") == "REVIEWER")
        .map(|p| {
            if str_at(p, "state") == "changes_requested" {
                "changes".into()
            } else if bool_at(p, "approved") {
                "approved".into()
            } else {
                "none".into()
            }
        })
        .collect();
    let review = if reviewer_states.iter().any(|s| s == "changes") {
        Review::ChangesRequested
    } else if !reviewer_states.is_empty() && reviewer_states.iter().all(|s| s == "approved") {
        Review::Approved
    } else if reviewer_states.is_empty() {
        Review::Unknown
    } else {
        Review::Required
    };
    let review_requested = !me.is_empty()
        && str_at(v, "author.uuid") != me
        && participants
            .iter()
            .any(|p| str_at(p, "user.uuid") == me && str_at(p, "role") == "REVIEWER" && !bool_at(p, "approved"));
    let source = str_at(v, "source.branch.name").to_string();
    PullRequest {
        title: str_at(v, "title").into(),
        url: str_at(v, "links.html.href").into(),
        state: match str_at(v, "state") {
            "MERGED" => PrState::Merged,
            "DECLINED" | "SUPERSEDED" => PrState::Closed,
            _ => PrState::Open,
        },
        draft: bool_at(v, "draft"),
        author: str_at(v, "author.display_name").into(),
        target: str_at(v, "destination.branch.name").into(),
        updated: time_at(v, "updated_on"),
        review,
        review_requested,
        fetch_ref: format!("refs/heads/{source}"),
        source,
        id,
        ..Default::default()
    }
}

pub fn parse_bitbucket_server_pr(v: &Value) -> PullRequest {
    let id = id_at(v, "id");
    let statuses: Vec<&str> = v["reviewers"]
        .as_array()
        .map(|a| a.iter().map(|r| r["status"].as_str().unwrap_or("")).collect())
        .unwrap_or_default();
    let review = if statuses.contains(&"NEEDS_WORK") {
        Review::ChangesRequested
    } else if !statuses.is_empty() && statuses.iter().all(|s| *s == "APPROVED") {
        Review::Approved
    } else if statuses.is_empty() {
        Review::Unknown
    } else {
        Review::Required
    };
    PullRequest {
        title: str_at(v, "title").into(),
        url: v["links"]["self"][0]["href"].as_str().unwrap_or("").into(),
        state: match str_at(v, "state") {
            "MERGED" => PrState::Merged,
            "DECLINED" => PrState::Closed,
            _ => PrState::Open,
        },
        draft: bool_at(v, "draft"),
        author: str_at(v, "author.user.displayName").into(),
        source: str_at(v, "fromRef.displayId").into(),
        target: str_at(v, "toRef.displayId").into(),
        updated: time_at(v, "updatedDate"),
        review,
        fetch_ref: format!("refs/pull-requests/{id}/from"),
        id,
        ..Default::default()
    }
}

pub fn parse_gitea_pr(v: &Value) -> PullRequest {
    let id = id_at(v, "number");
    let title = str_at(v, "title").to_string();
    PullRequest {
        url: str_at(v, "html_url").into(),
        state: if bool_at(v, "merged") {
            PrState::Merged
        } else if str_at(v, "state") == "closed" {
            PrState::Closed
        } else {
            PrState::Open
        },
        draft: bool_at(v, "draft") || title.starts_with("WIP:") || title.starts_with("[WIP]"),
        author: str_at(v, "user.login").into(),
        source: str_at(v, "head.ref").into(),
        target: str_at(v, "base.ref").into(),
        updated: time_at(v, "updated_at"),
        conflicts: v["mergeable"].as_bool() == Some(false),
        fetch_ref: format!("pull/{id}/head"),
        title,
        id,
        ..Default::default()
    }
}

pub fn parse_gitee_pr(v: &Value) -> PullRequest {
    let id = id_at(v, "number");
    let source = str_at(v, "head.ref").to_string();
    PullRequest {
        title: str_at(v, "title").into(),
        url: str_at(v, "html_url").into(),
        state: match str_at(v, "state") {
            "merged" => PrState::Merged,
            "closed" => PrState::Closed,
            _ => PrState::Open,
        },
        draft: bool_at(v, "draft"),
        author: str_at(v, "user.login").into(),
        target: str_at(v, "base.ref").into(),
        updated: time_at(v, "updated_at"),
        conflicts: v["mergeable"].as_bool() == Some(false),
        fetch_ref: format!("refs/heads/{source}"),
        source,
        id,
        ..Default::default()
    }
}

/// `(collection URL, project, repository)` from an Azure DevOps repository path.
fn azure_parts(proto: &str, domain: &str, path: &str) -> Option<(String, String, String)> {
    let (before, after) = path.split_once("/_git/")?;
    let repo = after.split('/').next()?.to_string();
    let segs: Vec<&str> = before.split('/').filter(|s| !s.is_empty()).collect();
    let (project, collection_path) = segs.split_last()?;
    let collection = if collection_path.is_empty() {
        format!("{proto}://{domain}")
    } else {
        format!("{proto}://{domain}/{}", collection_path.join("/"))
    };
    Some((collection, project.to_string(), repo))
}

/// `(context prefix with trailing slash, "projects/KEY/repos/slug")`.
fn bitbucket_server_parts(path: &str) -> Option<(String, String)> {
    let segs: Vec<&str> = path.split('/').collect();
    let i = segs.iter().position(|s| *s == "projects" || *s == "users")?;
    let rest = &segs[i..];
    if rest.len() < 4 || rest[2] != "repos" {
        return None;
    }
    let context: String = segs[..i].iter().map(|s| format!("{s}/")).collect();
    let owner = if rest[0] == "users" { format!("projects/~{}", rest[1]) } else { format!("projects/{}", rest[1]) };
    Some((context, format!("{owner}/repos/{}", rest[3])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remotes::match_provider;

    fn api(remote: &str, token: Option<Auth>) -> Api {
        let p = match_provider(remote, &[]).unwrap();
        let tokens: TokenCache = Default::default();
        let key = format!("{:?}:{}", p.kind, p.domain);
        tokens.lock().unwrap().insert(key, (token, Instant::now(), false));
        Api::new(&p, &IntegrationSettings::default(), Http::new(Duration::from_secs(1)), &tokens, &[]).unwrap()
    }

    #[test]
    fn env_tokens_only_go_to_trusted_hosts() {
        std::env::set_var("LENS_LSP_TEST_TOKEN", "secret");
        let mut s = IntegrationSettings::default();
        s.gitlab.token_env = Some("LENS_LSP_TEST_TOKEN".into());
        s.gitlab.use_cli = Some(false);
        let resolve = |domain: &str, s: &IntegrationSettings, trusted: &[String]| {
            resolve_auth(ProviderKind::GitLab, domain, s, trusted, &TokenCache::default()).is_some()
        };
        assert!(resolve("gitlab.com", &s, &[]));
        // A remote that merely looks like GitLab never gets the token...
        assert!(!resolve("gitlab.evil.example", &s, &[]));
        // ...unless the user lists the server.
        assert!(resolve("gitlab.corp.example", &s, &["gitlab.corp.example".to_string()]));
        s.gitlab.domains = vec!["GitLab.Corp.Example".into()];
        assert!(resolve("gitlab.corp.example", &s, &[]));
        assert_eq!(default_envs(ProviderKind::GitHub, false), ["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"]);
        assert_eq!(default_envs(ProviderKind::BitbucketServer, false), ["BITBUCKET_SERVER_TOKEN"]);
        assert_eq!(default_envs(ProviderKind::Gitea, true), ["CODEBERG_TOKEN"]);

        // A listed self-hosted Gitea gets GITEA_TOKEN without `tokenEnv`; an unlisted one doesn't.
        std::env::set_var("GITEA_TOKEN", "gitea-secret");
        let gitea = |domain: &str, listed: &[String]| {
            resolve_auth(ProviderKind::Gitea, domain, &IntegrationSettings::default(), listed, &TokenCache::default())
        };
        assert!(matches!(gitea("git.corp.example", &["git.corp.example".to_string()]), Some(Auth::Token(t)) if t == "gitea-secret"));
        assert!(gitea("gitea.evil.example", &[]).is_none());
        assert!(gitea("codeberg.org", &[]).is_none());
        std::env::remove_var("GITEA_TOKEN");

        // CLI tokens expire; env tokens don't.
        let cache = TokenCache::default();
        let old = Instant::now() - CLI_TOKEN_TTL - Duration::from_secs(1);
        cache.lock().unwrap().insert("GitLab:gitlab.com".into(), (Some(Auth::Bearer("stale".into())), old, true));
        let fresh = resolve_auth(ProviderKind::GitLab, "gitlab.com", &s, &[], &cache);
        assert!(matches!(fresh, Some(Auth::Bearer(t)) if t == "secret"));
        std::env::remove_var("LENS_LSP_TEST_TOKEN");
    }

    #[test]
    fn api_urls() {
        assert_eq!(api("git@github.com:o/r.git", None).api, "https://api.github.com/repos/o/r");
        let cfg = crate::remotes::RemoteConfig { kind: "GitHub".into(), domain: Some("ghe.corp".into()), ..Default::default() };
        let ghe = match_provider("git@ghe.corp:o/r.git", &[cfg]).unwrap();
        let a = Api::new(&ghe, &IntegrationSettings::default(), Http::new(Duration::from_secs(1)), &Default::default(), &[]).unwrap();
        assert_eq!((a.api.as_str(), a.root.as_str()), ("https://ghe.corp/api/v3/repos/o/r", "https://ghe.corp/api"));
        assert_eq!(api("https://gitlab.com/g/sub/r.git", None).api, "https://gitlab.com/api/v4/projects/g%2Fsub%2Fr");
        let az = api("https://dev.azure.com/org/my%20proj/_git/repo", None);
        assert_eq!(az.api, "https://dev.azure.com/org/my%20proj/_apis/git/repositories/repo");
        assert_eq!(az.root, "https://dev.azure.com/org\nmy%20proj");
        let vs = api("https://org.visualstudio.com/DefaultCollection/proj/_git/repo", None);
        assert_eq!(vs.api, "https://org.visualstudio.com/DefaultCollection/proj/_apis/git/repositories/repo");
        assert_eq!(api("git@bitbucket.org:team/repo.git", None).api, "https://api.bitbucket.org/2.0/repositories/team/repo");
        let bbs = api("https://git.corp/bitbucket/scm/PROJ/repo.git", None);
        assert_eq!(bbs.api, "https://git.corp/bitbucket/rest/api/1.0/projects/PROJ/repos/repo");
        assert_eq!(bitbucket_server_parts("users/jdoe/repos/r").unwrap().1, "projects/~jdoe/repos/r");
        assert_eq!(api("https://codeberg.org/o/r", None).api, "https://codeberg.org/api/v1/repos/o/r");
        assert_eq!(api("https://gitee.com/o/r", None).api, "https://gitee.com/api/v5/repos/o/r");
        let gerrit = match_provider("https://review.gerrithub.io/o/r", &[]).unwrap();
        assert!(Api::new(&gerrit, &IntegrationSettings::default(), Http::new(Duration::from_secs(1)), &Default::default(), &[]).is_err());
    }

    #[test]
    fn tokens_are_required_except_public_github() {
        assert!(api("git@github.com:o/r.git", None).require_auth().is_ok());
        let err = api("https://gitlab.com/g/r", None).require_auth().unwrap_err();
        assert!(err.contains("GITLAB_TOKEN"), "{err}");
        assert!(api("https://gitlab.com/g/r", Some(Auth::Bearer("t".into()))).require_auth().is_ok());
        assert!(matches!(env_auth(ProviderKind::AzureDevOps, "pat".into()), Auth::Basic(u, p) if u.is_empty() && p == "pat"));
        assert!(matches!(env_auth(ProviderKind::Bitbucket, "me:pw".into()), Auth::Basic(u, _) if u == "me"));
        assert!(matches!(env_auth(ProviderKind::Gitee, "t".into()), Auth::Query("access_token", _)));
    }

    #[test]
    fn parses_github() {
        let pr = parse_github_pr(&json!({
            "number": 42, "title": "Fix login", "html_url": "https://github.com/o/r/pull/42",
            "state": "closed", "merged_at": "2026-11-01T10:00:00Z", "draft": false,
            "user": { "login": "alice" }, "head": { "ref": "fix" }, "base": { "ref": "main" },
            "updated_at": "2026-11-01T10:00:00Z"
        }));
        assert_eq!((pr.id.as_str(), pr.state, pr.fetch_ref.as_str()), ("42", PrState::Merged, "pull/42/head"));
        assert_eq!(pr.updated, Some(1_793_527_200));

        let lp = parse_github_launchpad(&json!({ "data": {
            "authored": { "nodes": [{ "number": 1, "title": "Mine", "url": "u1", "state": "OPEN", "isDraft": false,
                "reviewDecision": "APPROVED", "mergeable": "MERGEABLE", "headRefName": "a", "baseRefName": "main",
                "author": { "login": "me" },
                "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "FAILURE" } } }] } }] },
            "review": { "nodes": [{ "number": 2, "title": "Theirs", "url": "u2", "state": "OPEN", "isDraft": false,
                "reviewDecision": "REVIEW_REQUIRED", "mergeable": "CONFLICTING", "headRefName": "b", "baseRefName": "main",
                "author": { "login": "bob" }, "commits": { "nodes": [] } }] },
            "assigned": { "nodes": [{ "number": 1 }, {}] },
            "issues": { "nodes": [{ "number": 7, "title": "Bug", "url": "u7", "state": "OPEN", "updatedAt": "2026-11-02T00:00:00Z" }] }
        }}))
        .unwrap();
        assert_eq!(lp.prs.len(), 2);
        assert!(lp.prs[0].mine && lp.prs[0].assigned && lp.prs[0].checks == Checks::Failing);
        assert_eq!(lp.prs[0].review, Review::Approved);
        assert!(lp.prs[1].review_requested && lp.prs[1].conflicts);
        assert_eq!(lp.issues[0].title, "Bug");
        assert!(parse_github_launchpad(&json!({ "errors": [{ "message": "Bad credentials" }] })).is_err());

        let issue = parse_issue(&json!({ "number": 5, "title": "PR via issues", "html_url": "u", "state": "closed",
            "pull_request": { "merged_at": "2026-01-01T00:00:00Z" } }), RefKind::Issue, false);
        assert_eq!((issue.kind, issue.state.as_str()), (Some(RefKind::PullRequest), "merged"));
    }

    #[test]
    fn parses_gitlab_azure_bitbucket_gitea_gitee() {
        let mr = parse_gitlab_mr(&json!({ "iid": 9, "title": "Draft: x", "web_url": "w", "state": "opened", "draft": true,
            "author": { "username": "al" }, "source_branch": "s", "target_branch": "t",
            "detailed_merge_status": "ci_still_running", "has_conflicts": false }));
        assert_eq!((mr.fetch_ref.as_str(), mr.draft, mr.checks), ("merge-requests/9/head", true, Checks::Pending));
        let issue = parse_issue(&json!({ "iid": 3, "title": "T", "web_url": "w", "state": "opened" }), RefKind::Issue, false);
        assert_eq!((issue.id.as_str(), issue.state.as_str()), ("3", "open"));

        let az = parse_azure_pr(&json!({ "pullRequestId": 12, "title": "T", "status": "active", "isDraft": false,
            "createdBy": { "id": "other", "displayName": "Bob" }, "sourceRefName": "refs/heads/feat/x",
            "targetRefName": "refs/heads/main", "mergeStatus": "conflicts",
            "reviewers": [{ "id": "me", "vote": 0 }, { "id": "x", "vote": 10 }] }), "https://dev.azure.com/o/p/_git/r", Some("me"));
        assert_eq!(az.url, "https://dev.azure.com/o/p/_git/r/pullrequest/12");
        assert_eq!((az.source.as_str(), az.target.as_str(), az.fetch_ref.as_str()), ("feat/x", "main", "refs/heads/feat/x"));
        assert!(az.conflicts && az.review_requested && az.review == Review::Required);
        let wi = parse_azure_work_item(&json!({ "id": 7, "fields": { "System.Title": "Item", "System.State": "Active" } }), "https://dev.azure.com/o", "p");
        assert_eq!((wi.url.as_str(), wi.state.as_str()), ("https://dev.azure.com/o/p/_workitems/edit/7", "active"));

        let bb = parse_bitbucket_pr_for(&json!({ "id": 4, "title": "T", "state": "OPEN", "links": { "html": { "href": "h" } },
            "author": { "display_name": "A", "uuid": "{a}" }, "source": { "branch": { "name": "f" } },
            "destination": { "branch": { "name": "main" } },
            "participants": [{ "role": "REVIEWER", "approved": false, "state": "changes_requested", "user": { "uuid": "{x}" } },
                             { "role": "REVIEWER", "approved": false, "user": { "uuid": "{me}" } }] }), "{me}");
        assert!(bb.review == Review::ChangesRequested && bb.review_requested);
        let bbs = parse_bitbucket_server_pr(&json!({ "id": 8, "title": "T", "state": "OPEN", "updatedDate": 1_700_000_000_000i64,
            "links": { "self": [{ "href": "s" }] }, "fromRef": { "displayId": "f" }, "toRef": { "displayId": "main" },
            "reviewers": [{ "status": "APPROVED" }] }));
        assert_eq!((bbs.fetch_ref.as_str(), bbs.updated, bbs.review), ("refs/pull-requests/8/from", Some(1_700_000_000), Review::Approved));

        let gt = parse_gitea_pr(&json!({ "number": 3, "title": "WIP: x", "html_url": "h", "state": "open", "merged": false, "mergeable": false }));
        assert!(gt.draft && gt.conflicts);
        let ge = parse_gitee_pr(&json!({ "number": 2, "title": "x", "html_url": "h", "state": "merged", "head": { "ref": "f" } }));
        assert_eq!((ge.state, ge.fetch_ref.as_str()), (PrState::Merged, "refs/heads/f"));
    }

    /// Live check against public GitHub data (no token needed):
    /// `cargo test -- --ignored live_github`.
    #[test]
    #[ignore]
    fn live_github_public() {
        let a = api("https://github.com/rust-lang/cargo.git", None);
        let issue = a.reference(RefKind::PullRequest, "1").expect("issue lookup");
        assert_eq!((issue.kind, issue.state.as_str()), (Some(RefKind::Issue), "closed"));
        let pr = a.reference(RefKind::Issue, "7").expect("pull request lookup");
        assert_eq!((pr.kind, pr.state.as_str()), (Some(RefKind::PullRequest), "merged"));
        assert!(!pr.title.is_empty() && pr.url.ends_with("/pull/7"), "{pr:?}");
        let prs = a.prs_for_commit("83651db4e6e9c14722f84d394e9f64491ea362d5").expect("commit lookup");
        assert!(prs.iter().any(|p| p.id == "7" && p.state == PrState::Merged), "{prs:?}");
        let err = a.launchpad().unwrap_err();
        assert!(err.contains("GITHUB_TOKEN"), "{err}");
    }

    #[test]
    fn lookups_cache_results() {
        let l = Lookups::default();
        assert!(l.get_or_start("k", || Ok(Cached::Prs(vec![]))).is_none());
        l.wait(&["k".to_string()], Instant::now() + Duration::from_secs(5));
        assert!(matches!(l.get_or_start("k", || Err("not called".into())), Some(Ok(Cached::Prs(_)))));
    }
}
