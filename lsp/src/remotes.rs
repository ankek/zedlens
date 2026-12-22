//! Remote URL parsing, hosting-provider matching and URL builders.
//!
//! The URL shapes follow GitLens's MIT provider code (`packages/git/src/remotes/*`),
//! with Gitee added. URL formats marked "unverified" must be checked against live
//! pages.

use regex::Regex;
use serde::Deserialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderKind {
    GitHub,
    GitLab,
    Bitbucket,
    BitbucketServer,
    AzureDevOps,
    Gitee,
    /// Gitea, Forgejo and Codeberg.
    Gitea,
    /// A Gerrit server with the Gitiles plugin (e.g. GerritHub).
    Gerrit,
    /// `*.googlesource.com` (Gitiles).
    GoogleSource,
    Custom,
}

impl ProviderKind {
    pub fn display_name(self) -> &'static str {
        match self {
            ProviderKind::GitHub => "GitHub",
            ProviderKind::GitLab => "GitLab",
            ProviderKind::Bitbucket => "Bitbucket",
            ProviderKind::BitbucketServer => "Bitbucket Server",
            ProviderKind::AzureDevOps => "Azure DevOps",
            ProviderKind::Gitee => "Gitee",
            ProviderKind::Gitea => "Gitea",
            ProviderKind::Gerrit => "Gerrit",
            ProviderKind::GoogleSource => "Google Source",
            ProviderKind::Custom => "Remote",
        }
    }

    /// Hosts whose line links Zed already builds (`editor: copy/open permalink
    /// to line`). ZedLens skips its own line/file links for them.
    /// Zed detects Gitea/Forgejo hosts by keyword (and Codeberg by name); other
    /// self-hosted Gitea servers need Zed's `git_hosting_providers` setting.
    pub fn has_zed_permalinks(self) -> bool {
        matches!(
            self,
            ProviderKind::GitHub | ProviderKind::GitLab | ProviderKind::Bitbucket | ProviderKind::Gitea
        )
    }

    fn parse(s: &str) -> Option<ProviderKind> {
        Some(match s.to_ascii_lowercase().as_str() {
            "github" => ProviderKind::GitHub,
            "gitlab" => ProviderKind::GitLab,
            "bitbucket" => ProviderKind::Bitbucket,
            "bitbucketserver" => ProviderKind::BitbucketServer,
            "azuredevops" => ProviderKind::AzureDevOps,
            "gitee" => ProviderKind::Gitee,
            "gitea" | "forgejo" => ProviderKind::Gitea,
            "gerrit" => ProviderKind::Gerrit,
            "googlesource" => ProviderKind::GoogleSource,
            "custom" => ProviderKind::Custom,
            _ => return None,
        })
    }
}

/// Custom URL templates, same keys as GitLens's `gitlens.remotes[].urls`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct CustomUrls {
    pub branch: Option<String>,
    pub commit: Option<String>,
    pub file: Option<String>,
    pub file_in_branch: Option<String>,
    pub file_in_commit: Option<String>,
    pub file_line: Option<String>,
    pub file_range: Option<String>,
    pub comparison: Option<String>,
    pub create_pull_request: Option<String>,
}

/// One entry of the `remotes` setting.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct RemoteConfig {
    #[serde(rename = "type")]
    pub kind: String,
    pub domain: Option<String>,
    /// Must capture the domain in group 1 and the repository path in group 2.
    pub regex: Option<String>,
    pub name: Option<String>,
    pub protocol: Option<String>,
    pub urls: Option<CustomUrls>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RemoteProvider {
    pub kind: ProviderKind,
    pub name: String,
    pub protocol: String,
    pub domain: String,
    /// Repository path, already normalised for the provider (no `.git`, no leading `/`).
    pub path: String,
    pub custom: Option<CustomUrls>,
}

