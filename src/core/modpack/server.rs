//! 服务端整合包（`server-manifest.json`）。

use serde_json::Value;

use mc_launcher_core::loader::common::LoaderSpec;

use crate::core::logging;

use super::{
    ModpackError, PackFile, PackManifest, Provider, encode_path, loader_spec, safe_relative,
};

pub fn parse(manifest: &Value) -> Result<PackManifest, ModpackError> {
    let (addon_version, loader) = parse_addons(manifest);
    let game_version = resolve_game_version(manifest, addon_version)?;
    let file_api = parse_file_api(manifest)?;

    Ok(PackManifest {
        provider: Provider::Server,
        name: manifest["name"]
            .as_str()
            .unwrap_or("Server pack")
            .to_owned(),
        version: manifest["version"].as_str().unwrap_or("unknown").to_owned(),
        author: manifest["author"].as_str().unwrap_or_default().to_owned(),
        description: manifest["description"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        game_version,
        loader,
        files: parse_files(manifest, &file_api)?,
        overrides: vec!["overrides".to_owned()],
        manifest_name: "server-manifest.json".to_owned(),
    })
}

/// 从 `addons` 读取 Minecraft 版本（取最后一个非空值）和首个可识别的加载器。
fn parse_addons(manifest: &Value) -> (Option<String>, Option<LoaderSpec>) {
    let Some(addons) = manifest["addons"].as_array() else {
        return (None, None);
    };
    // 与服务端清单的实际写法一致：版本取最后一个 Minecraft 条目，加载器取第一个能识别的条目
    let game_version = addons
        .iter()
        .filter_map(|addon| {
            let id = addon["id"].as_str()?;
            let version = addon["version"].as_str().map(str::trim)?;
            if !id.eq_ignore_ascii_case("minecraft") || version.is_empty() {
                return None;
            }
            Some(version.to_owned())
        })
        .last();
    let loader = addons
        .iter()
        .filter_map(|addon| {
            let id = addon["id"].as_str()?;
            let version = addon["version"].as_str().map(str::trim).unwrap_or("");
            if id.eq_ignore_ascii_case("minecraft") || version.is_empty() {
                return None;
            }
            loader_spec(&id.to_ascii_lowercase(), version)
        })
        .next();
    (game_version, loader)
}

fn resolve_game_version(
    manifest: &Value,
    addon_version: Option<String>,
) -> Result<String, ModpackError> {
    addon_version
        .or_else(|| {
            manifest["minecraft"]["version"]
                .as_str()
                .map(str::to_owned)
                .filter(|version| !version.trim().is_empty())
        })
        .ok_or_else(|| {
            logging::error("modpack", "server pack manifest has no Minecraft version");
            ModpackError::Parse("server pack has no Minecraft version".to_owned())
        })
}

fn parse_file_api(manifest: &Value) -> Result<String, ModpackError> {
    manifest["fileApi"]
        .as_str()
        .map(|url| url.trim_end_matches('/').to_owned())
        .ok_or_else(|| {
            logging::error("modpack", "server pack manifest has no fileApi URL");
            ModpackError::Parse("server pack has no fileApi URL".to_owned())
        })
}

fn parse_files(manifest: &Value, file_api: &str) -> Result<Vec<PackFile>, ModpackError> {
    let mut files = Vec::new();
    for entry in manifest["files"].as_array().into_iter().flatten() {
        let Some(path) = entry["path"].as_str() else {
            continue;
        };
        let relative = safe_relative(path)?;
        let path = relative.to_string_lossy().replace('\\', "/");
        files.push(PackFile {
            path: path.clone(),
            size: entry["size"]
                .as_u64()
                .or_else(|| entry["fileSize"].as_u64()),
            sha1: entry["hash"].as_str().map(str::to_owned),
            sha512: None,
            urls: vec![format!("{file_api}/overrides/{}", encode_path(&path))],
            optional: false,
            client_unsupported: false,
        });
    }
    Ok(files)
}
