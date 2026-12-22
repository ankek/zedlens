# ZedLens

**Git insight for the [Zed](https://zed.dev) editor.** See who changed a line, when and why, trace a line or file back through history, compare your branch with `main`, find the hotspots in a codebase, and keep track of the pull requests that need you, without leaving the editor.

ZedLens adds what Zed's built-in Git support doesn't have, and leaves the rest to Zed.

> **Status:** early release. Please report anything that doesn't behave as described.

**Contents:** [Features](#features) · [Install](#install) · [Getting started](#getting-started) · [Actions](#actions) · [Host integrations](#host-integrations) · [Configuration](#configuration) · [Troubleshooting](#troubleshooting) · [Privacy](#privacy-and-security) · [Limitations](#known-limitations) · [License](#license)

---

## Features

### Who changed this line, and why
- **Hover any committed line** to see the commit, its author, how long ago, a *hot*/*cold* badge showing how recent the change is compared with the rest of the file, and a link to the commit on your Git host.
- Below that, the **diff that introduced the line**, so you can see what it replaced.
- With [host integrations](#host-integrations) on, the hover also shows **the pull request the commit came from** (`via #42 Fix login · merged`) and the **titles of issues** it mentions.
- Issue and pull-request references such as `#123`, `!45`, `AB#7`, `PR 12` or your own `JIRA-7` become **links**.

### Authorship at a glance
- **Code lenses** above the file and above each larger block (function, class, section) show the most recent change (`Alice, 3 days ago`) and who wrote it (`3 authors (Alice and others)`).
- Click the authors lens of a block to see that block's history. Click the recent-change lens to open the commit on your host.

### History of a line, file or branch
- **Line History:** every commit that changed the current line or selection, newest first, each with its message and diff. It follows renames and takes your unsaved edits into account.
- **File Timeline:** every commit to the file with lines added and removed, a monthly activity chart, and how much each author contributed.
- **File revisions:** open the file as it was in a commit, or just before it; show what a commit changed in the file; diff the file against the default branch.
- **Branch Comparison:** how far your branch is ahead of and behind the default branch, the commits on each side, and the files changed since they split.

### The repository as a whole
- **Hotspots:** the files and folders that change most often and most recently. Good places to look for bugs or to start a refactoring.
- **Contributors:** who has committed, how much, and how active each person has been recently.

### Pull requests and issues
- **Launchpad:** your open pull requests, grouped by what needs doing: *needs your review*, *changes requested*, *CI failing*, *has conflicts*, *ready to merge*, *waiting for review*, *assigned to you*, *drafts*. Also lists the issues assigned to you.
- **Start Review:** check out a pull request into a local branch, or into a separate worktree.
- **Start Work:** create a branch, or a worktree, for an issue.

### Patches
- **Create** a patch from a commit, from all the commits on your branch, or from uncommitted changes.
- **Apply** a `.patch` or `.diff` file. It's checked first, and applied with a three-way merge if needed, or as commits.
- **Share** a patch as a secret GitHub gist or a private GitLab snippet.

### Several repositories
- **Repository groups:** list related repositories once in your settings. ZedLens then shows the branch, ahead/behind, uncommitted changes and last fetch of each, fetches them all at once, and builds a Launchpad across all of them.

### Links to your Git host
- Open or copy links to a line, file, commit, branch or comparison, and start a new pull request, on **GitHub**, **GitLab**, **Bitbucket** (Cloud and Server/Data Center), **Azure DevOps**, **Gitee**, **Gitea**, **Forgejo**, **Codeberg**, **Gerrit** and **Google Source**, self-hosted servers included.
- Any other host works with your own URL templates.

### What ZedLens leaves to Zed

Zed already does these well, so ZedLens doesn't duplicate them:

| You want to… | Use Zed's |
|---|---|
| See who last changed the current line | inline blame (`git.inline_blame`) |
| See blame for the whole file | `git: blame` |
| Look at a commit | the commit view (from blame or the Git Graph) |
| Browse the commit graph, file history, or search commits | the Git Graph |
| See your uncommitted changes | gutter diff hunks and `git: diff` |
| Copy a permalink on GitHub, GitLab, Bitbucket Cloud, Gitea, Codeberg… | `editor: copy permalink to line` |
| Commit, push, pull, stash, switch branches or worktrees, resolve conflicts | the Git panel and its pickers |

---

## Install

**You need:**
- Zed 1.21 or newer;
- `git` on your `PATH` (on Windows, [Git for Windows](https://git-scm.com/download/win)).

**To install:**
1. Open the Extensions page (`zed: extensions`), search for **ZedLens**, and click **Install**.
2. Open any file in a Git repository. The first time, ZedLens downloads its language server, `lens-lsp`, for your platform (Windows, macOS or Linux, x86-64 or ARM64). You'll see progress in the status bar.
3. Turn on code lenses in your settings (`zed: open settings file`):
   ```jsonc
   { "code_lens": "on" }
   ```

**Remote projects and WSL.** The language server runs where the project is: on the remote machine, or inside WSL. `git` must be installed there. If the automatic download doesn't work there, install `lens-lsp` on that machine's `PATH` (see below).

**Offline or locked-down machines.** Put a `lens-lsp` binary on your `PATH`, or point ZedLens at it:
```jsonc
{ "lsp": { "lens-lsp": { "binary": { "path": "C:\\tools\\lens-lsp.exe" } } } }
```
Prebuilt binaries are attached to this repository's GitHub Releases. You can also [build from source](#building-from-source).

---

## Getting started

Open a file in a Git repository, then:

- **Hover** over a line of code: the ZedLens section shows who changed it and the diff that introduced it.
- **Look above the file and above functions** for the code lenses. Click them.
- **Press `ctrl-.`** (`cmd-.` on macOS) to open the code-action menu. Every ZedLens action starts with `ZedLens:`. Select some lines first to act on that range.

### Reports

Line History, File Timeline, Branch Comparison, Hotspots, Contributors, Launchpad and Repository Groups open as Markdown documents.
- Run **`markdown: open preview`** to read a report with clickable links.
- In the report itself, put the cursor on a row and press **`ctrl-.`** for actions on that row's commit, file, pull request, issue or repository. For example: open the file as it was in that commit, start reviewing that pull request, or fetch that repository.
- Reports are temporary files. Run the action again to refresh one.

---

## Actions

All actions are in the `ctrl-.` menu. Which ones appear depends on the line, the file and the repository.

| Action | What it does |
|---|---|
| **Copy SHA** · **Copy Commit Message** | Copies them for the commit that last changed the line |
| **Open Commit on …** | Opens that commit on your Git host |
| **Show Line History** / **Show History of Lines …** | Every commit that changed the line or selection |
| **Show File Timeline** | The file's commits, activity chart and authors |
| **Show File Authors** | Who wrote how much of the current file |
| **Show File Changes in …** | What the line's commit changed in this file |
| **Open File at Revision …** · **Open File Before …** | The file as it was in that commit, or just before it (read-only) |
| **Diff File with …** | The file compared with the point where your branch left the default branch |
| **Show Branch Comparison** | Your branch against the default branch |
| **Show Repository Hotspots** · **Show Contributors** | Repository-wide reports |
| **Open Line / File / Branch / Comparison on …**, **Copy Remote URL**, **Create Pull Request on …** | Links to your Git host. Line and file links are offered for hosts Zed's own permalinks don't cover |
| **Create Patch from Commit / Branch / Uncommitted Changes** | Saves a patch file and opens it |
| **Apply Patch to …** · **Share Patch as …** | In an open `.patch` or `.diff` file |
| **Show Launchpad** · **Show Launchpad for Group …** | Your pull requests and issues (needs [host integrations](#host-integrations)) |
| **Start Review of #N** · **Start Work on #N** | On Launchpad rows |
| **Show Repository Groups** · **Fetch …** | When [`repositoryGroups`](#configuration) is set |

### Actions that change your repository

Start Review, Start Work, Apply Patch, Fetch and Share Patch change your repository or upload something. Each of them:
- **asks first**, in a prompt that says exactly what will happen, with a **Cancel** button;
- runs in the background with a progress indicator, so the editor stays responsive;
- writes every git command it runs to the language-server log;
- **never** forces, resets, rebases, deletes or rewrites history. If a branch already exists, you're offered a switch to it instead.

---

## Host integrations

Off by default, because they contact your Git host. Turn them on in your settings:

```jsonc
{ "lsp": { "lens-lsp": { "settings": { "integrations": { "enabled": true } } } } }
```

They add:
- the pull request and issue titles in the hover;
- the Launchpad, and Start Review / Start Work;
- sharing patches.

### Tokens

ZedLens uses the token you already have, from an environment variable or your host's command-line tool:

| Host | Token, first one found | Works with |
|---|---|---|
| GitHub | `GITHUB_TOKEN`, `GH_TOKEN`, or `gh auth login` | everything; public repositories work without a token for hovers |
| GitHub Enterprise | `GH_ENTERPRISE_TOKEN`, `GITHUB_ENTERPRISE_TOKEN`, or `gh auth login --hostname …` | everything |
| GitLab | `GITLAB_TOKEN`, or `glab auth login` | everything; patches are shared as snippets |
| Azure DevOps | `AZURE_DEVOPS_EXT_PAT`, `AZURE_DEVOPS_PAT`, or `az login` (cloud only) | pull requests, work items, Launchpad |
| Bitbucket Cloud | `BITBUCKET_TOKEN` (an access token, or `user:app-password`) | pull requests, issues, Launchpad |
| Bitbucket Server / Data Center | `BITBUCKET_SERVER_TOKEN` (an HTTP access token) | pull requests, Launchpad |
| Gitea, Forgejo | `GITEA_TOKEN`, `FORGEJO_TOKEN` | pull requests, issues, Launchpad |
| Codeberg | `CODEBERG_TOKEN` | pull requests, issues, Launchpad |
| Gitee | `GITEE_TOKEN` | issues, pull requests, Launchpad (Gitee can't look up the pull request for a commit) |

Zed starts the language server with your shell's environment. After setting a token, run `editor: restart language server`.

### Self-hosted servers

ZedLens recognises many self-hosted servers by name, for example a domain containing "gitlab" or "gitea". A repository you clone could therefore point anywhere, so tokens are only sent where you've said they may go:
- **Public sites** (github.com, gitlab.com, bitbucket.org, codeberg.org, gitee.com, Azure DevOps) get the variables above.
- **Your own server** gets a token only once you list it:
  ```jsonc
  "integrations": {
    "enabled": true,
    "gitlab": { "domains": ["gitlab.corp.example"] },                       // uses GITLAB_TOKEN
    "gitea":  { "domains": ["git.corp.example"], "tokenEnv": "CORP_GIT_TOKEN" }
  }
  ```
  An entry in `remotes` (see [Configuration](#configuration)) counts as listing the server too.
- `gh` and `glab` keep a separate token per server, so they're used for any server they know.

---

## Configuration

All settings are optional and go under `lsp.lens-lsp.settings` in Zed's `settings.json`. Changes apply immediately.

### Common changes

**Fewer lenses.** Only the file-level lenses, no per-block ones:
```jsonc
"codeLens": { "blocks": false }
```

**A different lens format:**
```jsonc
"codeLens": { "recentChangeFormat": "${author|20?} · ${agoOrDate} · ${message|40?}" }
```

**Absolute dates:**
```jsonc
"dates": { "style": "absolute", "format": "%Y-%m-%d" }
```

**Links for your issue tracker:**
```jsonc
"autolinks": [{ "prefix": "JIRA-", "url": "https://jira.example.com/browse/JIRA-<num>", "ignoreCase": true }]
```

**A self-hosted server with an unusual name.** Here a GitLab server at `code.corp.example`:
```jsonc
"remotes": [{ "type": "GitLab", "domain": "code.corp.example" }]
```
Also add it to Zed's `git_hosting_providers` setting so Zed's own permalinks work there.

**A host ZedLens doesn't know:**
```jsonc
"remotes": [{
  "type": "Custom", "domain": "git.example.com",
  "urls": {
    "commit": "https://${repo}/commit/${id}",
    "fileRange": "https://${repo}/blob/${id}/${file}#L${start}-L${end}"
  }
}]
```

**A shorter `ctrl-.` menu.** Hide whole groups of actions:
```jsonc
"codeActions": { "remote": true, "history": true, "repository": false, "workflow": false }
```

**Repository groups:**
```jsonc
"repositoryGroups": { "backend": ["C:/src/api", "C:/src/worker"] }
```

### All settings

```jsonc
{
  "code_lens": "on",                  // Zed setting: shows ZedLens's lenses
  "lsp": {
    "lens-lsp": {
      "binary": { "path": null, "arguments": [] },
      "settings": {
        "git": { "path": null, "ignoreWhitespace": false, "customBlameArgs": [] },
        "blame": { "sizeThresholdAfterEdit": 5000 },   // larger unsaved files pause blame until saved
        "hovers": {
          "enabled": true,
          "details": false,       // full message and absolute date (Zed's inline blame shows these)
          "changes": true,        // the diff that introduced the line
          "maxDiffLines": 20,
          "age": true             // hot/cold badge
        },
        "heatmap": { "ageThresholdDays": 90 },          // changes newer than this are "hot"
        "codeLens": {
          "enabled": true,
          "recentChange": true,
          "recentChangeFormat": "${author}, ${agoOrDate}",
          "authors": true,
          "blocks": true,
          "minBlockLines": 10
        },
        "codeActions": { "remote": true, "history": true, "repository": true, "workflow": true },
        "lineHistory": { "maxCommits": 50, "maxDiffLines": 60 },
        "fileTimeline": { "maxCommits": 300 },
        "comparison": { "maxCommits": 200, "maxFiles": 300 },
        "hotspots": { "window": "6 months", "maxCommits": 2000, "top": 50 },   // window: any `git log --since` value
        "integrations": {
          "enabled": false,
          "hovers": true,
          "hoverWaitMs": 400,     // longer lookups show up on the next hover
          "timeoutMs": 10000,
          // Per host: "tokenEnv" = env var to read, "domains" = your servers that may get it,
          // "useCli" = allow gh / glab / az.
          "github": { "tokenEnv": null, "useCli": true, "domains": [] },
          "gitlab": { "tokenEnv": null, "useCli": true, "domains": [] },
          "azureDevOps": { "tokenEnv": null, "useCli": true, "domains": [] },
          "bitbucket": { "tokenEnv": null },
          "bitbucketServer": { "tokenEnv": null, "domains": [] },
          "gitea": { "tokenEnv": null, "domains": [] },
          "gitee": { "tokenEnv": null }
        },
        "startWork": {
          "branchTemplate": "${prefix}/${id}-${slug}",
          "prefix": "feature",
          "reviewBranchTemplate": "review/${id}-${slug}",   // also ${source}
          "worktreeDirectory": null                         // default: next to the repository, in "worktrees"
        },
        "patches": { "directory": null },                   // default: the system temp folder
        "repositoryGroups": {},
        "autolinks": [],
        "dates": { "style": "relative", "format": "%Y-%m-%d %H:%M" },
        "remotes": []
      }
    }
  }
}
```

**Lens format tokens:**
- tokens: `author`, `authorNotYou`, `authorFirst`, `authorLast`, `email`, `ago`, `agoOrDate`, `agoOrDateShort`, `agoAndDate`, `date`, `committerAgo`, `committerDate`, `message`, `summary`, `id` (short SHA), `sha`;
- `${token|50?}` cuts the value to 50 characters with an ellipsis, and `${token|14-}` cuts and pads it;
- `${'prefix'token'suffix'}` or `${author, }` add text only when the token has a value.

**`remotes` types:** `GitHub`, `GitLab`, `Gitee`, `Bitbucket`, `BitbucketServer`, `AzureDevOps`, `Gitea` (also Forgejo), `Gerrit`, `GoogleSource`, `Custom`.
- Each entry is `{ "type", "domain" or "regex", "protocol", "name", "urls" }`.
- `Custom` needs `urls`, with any of these keys: `commit`, `branch`, `file`, `fileInBranch`, `fileInCommit`, `fileLine`, `fileRange`, `comparison`, `createPullRequest`.
- Templates can use `${repo}`, `${repoBase}`, `${repoPath}`, `${id}`, `${branch}`, `${file}`, `${line}`, `${start}`, `${end}`, `${base}`, `${head}`, and `_encoded` variants of each.

**Built-in autolinks:**
- GitHub `#N`, `GH-N`; GitLab `#N`, `!N`; Gitea `#N`; Gitee `#ID`, `!N`;
- Bitbucket `issue #N`, `pull request #N`;
- Azure DevOps `#N`, `AB#N` (work items) and `PR N`.

Your own `autolinks` entries take priority.

**Default branch.** Branch Comparison, "Diff File with …", "Create Patch from Branch" and Start Work compare against the remote's default branch (e.g. `origin/main`). If ZedLens picks the wrong one, run `git remote set-head origin --auto`.

---

## Troubleshooting

**Nothing from ZedLens appears.**
- The file must be inside a Git repository, and `git` must be on your `PATH`.
- For lenses, `"code_lens": "on"` must be set.
- Check the language-server log: `dev: open language server logs`, then pick **ZedLens**.

**"Could not find `lens-lsp`" or the download fails.**
- Behind a proxy, set `HTTPS_PROXY` before starting Zed.
- Or install the binary yourself and set `lsp.lens-lsp.binary.path` (see [Install](#install)).

**Integrations say "no … token".**
- Set the variable for your host (see [Tokens](#tokens)), then run `editor: restart language server`.
- For your own server, also list it in `domains`.

**Every line shows as uncommitted (WSL, repository under `/mnt/c`).**
- Git for Windows checks files out with Windows line endings, and Git inside WSL doesn't know that. ZedLens handles it for its own blame.
- To fix it for your own `git` commands too, run `git config core.autocrlf true` in that repository, or keep the project on the WSL file system.

**Copy actions show the text in a notification instead of copying it.** There's no clipboard where the language server runs (an SSH remote or a headless WSL). Copy the text from the notification.

**A report doesn't show clickable links.** Open it with `markdown: open preview`.

**Anything else:** the log shows every git command and error. Please include it when you report a problem.

---

## Privacy and security

- **No telemetry.** ZedLens doesn't collect or send usage data.
- **Network access** happens only:
  - for the one-time download of the language server;
  - when you open a link;
  - with host integrations on, to your own repository's Git host;
  - when you share a patch, and only after you confirm.
- **Tokens** are read from your environment or your host's CLI. They're kept in memory only, never written to disk or logged, sent only over HTTPS, and only to servers you've allowed.
- **Certificates:** HTTPS uses your operating system's certificate store, so corporate certificate authorities work.
- **Your code stays local.** Git runs on your machine; nothing is uploaded except a patch you explicitly share.

---

## Known limitations

- **Integrations:** GitHub's have been checked against the live service. The GitLab, Azure DevOps, Bitbucket, Gitea and Gitee integrations follow those hosts' API documentation but haven't been tried against every server version. Please report anything that doesn't match.
- **Unverified links:** some Gitee links, Bitbucket's "create pull request" link, Azure DevOps line ranges and Gerrit's file links haven't been confirmed on live servers.
- **Block lenses** are placed by indentation, not by language symbols, so they can occasionally sit at an odd place.
- **Start Work** needs an issue from the Launchpad, because Zed doesn't let extensions ask you to type an issue number.
- **Not planned:** AI features, and anything that needs an account with a third-party service.

---

## Building from source

You need Rust (rustup) and `git`. On Windows you also need the Visual Studio C++ Build Tools. On Linux you also need `pkg-config` and `libssl-dev`.

```sh
cargo install --path lsp --locked        # installs lens-lsp into ~/.cargo/bin
```

Then, in Zed, run `zed: install dev extension` and choose this folder. Zed compiles the extension part itself; it needs `rustup` on its `PATH`.

---

## License

GNU General Public License v3.0. See [`LICENSE`](LICENSE). Parts derived from GitLens keep their MIT licence notice in [`THIRD_PARTY_NOTICES`](THIRD_PARTY_NOTICES).