#[derive(Clone, Copy, Debug)]
pub enum Resource<'a> {
    Commit { sha: &'a str },
    Branch { branch: &'a str },
    /// `rev` is a commit SHA, or a branch name when `is_branch` is set.
    /// `start`/`end` are 1-based, inclusive.
    File {
        rev: &'a str,
        is_branch: bool,
        file: &'a str,
        start: Option<u32>,
        end: Option<u32>,
    },
    Compare { base: &'a str, head: &'a str },
    CreatePullRequest { base: &'a str, head: &'a str },
}

/// Splits a git remote URL into `(scheme, domain, path)`.
/// Credentials, ports and a trailing `.git` are removed; the path has no leading `/`.
pub fn parse_remote_url(url: &str) -> Option<(String, String, String)> {
    let url = url.trim();
    let (scheme, rest) = match url.find("://") {
        Some(i) => (url[..i].to_ascii_lowercase(), &url[i + 3..]),
        None => {
            // scp form: [user@]host:path
            let (host_part, path) = url.split_once(':')?;
            // A single letter before ':' is a Windows drive, not a host.
            if host_part.len() == 1 || host_part.contains('/') || path.starts_with("//") {
                return None;
            }
            let host = host_part.rsplit('@').next()?;
            if host.is_empty() {
                return None;
            }
            return Some(("ssh".into(), host.to_ascii_lowercase(), clean_path(path)));
        }
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, ""),
    };
    let host_port = authority.rsplit('@').next()?;
    let host = match host_port.rfind(':') {
        Some(i) if !host_port.ends_with(']') => &host_port[..i],
        _ => host_port,
    };
    if host.is_empty() {
        return None;
    }
    Some((scheme, host.to_ascii_lowercase(), clean_path(path)))
}

fn clean_path(path: &str) -> String {
    let p = path.trim_matches('/');
    let p = p.strip_suffix(".git").unwrap_or(p);
    p.trim_end_matches('/').to_string()
}

/// Maps SSH-only hosts to their web host.
fn web_domain(domain: &str) -> &str {
    match domain {
        "ssh.github.com" => "github.com",
        "altssh.gitlab.com" => "gitlab.com",
        "ssh.bitbucket.org" | "altssh.bitbucket.org" => "bitbucket.org",
        _ => domain,
    }
}

/// Finds the provider for a remote URL. User `remotes` entries win over built-ins.
pub fn match_provider(url: &str, configs: &[RemoteConfig]) -> Option<RemoteProvider> {
    let (_scheme, raw_domain, raw_path) = parse_remote_url(url)?;

    for cfg in configs {
        let Some(kind) = ProviderKind::parse(&cfg.kind) else {
            continue;
        };
        let matched = if let Some(domain) = &cfg.domain {
            let domain = domain.to_ascii_lowercase();
            (domain == raw_domain).then(|| (raw_domain.clone(), raw_path.clone()))
        } else if let Some(re) = &cfg.regex {
            Regex::new(re).ok().and_then(|re| {
                let caps = re.captures(url)?;
                Some((
                    caps.get(1)?.as_str().to_ascii_lowercase(),
                    clean_path(caps.get(2)?.as_str()),
                ))
            })
        } else {
            None
        };
        if let Some((domain, path)) = matched {
            if kind == ProviderKind::Custom && cfg.urls.is_none() {
                continue;
            }
            let (domain, path) = normalize(kind, &domain, &path);
            return Some(RemoteProvider {
                kind,
                name: cfg
                    .name
                    .clone()
                    .unwrap_or_else(|| match kind {
                        ProviderKind::Custom => domain.clone(),
                        k => k.display_name().to_string(),
                    }),
                protocol: cfg.protocol.clone().unwrap_or_else(|| "https".into()),
                domain,
                path,
                custom: cfg.urls.clone(),
            });
        }
    }

    let domain = web_domain(&raw_domain).to_string();
    let path_has_scm = raw_path.starts_with("scm/") || raw_path.contains("/scm/");
    let kind = if domain == "bitbucket.org" {
        ProviderKind::Bitbucket
    } else if domain == "github.com" {
        ProviderKind::GitHub
    } else if domain == "gitlab.com" {
        ProviderKind::GitLab
    } else if domain == "gitee.com" {
        ProviderKind::Gitee
    } else if domain == "dev.azure.com"
        || domain == "ssh.dev.azure.com"
        || domain.ends_with(".visualstudio.com")
    {
        ProviderKind::AzureDevOps
    } else if path_has_scm || domain.contains("bitbucket") || domain.contains("stash") {
        ProviderKind::BitbucketServer
    } else if domain.contains("gitlab") {
        ProviderKind::GitLab
    } else if domain.contains("gitee") {
        ProviderKind::Gitee
    } else if domain == "codeberg.org" || domain.contains("gitea") || domain.contains("forgejo") {
        ProviderKind::Gitea
    } else if domain.ends_with(".googlesource.com") {
        ProviderKind::GoogleSource
    } else if domain.contains("gerrit") {
        ProviderKind::Gerrit
    } else {
        return None;
    };
    let (domain, path) = normalize(kind, &domain, &raw_path);
    if path.is_empty() {
        return None;
    }
    let name = match kind {
        ProviderKind::Gitea if domain == "codeberg.org" => "Codeberg",
        ProviderKind::Gitea if domain.contains("forgejo") => "Forgejo",
        k => k.display_name(),
    };
    Some(RemoteProvider {
        kind,
        name: name.to_string(),
        protocol: "https".into(),
        domain,
        path,
        custom: None,
    })
}

