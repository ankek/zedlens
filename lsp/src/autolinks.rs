//! Autolinks: issue/PR references such as `#123`, `!45` or `JIRA-7` in commit
//! messages, turned into links.
//!
//! Matching follows GitLens's MIT `packages/git/src/utils/autolink.utils.ts`:
//! `(^|\s|\(|\[|\{)(<prefix>(\d+|\w+))\b`, with `<num>` in the URL replaced by the
//! reference. Built-in links come from the repository's hosting provider; the
//! user's `autolinks` setting adds more (and wins on overlaps).

use regex::Regex;
use serde::Deserialize;

use crate::remotes::{ProviderKind, RemoteProvider};

/// One entry of the `autolinks` setting (same shape as `gitlens.autolinks`).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct AutolinkConfig {
    pub prefix: String,
    /// Target URL; `<num>` is replaced with the reference.
    pub url: String,
    /// Optional link title; `<num>` is replaced too.
    pub title: Option<String>,
    /// Match `\w+` instead of `\d+` after the prefix.
    pub alphanumeric: bool,
    pub ignore_case: bool,
}

/// What a built-in autolink refers to on the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RefKind {
    Issue,
    PullRequest,
    /// Azure Boards work item.
    WorkItem,
}

#[derive(Clone, Debug)]
pub struct Autolink {
    re: Regex,
    url: String,
    title: Option<String>,
    /// Set for the host's own references (which integrations can look up).
    kind: Option<RefKind>,
}

impl Autolink {
    fn new(prefix: &str, url: &str, title: Option<&str>, alphanumeric: bool, ignore_case: bool) -> Option<Autolink> {
        if prefix.is_empty() || url.is_empty() {
            return None;
        }
        let num = if alphanumeric { r"\w+" } else { r"\d+" };
        let flags = if ignore_case { "(?i)" } else { "" };
        let re = Regex::new(&format!(r"{flags}(?:^|\s|\(|\[|\{{)({}({num}))\b", regex::escape(prefix))).ok()?;
        Some(Autolink {
            re,
            url: url.to_string(),
            title: title.map(str::to_string),
            kind: None,
        })
    }
}

/// The host's own references in `text` (`(kind, id)`, first occurrence order,
/// no duplicates). User-defined autolinks are not included.
pub fn references(text: &str, links: &[Autolink]) -> Vec<(RefKind, String)> {
    let mut found: Vec<(usize, RefKind, String)> = Vec::new();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for link in links {
        for caps in link.re.captures_iter(text) {
            let (Some(whole), Some(num)) = (caps.get(1), caps.get(2)) else {
                continue;
            };
            if spans.iter().any(|(s, e)| whole.start() < *e && *s < whole.end()) {
                continue;
            }
            spans.push((whole.start(), whole.end()));
            if let Some(kind) = link.kind {
                if !found.iter().any(|(_, k, id)| *k == kind && id == num.as_str()) {
                    found.push((whole.start(), kind, num.as_str().to_string()));
                }
            }
        }
    }
    found.sort_by_key(|f| f.0);
    found.into_iter().map(|(_, k, id)| (k, id)).collect()
}

/// Built-in links for the provider, then the user's (user entries are tried first).
pub fn compile(provider: Option<&RemoteProvider>, user: &[AutolinkConfig]) -> Vec<Autolink> {
    let mut links: Vec<Autolink> = user
        .iter()
        .filter_map(|c| Autolink::new(&c.prefix, &c.url, c.title.as_deref(), c.alphanumeric, c.ignore_case))
        .collect();
    if let Some(p) = provider {
        links.extend(builtins(p));
    }
    links
}

fn builtins(p: &RemoteProvider) -> Vec<Autolink> {
    use RefKind::*;
    let base = p.base_url();
    let defs: Vec<(&str, String, bool, bool, RefKind)> = match p.kind {
        ProviderKind::GitHub => vec![
            ("#", format!("{base}/issues/<num>"), false, false, Issue),
            ("gh-", format!("{base}/issues/<num>"), false, true, Issue),
        ],
        ProviderKind::GitLab => vec![
            ("#", format!("{base}/-/issues/<num>"), false, false, Issue),
            ("!", format!("{base}/-/merge_requests/<num>"), false, false, PullRequest),
        ],
        ProviderKind::Gitea => vec![("#", format!("{base}/issues/<num>"), false, false, Issue)],
        // Gitee issue ids are alphanumeric (`#I4ABCD`); pull requests are `!N`.
        ProviderKind::Gitee => vec![
            ("#", format!("{base}/issues/<num>"), true, false, Issue),
            ("!", format!("{base}/pulls/<num>"), false, false, PullRequest),
        ],
        ProviderKind::Bitbucket => vec![
            ("issue #", format!("{base}/issues/<num>"), false, true, Issue),
            ("pull request #", format!("{base}/pull-requests/<num>"), false, true, PullRequest),
        ],
        ProviderKind::BitbucketServer => {
            vec![("pull request #", format!("{base}/pull-requests/<num>"), false, true, PullRequest)]
        }
        ProviderKind::AzureDevOps => {
            let mut v = vec![("PR ", format!("{base}/pullrequest/<num>"), false, false, PullRequest)];
            // Work items live at the project level: `<org>/<project>/_workitems/edit/N`.
            if let Some((project, _)) = p.path.split_once("/_git/") {
                let items = format!("{}://{}/{project}/_workitems/edit/<num>", p.protocol, p.domain);
                v.push(("AB#", items.clone(), false, false, WorkItem));
                v.push(("#", items, false, false, WorkItem));
            }
            v
        }
        ProviderKind::Gerrit | ProviderKind::GoogleSource | ProviderKind::Custom => vec![],
    };
    defs.into_iter()
        .filter_map(|(prefix, url, alnum, icase, kind)| {
            Autolink::new(prefix, &url, None, alnum, icase).map(|mut l| {
                l.kind = Some(kind);
                l
            })
        })
        .collect()
}

