//! 服务端实例的数据模型与持久化。
//!
//! 服务端列表保存在数据目录的 `servers.json`，与客户端实例互不影响。

pub mod install;
pub mod process;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::config;
use super::logging;

const SERVERS_FILE: &str = "servers.json";
const DEFAULT_PORT: u16 = 25565;
const DEFAULT_MEMORY_MB: u32 = 1024;

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("failed to read or write server data: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse server data: {0}")]
    Parse(#[from] serde_json::Error),
    #[error(transparent)]
    Config(#[from] config::ConfigError),
    #[error(transparent)]
    Core(#[from] mc_launcher_core::LauncherError),
    #[error("this directory is already used by another server: {0}")]
    Duplicate(String),
    #[error("the server installer failed: {0}")]
    Installer(String),
    #[error("this Minecraft version has no downloadable server")]
    NoServerDownload,
    #[error("no {loader} version is available for Minecraft {version}")]
    NoLoaderVersion { loader: String, version: String },
    #[error("the server is not running")]
    NotRunning,
}

/// 服务端使用的加载器；`Vanilla` 表示纯原版。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerLoader {
    #[default]
    Vanilla,
    Fabric,
    Quilt,
    Forge,
    NeoForge,
}

impl ServerLoader {
    pub fn label(self) -> &'static str {
        match self {
            Self::Vanilla => "Vanilla",
            Self::Fabric => "Fabric",
            Self::Quilt => "Quilt",
            Self::Forge => "Forge",
            Self::NeoForge => "NeoForge",
        }
    }
}

/// 一个服务端实例。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerDef {
    /// 显示名，同时用于生成启动脚本里的 MOTD。
    pub name: String,
    /// 服务端目录，启动脚本、配置与存档都在这里。
    pub dir: PathBuf,
    pub minecraft_version: String,
    #[serde(default)]
    pub loader: ServerLoader,
    /// 加载器版本；空串表示安装时取最新版本，安装后记录实际版本。
    #[serde(default)]
    pub loader_version: String,
    /// Java 可执行文件；空串表示使用 `java`。
    #[serde(default)]
    pub java: String,
    /// 最大堆内存（MiB），0 表示交给 JVM 决定。
    #[serde(default)]
    pub memory_mb: u32,
    #[serde(default = "default_port")]
    pub port: u16,
}

impl ServerDef {
    /// 启动服务端使用的 Java；未配置时直接用 `java`。
    pub fn java_executable(&self) -> PathBuf {
        let java = self.java.trim();
        if java.is_empty() {
            PathBuf::from("java")
        } else {
            PathBuf::from(java)
        }
    }

    /// 服务端主 jar；Forge/NeoForge 由安装器生成的启动脚本负责，不返回 jar。
    pub fn server_jar(&self) -> Option<&'static str> {
        match self.loader {
            ServerLoader::Vanilla | ServerLoader::Fabric => Some("server.jar"),
            ServerLoader::Quilt => Some("quilt-server-launch.jar"),
            ServerLoader::Forge | ServerLoader::NeoForge => None,
        }
    }

    /// 是否已经完成安装，可以启动。
    pub fn installed(&self) -> bool {
        match self.loader {
            ServerLoader::Forge | ServerLoader::NeoForge => {
                let script = if cfg!(windows) { "run.bat" } else { "run.sh" };
                self.dir.join(script).is_file()
            }
            _ => self
                .server_jar()
                .is_some_and(|jar| self.dir.join(jar).is_file()),
        }
    }
}

fn default_port() -> u16 {
    DEFAULT_PORT
}

/// 服务端列表文件。
pub fn path() -> Result<PathBuf, ServerError> {
    Ok(config::path()?.with_file_name(SERVERS_FILE))
}

/// 读取已保存的服务端；文件不存在时返回空列表。
pub fn load() -> Result<Vec<ServerDef>, ServerError> {
    let path = path()?;
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(&path)?;
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    Ok(serde_json::from_str(&text)?)
}

pub fn save(servers: &[ServerDef]) -> Result<(), ServerError> {
    let path = path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(servers)?;
    std::fs::write(path, format!("{text}\n"))?;
    Ok(())
}

/// 按名称或目录查找服务端。
pub fn find<'a>(servers: &'a [ServerDef], key: &str) -> Option<&'a ServerDef> {
    let key = key.trim();
    servers
        .iter()
        .find(|server| server.name == key)
        .or_else(|| {
            servers
                .iter()
                .find(|server| server.dir.as_path() == Path::new(key))
        })
}

/// 新增服务端；同一目录只允许一个实例。
pub fn add(servers: &mut Vec<ServerDef>, def: ServerDef) -> Result<(), ServerError> {
    if servers.iter().any(|server| server.dir == def.dir) {
        logging::error(
            "server",
            &format!(
                "cannot add server {}: directory already in use {}",
                def.name,
                def.dir.display()
            ),
        );
        return Err(ServerError::Duplicate(def.dir.display().to_string()));
    }
    servers.push(def.clone());
    save(servers)?;
    logging::info(&format!(
        "server added: name='{}', version={}, loader={}, port={}, dir={}",
        def.name,
        def.minecraft_version,
        def.loader.label(),
        def.port,
        def.dir.display()
    ));
    Ok(())
}

/// 移除服务端记录，返回被移除的定义。
pub fn remove(servers: &mut Vec<ServerDef>, key: &str) -> Result<Option<ServerDef>, ServerError> {
    let Some(index) = servers.iter().position(|server| {
        server.name == key.trim() || server.dir.as_path() == Path::new(key.trim())
    }) else {
        return Ok(None);
    };
    let removed = servers.remove(index);
    save(servers)?;
    logging::info(&format!(
        "server removed: name='{}', dir={}",
        removed.name,
        removed.dir.display()
    ));
    Ok(Some(removed))
}

/// 未指定目录时使用的默认位置：数据目录下的 `servers/<名称>`。
pub fn default_dir(name: &str) -> Result<PathBuf, ServerError> {
    let base = config::path()?
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("servers");
    let name = name.trim();
    let name = if name.is_empty() { "server" } else { name };
    Ok(base.join(sanitize(name)))
}

/// 把名称里不能做文件名的字符替换成下划线。
fn sanitize(name: &str) -> String {
    name.chars()
        .map(|character| match character {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            character => character,
        })
        .collect()
}

pub fn default_memory_mb() -> u32 {
    DEFAULT_MEMORY_MB
}
