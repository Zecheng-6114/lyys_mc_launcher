//! 自更新：从 GitHub Releases 下载本平台的压缩包，解出二进制并替换自身。
//!
//! 供包管理器分发的构建会禁用 `self-update` feature，整个模块随之退出编译。

use std::cmp::Ordering;
use std::io::Write;
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::core::logging;

/// 发布产物所在的 GitHub 仓库，与 release 工作流保持一致。
const RELEASES_URL: &str =
    "https://api.github.com/repos/Zecheng-6114/lyys_mc_launcher/releases?per_page=30";
const USER_AGENT: &str = concat!("lyys_mc_launcher/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Error)]
pub enum UpdateError {
    #[error("update request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("failed to replace the launcher binary: {0}")]
    Io(#[from] std::io::Error),
    #[error("the release API returned an unexpected response")]
    Api,
    #[cfg(not(target_os = "linux"))]
    #[error("failed to unpack the release archive: {0}")]
    Pack(String),
    #[error("the release archive does not contain the launcher binary")]
    NoBinary,
    #[error("the downloaded archive does not match its checksum")]
    Checksum,
}

/// 可用于更新的发布版本，只保留当前平台需要的下载地址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// 去掉 `v` 前缀的版本号。
    pub version: String,
    archive_url: String,
    digest_url: String,
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<ApiAsset>,
}

#[derive(Deserialize)]
struct ApiAsset {
    name: String,
    browser_download_url: String,
}

/// 当前平台在发布产物中的压缩包后缀：（平台名，扩展名）。
fn platform_target() -> Option<(&'static str, &'static str)> {
    #[cfg(target_os = "linux")]
    let target: Option<(&'static str, &'static str)> = Some(("linux-x86_64", "tar.gz"));
    #[cfg(target_os = "windows")]
    let target: Option<(&'static str, &'static str)> = Some(("windows-x86_64", "zip"));
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let target: Option<(&'static str, &'static str)> = None;
    target
}

/// 压缩包内二进制文件名，与 release 工作流打包的文件一致。
#[cfg(target_os = "linux")]
const BINARY_NAME: &str = "lyys_mc_launcher";
#[cfg(target_os = "windows")]
const BINARY_NAME: &str = "lyys_mc_launcher.exe";

/// 查找比当前构建更新的发布；`None` 表示已是最新。
///
/// 预发布版本跟随最近任意发布，正式版只跟随稳定发布，
/// 与 release 工作流的 `prerelease` 标记约定对应。
pub async fn check() -> Result<Option<Release>, UpdateError> {
    let Some((platform, extension)) = platform_target() else {
        logging::info("update check skipped: unsupported platform");
        return Ok(None);
    };
    let client = api_client()?;
    let body = client
        .get(RELEASES_URL)
        .send()
        .await
        .map_err(|error| {
            logging::error("update", &format!("update check request failed: {error}"));
            error
        })?
        .error_for_status()?
        .text()
        .await?;
    let releases: Vec<ApiRelease> = serde_json::from_str(&body).map_err(|error| {
        logging::error("update", &format!("failed to parse release list: {error}"));
        UpdateError::Api
    })?;
    let current = env!("CARGO_PKG_VERSION");
    let allow_prerelease = current.contains('-');
    for release in releases {
        if release.draft || (!allow_prerelease && release.prerelease) {
            continue;
        }
        let version = release
            .tag_name
            .strip_prefix('v')
            .unwrap_or(&release.tag_name);
        if compare_versions(version, current) != Ordering::Greater {
            continue;
        }
        // 只取带自更新的压缩包，`-no-update` 变体是留给包管理器的
        let archive = format!("LYYS-MC-Launcher-{version}-{platform}.{extension}");
        let digest = format!("{archive}.sha256");
        let found_archive = release.assets.iter().find(|item| item.name == archive);
        let found_digest = release.assets.iter().find(|item| item.name == digest);
        if let (Some(archive), Some(digest)) = (found_archive, found_digest) {
            logging::info(&format!("update available: {current} -> {version}"));
            return Ok(Some(Release {
                version: version.to_owned(),
                archive_url: archive.browser_download_url.clone(),
                digest_url: digest.browser_download_url.clone(),
            }));
        }
    }
    logging::info(&format!("no update available: current={current}"));
    Ok(None)
}

/// 下载新版本压缩包并原地替换当前可执行文件。
pub async fn install(release: &Release) -> Result<(), UpdateError> {
    logging::info(&format!(
        "update install started: version={}",
        release.version
    ));
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(600))
        .build()?;
    let expected = client
        .get(release.digest_url.as_str())
        .send()
        .await
        .map_err(|error| {
            logging::error(
                "update",
                &format!(
                    "failed to download checksum for {}: {error}",
                    release.version
                ),
            );
            error
        })?
        .error_for_status()?
        .text()
        .await?;
    logging::info(&format!("update {}: checksum downloaded", release.version));
    let bytes = client
        .get(release.archive_url.as_str())
        .send()
        .await
        .map_err(|error| {
            logging::error(
                "update",
                &format!(
                    "failed to download archive for {}: {error}",
                    release.version
                ),
            );
            error
        })?
        .error_for_status()?
        .bytes()
        .await?;
    logging::info(&format!(
        "update {}: archive downloaded ({} bytes)",
        release.version,
        bytes.len()
    ));
    let digest = Sha256::digest(&bytes);
    let actual: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    let expected = expected
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if expected != actual {
        logging::error(
            "update",
            &format!("checksum mismatch for update {}", release.version),
        );
        return Err(UpdateError::Checksum);
    }
    logging::info(&format!("update {}: checksum verified", release.version));
    let binary = extract_binary(&bytes).map_err(|error| {
        logging::error(
            "update",
            &format!("failed to unpack update {}: {error}", release.version),
        );
        error
    })?;
    logging::info(&format!(
        "update {}: binary extracted ({} bytes)",
        release.version,
        binary.len()
    ));
    logging::info(&format!(
        "update {}: replacing launcher binary",
        release.version
    ));
    replace_binary(&binary).map_err(|error| {
        logging::error(
            "update",
            &format!(
                "failed to replace launcher binary for {}: {error}",
                release.version
            ),
        );
        error
    })?;
    logging::info(&format!(
        "update {}: launcher binary replaced",
        release.version
    ));
    Ok(())
}