/// Rewrites SSH-style Azure DevOps and Bitbucket Server paths into their web form.
fn normalize(kind: ProviderKind, domain: &str, path: &str) -> (String, String) {
    match kind {
        ProviderKind::AzureDevOps => {
            let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
            if domain == "ssh.dev.azure.com" && segs.len() >= 4 && segs[0] == "v3" {
                // git@ssh.dev.azure.com:v3/org/project/repo
                return (
                    "dev.azure.com".into(),
                    format!("{}/{}/_git/{}", segs[1], segs[2], segs[3]),
                );
            }
            if domain == "vs-ssh.visualstudio.com" && segs.len() >= 4 && segs[0] == "v3" {
                // org@vs-ssh.visualstudio.com:v3/org/project/repo
                return (
                    format!("{}.visualstudio.com", segs[1]),
                    format!("{}/_git/{}", segs[2], segs[3]),
                );
            }
            // https://dev.azure.com/org/project/_git/repo
            // https://org.visualstudio.com/[DefaultCollection/]project/_git/repo
            (domain.into(), segs.join("/"))
        }
        ProviderKind::BitbucketServer => {
            let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
            let (context, rest) = match segs.iter().position(|s| *s == "scm") {
                Some(i) => (&segs[..i], &segs[i + 1..]),
                None => (&segs[..0], &segs[..]),
            };
            if rest.len() < 2 {
                return (domain.into(), segs.join("/"));
            }
            let project = rest[rest.len() - 2];
            let repo = rest[rest.len() - 1];
            let owner = match project.strip_prefix('~') {
                Some(user) => format!("users/{user}"),
                None => format!("projects/{project}"),
            };
            let mut out: Vec<String> = context.iter().map(|s| s.to_string()).collect();
            out.push(format!("{owner}/repos/{repo}"));
            (domain.into(), out.join("/"))
        }
        // Authenticated Gerrit/Gitiles clone URLs carry an `/a/` prefix.
        ProviderKind::Gerrit | ProviderKind::GoogleSource => {
            (domain.into(), path.strip_prefix("a/").unwrap_or(path).into())
        }
        _ => (domain.into(), path.into()),
    }
}

impl RemoteProvider {
    pub fn base_url(&self) -> String {
        format!("{}://{}/{}", self.protocol, self.domain, self.path)
    }

