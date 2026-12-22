//! ZedLens WASM shim.
//!
//! WASM extensions only run inside hook calls, so all real logic lives in the
//! native `lens-lsp` binary. This shim only finds or downloads that binary and
//! forwards the user's `lsp.lens-lsp.settings` to it.

use std::fs;

use zed_extension_api::{self as zed, serde_json, settings::LspSettings, LanguageServerId, Result};

/// Key of `[language_servers.lens-lsp]` in extension.toml and of `lsp.lens-lsp` in Zed settings.
const SERVER_NAME: &str = "lens-lsp";
const BINARY_NAME: &str = "lens-lsp";
/// GitHub repository whose releases hold prebuilt `lens-lsp` archives.
const RELEASE_REPO: &str = "ankek/zedlens";

struct ZedLens {
    cached_binary_path: Option<String>,
}

impl ZedLens {
    fn binary(&mut self, id: &LanguageServerId, worktree: &zed::Worktree) -> Result<(String, Vec<String>)> {
        // 1. Explicit user override: `lsp.lens-lsp.binary.path`.
        let binary_settings = LspSettings::for_worktree(SERVER_NAME, worktree)
            .ok()
            .and_then(|s| s.binary);
        let user_args = binary_settings
            .as_ref()
            .and_then(|b| b.arguments.clone())
            .unwrap_or_default();
        if let Some(path) = binary_settings.and_then(|b| b.path) {
            return Ok((path, user_args));
        }

        // 2. On $PATH (e.g. `cargo install --path lsp`).
        if let Some(path) = worktree.which(BINARY_NAME) {
            return Ok((path, user_args));
        }

        // 3. Previously downloaded copy.
        if let Some(path) = &self.cached_binary_path {
            if fs::metadata(path).map(|m| m.is_file()).unwrap_or(false) {
                return Ok((path.clone(), user_args));
            }
        }

        // 4. Download from GitHub Releases.
        let path = self.download(id).map_err(|e| {
            format!(
                "ZedLens: could not find `{BINARY_NAME}`. Install it with `cargo install --path lsp` \
                 or set `lsp.lens-lsp.binary.path`. Download failed: {e}"
            )
        })?;
        self.cached_binary_path = Some(path.clone());
        Ok((path, user_args))
    }

    fn download(&self, id: &LanguageServerId) -> Result<String> {
        zed::set_language_server_installation_status(
            id,
            &zed::LanguageServerInstallationStatus::CheckingForUpdate,
        );
        let release = zed::latest_github_release(
            RELEASE_REPO,
            zed::GithubReleaseOptions {
                require_assets: true,
                pre_release: false,
            },
        )?;

        let (os, arch) = zed::current_platform();
        let arch = match arch {
            zed::Architecture::Aarch64 => "aarch64",
            zed::Architecture::X8664 => "x86_64",
            zed::Architecture::X86 => return Err("32-bit x86 is not supported".into()),
        };
        let (os, ext, file_type) = match os {
            zed::Os::Mac => ("apple-darwin", "tar.gz", zed::DownloadedFileType::GzipTar),
            zed::Os::Linux => ("unknown-linux-gnu", "tar.gz", zed::DownloadedFileType::GzipTar),
            zed::Os::Windows => ("pc-windows-msvc", "zip", zed::DownloadedFileType::Zip),
        };
        let asset_name = format!("{BINARY_NAME}-{arch}-{os}.{ext}");
        let asset = release
            .assets
            .iter()
            .find(|a| a.name == asset_name)
            .ok_or_else(|| format!("release {} has no asset {asset_name}", release.version))?;

        let dir = format!("{BINARY_NAME}-{}", release.version);
        let exe = if matches!(zed::current_platform().0, zed::Os::Windows) {
            format!("{dir}/{BINARY_NAME}.exe")
        } else {
            format!("{dir}/{BINARY_NAME}")
        };

        if !fs::metadata(&exe).map(|m| m.is_file()).unwrap_or(false) {
            zed::set_language_server_installation_status(
                id,
                &zed::LanguageServerInstallationStatus::Downloading,
            );
            zed::download_file(&asset.download_url, &dir, file_type)?;
            zed::make_file_executable(&exe)?;
            // Remove older downloaded versions.
            if let Ok(entries) = fs::read_dir(".") {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.starts_with(BINARY_NAME) && name != dir {
                        fs::remove_dir_all(entry.path()).ok();
                    }
                }
            }
        }
        zed::set_language_server_installation_status(id, &zed::LanguageServerInstallationStatus::None);
        Ok(exe)
    }

    fn user_settings(worktree: &zed::Worktree) -> serde_json::Value {
        LspSettings::for_worktree(SERVER_NAME, worktree)
            .ok()
            .and_then(|s| s.settings)
            .unwrap_or_else(|| serde_json::json!({}))
    }
}

impl zed::Extension for ZedLens {
    fn new() -> Self {
        ZedLens {
            cached_binary_path: None,
        }
    }

    fn language_server_command(
        &mut self,
        language_server_id: &LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<zed::Command> {
        let (command, args) = self.binary(language_server_id, worktree)?;
        Ok(zed::Command {
            command,
            args,
            // The user's shell environment, so `git` resolves as it does in their terminal.
            env: worktree.shell_env(),
        })
    }

    fn language_server_initialization_options(
        &mut self,
        _language_server_id: &LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<Option<serde_json::Value>> {
        Ok(Some(Self::user_settings(worktree)))
    }

    fn language_server_workspace_configuration(
        &mut self,
        _language_server_id: &LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<Option<serde_json::Value>> {
        Ok(Some(serde_json::json!({ "lens-lsp": Self::user_settings(worktree) })))
    }
}

zed::register_extension!(ZedLens);
