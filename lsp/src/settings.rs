//! `lsp.lens-lsp.settings` schema.
//!
//! There is no `currentLine` (inline blame) section: Zed's `git.inline_blame`
//! already provides that.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

use crate::autolinks::AutolinkConfig;
use crate::format::{DateStyle, DEFAULT_DATE_FORMAT};
use crate::remotes::RemoteConfig;

pub const DEFAULT_RECENT_CHANGE_FORMAT: &str = "${author}, ${agoOrDate}";

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub git: GitSettings,
    pub blame: BlameSettings,
    pub hovers: HoverSettings,
    pub code_lens: CodeLensSettings,
    pub code_actions: CodeActionSettings,
    pub dates: DateSettings,
    pub heatmap: HeatmapSettings,
    pub remotes: Vec<RemoteConfig>,
    pub autolinks: Vec<AutolinkConfig>,
    pub line_history: LineHistorySettings,
    pub file_timeline: FileTimelineSettings,
    pub comparison: ComparisonSettings,
    pub hotspots: HotspotSettings,
    pub integrations: IntegrationSettings,
    pub start_work: StartWorkSettings,
    pub patches: PatchSettings,
    /// Named sets of local repository paths.
    pub repository_groups: BTreeMap<String, Vec<String>>,
}

/// Host integrations (pull requests, issue titles, Launchpad). Off by default.
/// Tokens are read from the environment variable named in `tokenEnv`, or from
/// the host's CLI (`gh`, `glab`, `az`) when `useCli` is set; they are never
/// written anywhere.
#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct IntegrationSettings {
    pub enabled: bool,
    /// "via PR #N" and referenced issue titles in the hover.
    pub hovers: bool,
    /// How long a hover waits for a lookup before showing without it.
    pub hover_wait_ms: u64,
    pub timeout_ms: u64,
    pub github: HostAuth,
    pub gitlab: HostAuth,
    pub azure_dev_ops: HostAuth,
    pub bitbucket: HostAuth,
    pub bitbucket_server: HostAuth,
    pub gitea: HostAuth,
    pub gitee: HostAuth,
}

impl Default for IntegrationSettings {
    fn default() -> Self {
        IntegrationSettings {
            enabled: false,
            hovers: true,
            hover_wait_ms: 400,
            timeout_ms: 10_000,
            github: HostAuth::default(),
            gitlab: HostAuth::default(),
            azure_dev_ops: HostAuth::default(),
            bitbucket: HostAuth::default(),
            bitbucket_server: HostAuth::default(),
            gitea: HostAuth::default(),
            gitee: HostAuth::default(),
        }
    }
}

/// Where a host's token comes from. `None` fields use the host's defaults
/// (e.g. `GITHUB_TOKEN`, and `gh auth token`).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HostAuth {
    pub token_env: Option<String>,
    pub use_cli: Option<bool>,
    /// Self-hosted servers that may receive the env-var token (the public
    /// site, e.g. gitlab.com, always may).
    pub domains: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct StartWorkSettings {
    /// Branch for an issue: `${prefix}`, `${id}`, `${slug}` (from the title).
    pub branch_template: String,
    pub prefix: String,
    /// Branch for reviewing a pull request: `${id}`, `${slug}`, `${source}`.
    pub review_branch_template: String,
    /// Folder for new worktrees; default: `<repository parent>/worktrees`.
    pub worktree_directory: Option<String>,
}