    pub fn url(&self, resource: Resource) -> Option<String> {
        if let Some(custom) = &self.custom {
            if let Some(url) = self.custom_url(custom, resource) {
                return Some(url);
            }
            if self.kind == ProviderKind::Custom {
                return None;
            }
        }
        let base = self.base_url();
        let url = match self.kind {
            ProviderKind::GitHub => match resource {
                Resource::Commit { sha } => format!("{base}/commit/{sha}"),
                Resource::Branch { branch } => format!("{base}/tree/{}", enc_path(branch)),
                Resource::File { rev, file, start, end, .. } => format!(
                    "{base}/blob/{}/{}{}",
                    enc_path(rev),
                    enc_path(file),
                    range_fragment(start, end, |s| format!("#L{s}"), |s, e| format!("#L{s}-L{e}"))
                ),
                Resource::Compare { base: b, head } => {
                    format!("{base}/compare/{}...{}", enc_path(b), enc_path(head))
                }
                Resource::CreatePullRequest { base: b, head } => {
                    format!("{base}/compare/{}...{}?expand=1", enc_path(b), enc_path(head))
                }
            },
            ProviderKind::GitLab => match resource {
                Resource::Commit { sha } => format!("{base}/-/commit/{sha}"),
                Resource::Branch { branch } => format!("{base}/-/tree/{}", enc_path(branch)),
                Resource::File { rev, file, start, end, .. } => format!(
                    "{base}/-/blob/{}/{}{}",
                    enc_path(rev),
                    enc_path(file),
                    range_fragment(start, end, |s| format!("#L{s}"), |s, e| format!("#L{s}-{e}"))
                ),
                Resource::Compare { base: b, head } => {
                    format!("{base}/-/compare/{}...{}", enc_path(b), enc_path(head))
                }
                Resource::CreatePullRequest { base: b, head } => format!(
                    "{base}/-/merge_requests/new?merge_request%5Bsource_branch%5D={}&merge_request%5Btarget_branch%5D={}",
                    enc_component(head),
                    enc_component(b)
                ),
            },
            // Gitee follows the GitHub-style layout (unverified, Phase-0 item 14).
            ProviderKind::Gitee => match resource {
                Resource::Commit { sha } => format!("{base}/commit/{sha}"),
                Resource::Branch { branch } => format!("{base}/tree/{}", enc_path(branch)),
                Resource::File { rev, file, start, end, .. } => format!(
                    "{base}/blob/{}/{}{}",
                    enc_path(rev),
                    enc_path(file),
                    range_fragment(start, end, |s| format!("#L{s}"), |s, e| format!("#L{s}-{e}"))
                ),
                Resource::Compare { base: b, head } => {
                    format!("{base}/compare/{}...{}", enc_path(b), enc_path(head))
                }
                Resource::CreatePullRequest { .. } => format!("{base}/pulls/new"),
            },
            ProviderKind::Bitbucket => match resource {
                Resource::Commit { sha } => format!("{base}/commits/{sha}"),
                Resource::Branch { branch } => format!("{base}/branch/{}", enc_path(branch)),
                Resource::File { rev, file, start, end, .. } => {
                    let name = file.rsplit('/').next().unwrap_or(file);
                    format!(
                        "{base}/src/{}/{}{}",
                        enc_path(rev),
                        enc_path(file),
                        range_fragment(
                            start,
                            end,
                            |s| format!("#{}-{s}", enc_component(name)),
                            |s, e| format!("#{}-{s}:{e}", enc_component(name))
                        )
                    )
                }
                Resource::Compare { base: b, head } => format!(
                    "{base}/branches/compare/{}%0D{}#diff",
                    enc_component(head),
                    enc_component(b)
                ),
                // Unverified (Phase-0 item 14).
                Resource::CreatePullRequest { base: b, head } => format!(
                    "{base}/pull-requests/new?source={}&dest={}",
                    enc_component(head),
                    enc_component(b)
                ),
            },
            ProviderKind::BitbucketServer => match resource {
                Resource::Commit { sha } => format!("{base}/commits/{sha}"),
                Resource::Branch { branch } => {
                    format!("{base}/commits?until={}", enc_component(branch))
                }
                Resource::File { rev, is_branch, file, start, end } => {
                    let at = if is_branch {
                        format!("refs/heads/{rev}")
                    } else {
                        rev.to_string()
                    };
                    format!(
                        "{base}/browse/{}?at={}{}",
                        enc_path(file),
                        enc_component(&at),
                        range_fragment(start, end, |s| format!("#{s}"), |s, e| format!("#{s}-{e}"))
                    )
                }
                Resource::Compare { base: b, head } => format!(
                    "{base}/branches/compare/{}%0D{}",
                    enc_component(head),
                    enc_component(b)
                ),
                // Unverified (Phase-0 item 14).
                Resource::CreatePullRequest { base: b, head } => format!(
                    "{base}/pull-requests?create&sourceBranch={}&targetBranch={}",
                    enc_component(&format!("refs/heads/{head}")),
                    enc_component(&format!("refs/heads/{b}"))
                ),
            },
            ProviderKind::AzureDevOps => match resource {
                Resource::Commit { sha } => format!("{base}/commit/{sha}"),
                Resource::Branch { branch } => {
                    format!("{base}?version=GB{}&_a=history", enc_component(branch))
                }
                Resource::File { rev, is_branch, file, start, end } => {
                    let version = if is_branch { "GB" } else { "GC" };
                    let mut url = format!(
                        "{base}?path={}&version={version}{}",
                        enc_component(&format!("/{file}")),
                        enc_component(rev)
                    );
                    if let Some(s) = start {
                        let e = end.unwrap_or(s).max(s);
                        url.push_str(&format!(
                            "&line={s}&lineEnd={}&lineStartColumn=1&lineEndColumn=1&lineStyle=plain",
                            e + 1
                        ));
                    }
                    url.push_str("&_a=contents");
                    url
                }
                Resource::Compare { base: b, head } => format!(
                    "{base}/branchCompare?baseVersion=GB{}&targetVersion=GB{}",
                    enc_component(b),
                    enc_component(head)
                ),
                Resource::CreatePullRequest { base: b, head } => format!(
                    "{base}/pullrequestcreate?sourceRef={}&targetRef={}",
                    enc_component(head),
                    enc_component(b)
                ),
            },
            // Gitea and Forgejo: the compare page also offers "New Pull Request".
            ProviderKind::Gitea => match resource {
                Resource::Commit { sha } => format!("{base}/commit/{sha}"),
                Resource::Branch { branch } => format!("{base}/src/branch/{}", enc_path(branch)),
                Resource::File { rev, is_branch, file, start, end } => format!(
                    "{base}/src/{}/{}/{}{}",
                    if is_branch { "branch" } else { "commit" },
                    enc_path(rev),
                    enc_path(file),
                    range_fragment(start, end, |s| format!("#L{s}"), |s, e| format!("#L{s}-L{e}"))
                ),
                Resource::Compare { base: b, head } | Resource::CreatePullRequest { base: b, head } => {
                    format!("{base}/compare/{}...{}", enc_path(b), enc_path(head))
                }
            },
            // Gerrit: commits resolve through the review UI's search, everything
            // else through the Gitiles plugin. Gitiles anchors a single line only.
            // Gerrit has no pull requests (changes are pushed to refs/for/<branch>).
            ProviderKind::Gerrit | ProviderKind::GoogleSource => {
                let gitiles = if self.kind == ProviderKind::Gerrit {
                    format!("{}://{}/plugins/gitiles/{}", self.protocol, self.domain, self.path)
                } else {
                    base.clone()
                };
                match resource {
                    Resource::Commit { sha } if self.kind == ProviderKind::Gerrit => {
                        format!("{}://{}/q/{sha}", self.protocol, self.domain)
                    }
                    Resource::Commit { sha } => format!("{gitiles}/+/{sha}"),
                    Resource::Branch { branch } => format!("{gitiles}/+/refs/heads/{}", enc_path(branch)),
                    Resource::File { rev, is_branch, file, start, .. } => format!(
                        "{gitiles}/+/{}{}/{}{}",
                        if is_branch { "refs/heads/" } else { "" },
                        enc_path(rev),
                        enc_path(file),
                        start.map(|s| format!("#{s}")).unwrap_or_default()
                    ),
                    Resource::Compare { base: b, head } => {
                        format!("{gitiles}/+log/{}..{}", enc_path(b), enc_path(head))
                    }
                    Resource::CreatePullRequest { .. } => return None,
                }
            }
            ProviderKind::Custom => return None,
        };
        Some(url)
    }