/// Renders `text` with every autolink as a Markdown link; the rest goes through
/// `escape`. Earlier matches win; overlapping later ones are dropped.
pub fn render(text: &str, links: &[Autolink], escape: impl Fn(&str) -> String) -> String {
    // (start, end, url, title)
    let mut found: Vec<(usize, usize, String, Option<String>)> = Vec::new();
    for link in links {
        for caps in link.re.captures_iter(text) {
            let (Some(whole), Some(num)) = (caps.get(1), caps.get(2)) else {
                continue;
            };
            if found.iter().any(|(s, e, _, _)| whole.start() < *e && *s < whole.end()) {
                continue;
            }
            let url = link.url.replace("<num>", num.as_str());
            let title = link.title.as_ref().map(|t| t.replace("<num>", num.as_str()));
            found.push((whole.start(), whole.end(), url, title));
        }
    }
    if found.is_empty() {
        return escape(text);
    }
    found.sort_by_key(|f| f.0);
    let mut out = String::new();
    let mut at = 0;
    for (start, end, url, title) in found {
        out.push_str(&escape(&text[at..start]));
        let url = url.replace(' ', "%20").replace('(', "%28").replace(')', "%29");
        match title {
            Some(t) => out.push_str(&format!("[{}]({url} \"{}\")", escape(&text[start..end]), t.replace('"', "'"))),
            None => out.push_str(&format!("[{}]({url})", escape(&text[start..end]))),
        }
        at = end;
    }
    out.push_str(&escape(&text[at..]));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::md;
    use crate::remotes::match_provider;

    fn links(remote: &str, user: &[AutolinkConfig]) -> Vec<Autolink> {
        compile(match_provider(remote, &[]).as_ref(), user)
    }

    #[test]
    fn github_and_gitlab_builtins() {
        let gh = links("git@github.com:o/r.git", &[]);
        assert_eq!(
            md::text("Fix #12 (and GH-3), not a#4", &gh),
            "Fix [\\#12](https://github.com/o/r/issues/12) (and [GH-3](https://github.com/o/r/issues/3)), not a\\#4"
        );
        let gl = links("https://gitlab.com/g/r.git", &[]);
        assert_eq!(
            md::text("See !7 and #8", &gl),
            "See [!7](https://gitlab.com/g/r/-/merge_requests/7) and [\\#8](https://gitlab.com/g/r/-/issues/8)"
        );
    }

    #[test]
    fn azure_gitee_and_user_links() {
        let az = links("https://dev.azure.com/org/proj/_git/repo", &[]);
        assert_eq!(
            md::text("Merged PR 42: fix AB#7", &az),
            "Merged [PR 42](https://dev.azure.com/org/proj/_git/repo/pullrequest/42): fix [AB\\#7](https://dev.azure.com/org/proj/_workitems/edit/7)"
        );
        let ge = links("git@gitee.com:o/r.git", &[]);
        assert_eq!(md::text("#I4ABCD", &ge), "[\\#I4ABCD](https://gitee.com/o/r/issues/I4ABCD)");

        let jira = AutolinkConfig {
            prefix: "JIRA-".into(),
            url: "https://jira.example.com/browse/JIRA-<num>".into(),
            title: Some("Jira <num>".into()),
            ignore_case: true,
            ..Default::default()
        };
        let user = links("https://example.org/o/r", &[jira]);
        assert_eq!(
            md::text("[jira-5] done", &user),
            "\\[[jira-5](https://jira.example.com/browse/JIRA-5 \"Jira 5\")\\] done"
        );
        assert_eq!(md::text("no refs *here*", &user), "no refs \\*here\\*");
        assert!(references("JIRA-5", &user).is_empty());
    }

    #[test]
    fn host_references() {
        let gl = links("https://gitlab.com/g/r.git", &[]);
        assert_eq!(
            references("Fix #8, see !7 and #8 again", &gl),
            vec![(RefKind::Issue, "8".to_string()), (RefKind::PullRequest, "7".to_string())]
        );
        let az = links("https://dev.azure.com/org/proj/_git/repo", &[]);
        assert_eq!(
            references("Merged PR 42: fix AB#7", &az),
            vec![(RefKind::PullRequest, "42".to_string()), (RefKind::WorkItem, "7".to_string())]
        );
    }
}