fn api_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(30))
        .build()
}

/// 从 tar.gz 压缩包中取出启动器二进制。
#[cfg(target_os = "linux")]
fn extract_binary(archive: &[u8]) -> Result<Vec<u8>, UpdateError> {
    use std::io::Read;

    let decoder = flate2::read::GzDecoder::new(archive);
    let mut tar = tar::Archive::new(decoder);
    let mut entries = tar.entries()?;
    while let Some(entry) = entries.next() {
        let mut entry = entry?;
        let matched = {
            let header = entry.header();
            header.entry_type().is_file()
                && header.path()?.file_name().and_then(|name| name.to_str()) == Some(BINARY_NAME)
        };
        if matched {
            let mut binary = Vec::new();
            entry.read_to_end(&mut binary)?;
            return Ok(binary);
        }
    }
    Err(UpdateError::NoBinary)
}

/// 从 zip 压缩包中取出启动器二进制。
#[cfg(target_os = "windows")]
fn extract_binary(archive: &[u8]) -> Result<Vec<u8>, UpdateError> {
    use std::io::{Cursor, Read};

    let mut zip = zip::ZipArchive::new(Cursor::new(archive))
        .map_err(|error| UpdateError::Pack(error.to_string()))?;
    for index in 0..zip.len() {
        let mut file = zip
            .by_index(index)
            .map_err(|error| UpdateError::Pack(error.to_string()))?;
        let name = file
            .name()
            .map_err(|error| UpdateError::Pack(error.to_string()))?
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("")
            .to_owned();
        if name == BINARY_NAME {
            let mut binary = Vec::new();
            file.read_to_end(&mut binary)?;
            return Ok(binary);
        }
    }
    Err(UpdateError::NoBinary)
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn extract_binary(_archive: &[u8]) -> Result<Vec<u8>, UpdateError> {
    Err(UpdateError::Pack("unsupported platform".to_owned()))
}

/// 把新二进制写入当前可执行文件旁边的临时文件，再原子替换。
fn replace_binary(bytes: &[u8]) -> Result<(), UpdateError> {
    let current = std::env::current_exe()?;
    let directory = current
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| {
            UpdateError::Io(std::io::Error::other("executable has no parent directory"))
        })?;
    let temp = directory.join(format!(".lyys_update_{}.tmp", std::process::id()));
    let result = (|| -> Result<(), UpdateError> {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755))?;
            std::fs::rename(&temp, &current)?;
        }
        #[cfg(windows)]
        {
            // Windows 不允许覆盖正在运行的 exe，先把它改名，
            // 残留的 .old 在下次更新时清理
            let old = current.with_extension("exe.old");
            if std::fs::remove_file(&old).is_err() {
                // 上次更新残留的 .old 可能不存在，删除失败不影响本次替换。
            }
            std::fs::rename(&current, &old)?;
            if let Err(error) = std::fs::rename(&temp, &current) {
                // 替换失败时尝试恢复旧二进制；恢复失败只记录，避免覆盖原始错误。
                if let Err(restore) = std::fs::rename(&old, &current) {
                    logging::error(
                        "update",
                        &format!(
                            "failed to restore previous binary {}: {restore}",
                            old.display()
                        ),
                    );
                }
                return Err(error.into());
            }
        }
        Ok(())
    })();
    if result.is_err() && std::fs::remove_file(&temp).is_err() {
        // 失败后尽力清理临时文件，清理失败不影响原始错误。
    }
    result
}