    fn custom_url(&self, urls: &CustomUrls, resource: Resource) -> Option<String> {
        let repo = format!("{}/{}", self.domain, self.path);
        let mut vars: Vec<(&str, String)> = vec![
            ("repo", repo),
            ("repoBase", self.domain.clone()),
            ("repoPath", self.path.clone()),
        ];
        let template = match resource {
            Resource::Commit { sha } => {
                vars.push(("id", sha.into()));
                urls.commit.as_ref()
            }
            Resource::Branch { branch } => {
                vars.push(("branch", branch.into()));
                urls.branch.as_ref()
            }
            Resource::File { rev, is_branch, file, start, end } => {
                vars.push(("file", file.into()));
                if is_branch {
                    vars.push(("branch", rev.into()));
                } else {
                    vars.push(("id", rev.into()));
                }
                let base = if is_branch {
                    urls.file_in_branch.as_ref().or(urls.file.as_ref())
                } else {
                    urls.file_in_commit.as_ref().or(urls.file.as_ref())
                };
                match (start, end) {
                    (Some(s), Some(e)) if e > s => {
                        vars.push(("start", s.to_string()));
                        vars.push(("end", e.to_string()));
                        urls.file_range.as_ref().or(base)
                    }
                    (Some(s), _) => {
                        vars.push(("line", s.to_string()));
                        vars.push(("start", s.to_string()));
                        vars.push(("end", s.to_string()));
                        urls.file_line.as_ref().or(base)
                    }
                    _ => base,
                }
            }
            Resource::Compare { base, head } => {
                vars.push(("ref1", base.into()));
                vars.push(("ref2", head.into()));
                vars.push(("base", base.into()));
                vars.push(("head", head.into()));
                vars.push(("notation", "...".into()));
                urls.comparison.as_ref()
            }
            Resource::CreatePullRequest { base, head } => {
                vars.push(("base", base.into()));
                vars.push(("head", head.into()));
                urls.create_pull_request.as_ref()
            }
        }?;
        Some(interpolate(template, &vars))
    }
}