impl Default for StartWorkSettings {
    fn default() -> Self {
        StartWorkSettings {
            branch_template: "${prefix}/${id}-${slug}".into(),
            prefix: "feature".into(),
            review_branch_template: "review/${id}-${slug}".into(),
            worktree_directory: None,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PatchSettings {
    /// Where created patches are saved; default: the system temp folder.
    pub directory: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GitSettings {
    pub path: Option<String>,
    pub ignore_whitespace: bool,
    pub custom_blame_args: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BlameSettings {
    /// Unsaved buffers with more lines than this are not re-blamed.
    pub size_threshold_after_edit: usize,
}

impl Default for BlameSettings {
    fn default() -> Self {
        BlameSettings {
            size_threshold_after_edit: 5000,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HoverSettings {
    pub enabled: bool,
    /// Full commit message and absolute date. Off by default: Zed's inline
    /// blame already shows them.
    pub details: bool,
    /// The diff hunk that introduced the hovered line.
    pub changes: bool,
    pub max_diff_lines: usize,
    /// Hot/cold age badge (heatmap substitute) relative to the rest of the file.
    pub age: bool,
}

impl Default for HoverSettings {
    fn default() -> Self {
        HoverSettings {
            enabled: true,
            details: false,
            changes: true,
            max_diff_lines: 20,
            age: true,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CodeLensSettings {
    pub enabled: bool,
    pub recent_change: bool,
    /// `${token}` template for the recent-change lens title.
    pub recent_change_format: String,
    pub authors: bool,
    /// Lenses above top-level blocks (functions, classes, sections).
    pub blocks: bool,
    /// Blocks shorter than this get no lens.
    pub min_block_lines: usize,
}

impl Default for CodeLensSettings {
    fn default() -> Self {
        CodeLensSettings {
            enabled: true,
            recent_change: true,
            recent_change_format: DEFAULT_RECENT_CHANGE_FORMAT.into(),
            authors: true,
            blocks: true,
            min_block_lines: 10,
        }
    }
}

/// Which groups of code actions appear in the `ctrl-.` menu.
#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CodeActionSettings {
    /// Open/copy links on the remote host, branch, comparison and pull request.
    pub remote: bool,
    /// Line history, file timeline, file revisions and diffs, file authors.
    pub history: bool,
    /// Branch comparison, hotspots and contributors reports.
    pub repository: bool,
    /// Launchpad, patches and repository groups.
    pub workflow: bool,
}

impl Default for CodeActionSettings {
    fn default() -> Self {
        CodeActionSettings {
            remote: true,
            history: true,
            repository: true,
            workflow: true,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HeatmapSettings {
    /// Changes newer than this are "hot", older ones "cold".
    pub age_threshold_days: u32,
}

impl Default for HeatmapSettings {
    fn default() -> Self {
        HeatmapSettings { age_threshold_days: 90 }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LineHistorySettings {
    pub max_commits: usize,
    /// Diff lines shown per commit.
    pub max_diff_lines: usize,
}

impl Default for LineHistorySettings {
    fn default() -> Self {
        LineHistorySettings {
            max_commits: 50,
            max_diff_lines: 60,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FileTimelineSettings {
    pub max_commits: usize,
}

impl Default for FileTimelineSettings {
    fn default() -> Self {
        FileTimelineSettings { max_commits: 300 }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ComparisonSettings {
    pub max_commits: usize,
    pub max_files: usize,
}

impl Default for ComparisonSettings {
    fn default() -> Self {
        ComparisonSettings {
            max_commits: 200,
            max_files: 300,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HotspotSettings {
    /// Any `git log --since` value, e.g. "6 months" or "2026-01-01".
    pub window: String,
    pub max_commits: usize,
    /// Files listed in the report.
    pub top: usize,
}

impl Default for HotspotSettings {
    fn default() -> Self {
        HotspotSettings {
            window: "6 months".into(),
            max_commits: 2000,
            top: 50,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DateSettings {
    pub style: DateStyle,
    pub format: String,
}

impl Default for DateSettings {
    fn default() -> Self {
        DateSettings {
            style: DateStyle::Relative,
            format: DEFAULT_DATE_FORMAT.into(),
        }
    }
}

impl Settings {
    /// Accepts either the settings object itself or `{ "lens-lsp": { … } }`.
    pub fn from_value(v: &Value) -> Result<Settings, String> {
        let v = match v.get("lens-lsp") {
            Some(inner) if inner.is_object() => inner,
            _ => v,
        };
        if v.is_null() {
            return Ok(Settings::default());
        }
        serde_json::from_value(v.clone()).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_and_partial_settings() {
        let s = Settings::from_value(&json!({})).unwrap();
        assert!(s.hovers.enabled);
        assert!(!s.hovers.details);
        assert_eq!(s.blame.size_threshold_after_edit, 5000);
        assert_eq!(s.code_lens.recent_change_format, DEFAULT_RECENT_CHANGE_FORMAT);

        let s = Settings::from_value(&json!({
            "lens-lsp": {
                "codeLens": { "authors": false },
                "hovers": { "details": true },
                "dates": { "style": "absolute" },
                "remotes": [{ "type": "Gitee", "domain": "gitee.example.com" }]
            }
        }))
        .unwrap();
        assert!(!s.code_lens.authors);
        assert!(s.code_lens.recent_change);
        assert!(s.hovers.details);
        assert_eq!(s.dates.style, DateStyle::Absolute);
        assert_eq!(s.remotes[0].kind, "Gitee");
        assert!(Settings::from_value(&Value::Null).is_ok());

        let s = Settings::from_value(&json!({
            "autolinks": [{ "prefix": "JIRA-", "url": "https://j/<num>", "ignoreCase": true }],
            "hotspots": { "window": "1 year" },
            "codeActions": { "repository": false }
        }))
        .unwrap();
        assert!(s.autolinks[0].ignore_case);
        assert_eq!((s.hotspots.window.as_str(), s.hotspots.max_commits), ("1 year", 2000));
        assert!(!s.code_actions.repository && s.code_actions.remote);
        assert_eq!(s.code_lens.min_block_lines, 10);

        let s = Settings::from_value(&json!({
            "integrations": { "enabled": true, "github": { "useCli": false } },
            "repositoryGroups": { "backend": ["C:/src/api", "C:/src/worker"] }
        }))
        .unwrap();
        assert!(s.integrations.enabled && s.integrations.hovers);
        assert_eq!(s.integrations.github.use_cli, Some(false));
        assert_eq!(s.integrations.github.token_env, None);
        assert_eq!(s.repository_groups["backend"].len(), 2);
        assert_eq!(s.start_work.prefix, "feature");
    }
}