/// 比较两个版本号：数字段按数值比较，带 `-` 后缀的预发布小于同号正式版。
fn compare_versions(left: &str, right: &str) -> Ordering {
    let (left_core, left_pre) = split_version(left);
    let (right_core, right_pre) = split_version(right);
    compare_core(&left_core, &right_core).then_with(|| match (left_pre, right_pre) {
        ("", "") => Ordering::Equal,
        ("", _) => Ordering::Greater,
        (_, "") => Ordering::Less,
        (left, right) => compare_prerelease(left, right),
    })
}

fn split_version(version: &str) -> (Vec<u64>, &str) {
    let version = version.trim().strip_prefix('v').unwrap_or(version);
    let version = version.split('+').next().unwrap_or(version);
    let (core, pre) = match version.find('-') {
        Some(index) => (&version[..index], &version[index + 1..]),
        None => (version, ""),
    };
    let core = core
        .split('.')
        .map(|part| part.trim().parse::<u64>().unwrap_or(0))
        .collect();
    (core, pre)
}

fn compare_core(left: &[u64], right: &[u64]) -> Ordering {
    for index in 0..left.len().max(right.len()) {
        let l = left.get(index).copied().unwrap_or(0);
        let r = right.get(index).copied().unwrap_or(0);
        if l != r {
            return l.cmp(&r);
        }
    }
    Ordering::Equal
}

fn compare_prerelease(left: &str, right: &str) -> Ordering {
    let mut left = left.split('.');
    let mut right = right.split('.');
    loop {
        match (left.next(), right.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(l), Some(r)) => {
                let order = compare_prerelease_part(l, r);
                if order != Ordering::Equal {
                    return order;
                }
            }
        }
    }
}

/// 单个预发布标识的比较：数字段按数值，数字段小于字符串段，同为字符串时按字典序。
fn compare_prerelease_part(left: &str, right: &str) -> Ordering {
    match (left.parse::<u64>(), right.parse::<u64>()) {
        (Ok(l), Ok(r)) => l.cmp(&r),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        (Err(_), Err(_)) => left.cmp(right),
    }
}

#[cfg(test)]
mod tests {
    use super::compare_versions;
    use std::cmp::Ordering;

    #[test]
    fn version_ordering() {
        assert_eq!(compare_versions("0.0.2", "0.0.1"), Ordering::Greater);
        assert_eq!(compare_versions("0.10.0", "0.9.0"), Ordering::Greater);
        assert_eq!(compare_versions("1.0.0", "1.0"), Ordering::Equal);
        assert_eq!(compare_versions("0.0.1", "0.0.1-alpha"), Ordering::Greater);
        assert_eq!(
            compare_versions("0.0.1-beta", "0.0.1-alpha"),
            Ordering::Greater
        );
        assert_eq!(
            compare_versions("v0.0.1-alpha", "0.0.1-alpha"),
            Ordering::Equal
        );
    }
}