/// Replaces `${name}` and `${name_encoded}` in a custom URL template.
fn interpolate(template: &str, vars: &[(&str, String)]) -> String {
    let mut out = template.to_string();
    for (name, value) in vars {
        out = out.replace(&format!("${{{name}_encoded}}"), &enc_component(value));
        out = out.replace(&format!("${{{name}}}"), value);
    }
    out
}

fn range_fragment(
    start: Option<u32>,
    end: Option<u32>,
    single: impl Fn(u32) -> String,
    range: impl Fn(u32, u32) -> String,
) -> String {
    match (start, end) {
        (Some(s), Some(e)) if e > s => range(s, e),
        (Some(s), _) => single(s),
        _ => String::new(),
    }
}

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// Percent-encodes everything except RFC 3986 unreserved characters.
pub fn enc_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if is_unreserved(b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Percent-encodes each `/`-separated segment, keeping the slashes.
pub fn enc_path(s: &str) -> String {
    s.split('/').map(enc_component).collect::<Vec<_>>().join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(url: &str) -> RemoteProvider {
        match_provider(url, &[]).unwrap_or_else(|| panic!("no provider for {url}"))
    }

    fn file<'a>(rev: &'a str, f: &'a str, s: Option<u32>, e: Option<u32>) -> Resource<'a> {
        Resource::File { rev, is_branch: false, file: f, start: s, end: e }
    }

    #[test]
    fn parses_url_forms() {
        assert_eq!(
            parse_remote_url("https://user:pw@github.com/owner/repo.git"),
            Some(("https".into(), "github.com".into(), "owner/repo".into()))
        );
        assert_eq!(
            parse_remote_url("git@github.com:owner/repo.git"),
            Some(("ssh".into(), "github.com".into(), "owner/repo".into()))
        );
        assert_eq!(
            parse_remote_url("ssh://git@host.example.com:7999/proj/repo.git"),
            Some(("ssh".into(), "host.example.com".into(), "proj/repo".into()))
        );
        assert_eq!(
            parse_remote_url("git://gitlab.com/group/sub/repo/"),
            Some(("git".into(), "gitlab.com".into(), "group/sub/repo".into()))
        );
        assert_eq!(parse_remote_url("/local/path/repo"), None);
        assert_eq!(parse_remote_url("C:/local/repo"), None);
    }

    #[test]
    fn github() {
        let g = p("git@github.com:owner/repo.git");
        assert_eq!(g.kind, ProviderKind::GitHub);
        assert_eq!(g.url(Resource::Commit { sha: "abc" }).unwrap(), "https://github.com/owner/repo/commit/abc");
        assert_eq!(
            g.url(file("abc", "src/a b.rs", Some(3), Some(5))).unwrap(),
            "https://github.com/owner/repo/blob/abc/src/a%20b.rs#L3-L5"
        );
        assert_eq!(
            g.url(file("abc", "x.rs", Some(3), Some(3))).unwrap(),
            "https://github.com/owner/repo/blob/abc/x.rs#L3"
        );
        assert_eq!(
            g.url(Resource::CreatePullRequest { base: "main", head: "feat/x" }).unwrap(),
            "https://github.com/owner/repo/compare/main...feat/x?expand=1"
        );
        assert_eq!(p("ssh://git@ssh.github.com:443/o/r.git").base_url(), "https://github.com/o/r");
    }

    #[test]
    fn gitlab_and_self_managed() {
        let g = p("https://gitlab.com/group/sub/repo.git");
        assert_eq!(
            g.url(file("abc", "a.rs", Some(1), Some(2))).unwrap(),
            "https://gitlab.com/group/sub/repo/-/blob/abc/a.rs#L1-2"
        );
        let s = p("git@gitlab.corp.example:team/repo.git");
        assert_eq!(s.kind, ProviderKind::GitLab);
        assert_eq!(s.url(Resource::Commit { sha: "1" }).unwrap(), "https://gitlab.corp.example/team/repo/-/commit/1");
    }

    #[test]
    fn gitee_cloud_and_self_hosted() {
        let g = p("git@gitee.com:owner/repo.git");
        assert_eq!(g.kind, ProviderKind::Gitee);
        assert_eq!(
            g.url(file("abc", "a.rs", Some(4), Some(9))).unwrap(),
            "https://gitee.com/owner/repo/blob/abc/a.rs#L4-9"
        );
        assert_eq!(p("https://gitee.internal.example/o/r").kind, ProviderKind::Gitee);
        let cfg = RemoteConfig {
            kind: "Gitee".into(),
            domain: Some("code.example.cn".into()),
            protocol: Some("http".into()),
            ..Default::default()
        };
        let s = match_provider("git@code.example.cn:o/r.git", &[cfg]).unwrap();
        assert_eq!(s.kind, ProviderKind::Gitee);
        assert_eq!(s.base_url(), "http://code.example.cn/o/r");
    }

    #[test]
    fn azure_devops_forms() {
        let expected = "https://dev.azure.com/org/proj/_git/repo";
        assert_eq!(p("https://org@dev.azure.com/org/proj/_git/repo").base_url(), expected);
        assert_eq!(p("git@ssh.dev.azure.com:v3/org/proj/repo").base_url(), expected);
        assert_eq!(
            p("org@vs-ssh.visualstudio.com:v3/org/proj/repo").base_url(),
            "https://org.visualstudio.com/proj/_git/repo"
        );
        assert_eq!(
            p("https://org.visualstudio.com/DefaultCollection/proj/_git/repo").base_url(),
            "https://org.visualstudio.com/DefaultCollection/proj/_git/repo"
        );
        let a = p("https://dev.azure.com/org/proj/_git/repo");
        assert_eq!(
            a.url(file("abc", "src/x.rs", Some(10), Some(12))).unwrap(),
            "https://dev.azure.com/org/proj/_git/repo?path=%2Fsrc%2Fx.rs&version=GCabc&line=10&lineEnd=13&lineStartColumn=1&lineEndColumn=1&lineStyle=plain&_a=contents"
        );
        assert_eq!(
            a.url(Resource::Branch { branch: "main" }).unwrap(),
            "https://dev.azure.com/org/proj/_git/repo?version=GBmain&_a=history"
        );
    }

    #[test]
    fn bitbucket_cloud_and_server() {
        let b = p("git@bitbucket.org:team/repo.git");
        assert_eq!(b.kind, ProviderKind::Bitbucket);
        assert_eq!(
            b.url(file("abc", "dir/a.rs", Some(2), Some(4))).unwrap(),
            "https://bitbucket.org/team/repo/src/abc/dir/a.rs#a.rs-2:4"
        );
        let s = p("https://bitbucket.corp.example/scm/PROJ/repo.git");
        assert_eq!(s.kind, ProviderKind::BitbucketServer);
        assert_eq!(s.base_url(), "https://bitbucket.corp.example/projects/PROJ/repos/repo");
        let ssh = p("ssh://git@bitbucket.corp.example:7999/proj/repo.git");
        assert_eq!(ssh.base_url(), "https://bitbucket.corp.example/projects/proj/repos/repo");
        let user = p("https://git.example.com/scm/~jdoe/repo.git");
        assert_eq!(user.base_url(), "https://git.example.com/users/jdoe/repos/repo");
        assert_eq!(
            s.url(file("abc", "a.rs", Some(3), Some(7))).unwrap(),
            "https://bitbucket.corp.example/projects/PROJ/repos/repo/browse/a.rs?at=abc#3-7"
        );
    }

    #[test]
    fn custom_templates() {
        let cfg = RemoteConfig {
            kind: "Custom".into(),
            domain: Some("git.example.com".into()),
            urls: Some(CustomUrls {
                commit: Some("https://${repo}/commit/${id}".into()),
                file_range: Some("https://${repo}/blob/${id}/${file}#L${start}-L${end}".into()),
                file: Some("https://${repo}/blob/${id}/${file_encoded}".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let c = match_provider("git@git.example.com:a/b.git", &[cfg]).unwrap();
        assert_eq!(c.kind, ProviderKind::Custom);
        assert_eq!(c.url(Resource::Commit { sha: "1" }).unwrap(), "https://git.example.com/a/b/commit/1");
        assert_eq!(
            c.url(file("1", "x/y.rs", Some(2), Some(3))).unwrap(),
            "https://git.example.com/a/b/blob/1/x/y.rs#L2-L3"
        );
        assert_eq!(
            c.url(file("1", "x/y.rs", None, None)).unwrap(),
            "https://git.example.com/a/b/blob/1/x%2Fy.rs"
        );
        assert_eq!(c.url(Resource::Branch { branch: "m" }), None);
    }

    #[test]
    fn regex_config() {
        let cfg = RemoteConfig {
            kind: "GitHub".into(),
            regex: Some(r"^git@(ghe\.corp):(.+)$".into()),
            ..Default::default()
        };
        let g = match_provider("git@ghe.corp:o/r.git", &[cfg]).unwrap();
        assert_eq!(g.kind, ProviderKind::GitHub);
        assert_eq!(g.base_url(), "https://ghe.corp/o/r");
    }

    #[test]
    fn unknown_host() {
        assert!(match_provider("https://example.org/o/r.git", &[]).is_none());
    }

    #[test]
    fn gitea_forgejo_codeberg() {
        let c = p("git@codeberg.org:owner/repo.git");
        assert_eq!((c.kind, c.name.as_str()), (ProviderKind::Gitea, "Codeberg"));
        assert_eq!(
            c.url(file("abc", "a b.rs", Some(2), Some(4))).unwrap(),
            "https://codeberg.org/owner/repo/src/commit/abc/a%20b.rs#L2-L4"
        );
        assert_eq!(
            c.url(Resource::Branch { branch: "feat/x" }).unwrap(),
            "https://codeberg.org/owner/repo/src/branch/feat/x"
        );
        assert_eq!(
            c.url(Resource::CreatePullRequest { base: "main", head: "f" }).unwrap(),
            "https://codeberg.org/owner/repo/compare/main...f"
        );
        assert_eq!(p("https://gitea.corp.example/o/r").name, "Gitea");
        assert_eq!(p("https://forgejo.corp.example/o/r").name, "Forgejo");
        assert!(c.kind.has_zed_permalinks());
    }

    #[test]
    fn gerrit_and_googlesource() {
        let g = p("ssh://jdoe@review.gerrithub.io:29418/owner/repo");
        assert_eq!(g.kind, ProviderKind::Gerrit);
        assert_eq!(g.url(Resource::Commit { sha: "abc" }).unwrap(), "https://review.gerrithub.io/q/abc");
        assert_eq!(
            g.url(file("abc", "x/y.c", Some(5), Some(9))).unwrap(),
            "https://review.gerrithub.io/plugins/gitiles/owner/repo/+/abc/x/y.c#5"
        );
        assert_eq!(g.url(Resource::CreatePullRequest { base: "main", head: "f" }), None);
        assert_eq!(p("https://review.gerrithub.io/a/owner/repo").path, "owner/repo");

        let s = p("https://chromium.googlesource.com/a/chromium/src.git");
        assert_eq!(s.kind, ProviderKind::GoogleSource);
        assert_eq!(s.url(Resource::Commit { sha: "abc" }).unwrap(), "https://chromium.googlesource.com/chromium/src/+/abc");
        assert_eq!(
            s.url(Resource::Compare { base: "main", head: "dev" }).unwrap(),
            "https://chromium.googlesource.com/chromium/src/+log/main..dev"
        );
        assert!(!s.kind.has_zed_permalinks());
    }
}
