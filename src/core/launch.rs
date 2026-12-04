use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

use mc_launcher_core::account::Account;
use mc_launcher_core::command::builder::LaunchOptions;
use mc_launcher_core::core::version::Library;
use mc_launcher_core::launcher::Launcher;
use thiserror::Error;

use super::auth::{GameToken, Profile};
use super::i18n::tf;
use super::java;

const LAUNCHER_NAME: &str = "LYYSML";

#[derive(Debug, Error)]
pub enum LaunchError {
    #[error(transparent)]
    Core(#[from] mc_launcher_core::LauncherError),
    #[error("cannot resolve a launch path: {0}")]
    Absolute(#[source] std::io::Error),
    #[error("cannot start the game process: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("Java check failed: {0}")]
    Java(String),
    #[error(
        "this version needs Java {required}, but the configured Java is {actual}; \
         install Java {required} or point the settings to it"
    )]
    JavaMismatch { required: u32, actual: u32 },
    #[error(
        "this version needs Java {required}, but no compatible Java was found; \
         install it or set its path in the settings"
    )]
    JavaMissing { required: u32 },
}

impl LaunchError {
    /// Localized text for the interface; `Display` stays the English diagnostic.
    pub fn message(&self) -> String {
        match self {
            Self::JavaMismatch { required, actual } => {
                let required = required.to_string();
                let actual = actual.to_string();
                tf(
                    "cli.error.java_mismatch",
                    &[("required", required.as_str()), ("actual", actual.as_str())],
                )
            }
            Self::JavaMissing { required } => {
                let required = required.to_string();
                tf("cli.error.java_missing", &[("required", required.as_str())])
            }
            other => {
                let detail = other.to_string();
                tf("cli.error.launch", &[("error", detail.as_str())])
            }
        }
    }
}

pub enum LaunchAccount<'a> {
    Microsoft(&'a GameToken),
    Offline(&'a Profile),
}

pub struct LaunchRequest<'a> {
    pub minecraft_dir: &'a Path,
    pub version_id: &'a str,
    pub account: LaunchAccount<'a>,
    pub java: Option<&'a Path>,
    /// Extra Java executables remembered by the user, probed when matching.
    pub java_candidates: &'a [String],
    pub game_dir: Option<&'a Path>,
    pub isolated: bool,
    /// Maximum Java heap in MiB; zero leaves the JVM default.
    pub memory_mb: u32,
}

pub fn launch(request: LaunchRequest<'_>) -> Result<Child, LaunchError> {
    // 类路径和 natives 路径都基于 Minecraft 目录；如果目录是相对路径，
    // 而工作目录又被切换到游戏目录，Java 会按新工作目录解析这些相对路径导致找不到主类。
    let minecraft_dir =
        std::path::absolute(request.minecraft_dir).map_err(LaunchError::Absolute)?;
    let launcher = Launcher::new(&minecraft_dir);
    let mut version = launcher.load_version(request.version_id)?;
    dedupe_libraries(&mut version.libraries);
    let required = version
        .java_version
        .as_ref()
        .and_then(|java| u32::try_from(java.major_version).ok());
    let java = match (request.java, required) {
        (Some(java), Some(required)) => {
            ensure_java_available(java)?;
            match java::major_of(java) {
                // 配置的 Java 能运行该版本，尊重用户选择
                Some(actual) if java::compatible(required, actual) => Some(java.to_path_buf()),
                // 配置的 Java 与版本要求不兼容（例如用 Java 27 启动 1.12.2）时自动换成本机匹配的 Java
                Some(actual) => {
                    match java::select(&minecraft_dir, required, request.java_candidates) {
                        Some(runtime) => Some(runtime.executable),
                        None => {
                            return Err(LaunchError::JavaMismatch { required, actual });
                        }
                    }
                }
                None => Some(java.to_path_buf()),
            }
        }
        (Some(java), None) => {
            ensure_java_available(java)?;
            Some(java.to_path_buf())
        }
        // 未指定 Java 时按版本 JSON 的要求挑选，缺失时直接说明而不是带着错误的 Java 启动
        (None, Some(required)) => {
            match java::select(&minecraft_dir, required, request.java_candidates) {
                Some(runtime) => Some(runtime.executable),
                None => return Err(LaunchError::JavaMissing { required }),
            }
        }
        // 版本 JSON 没有 javaVersion 信息时保留原有行为，交给 PATH 上的 java
        (None, None) => None,
    };
    let options = LaunchOptions {
        account: core_account(&request.account),
        java_executable: java,
        game_directory: Some(game_directory(&minecraft_dir, &request)?),
        launcher_name: LAUNCHER_NAME.to_owned(),
        launcher_version: env!("CARGO_PKG_VERSION").to_owned(),
        ..Default::default()
    };
    let command = launcher.build_launch_command_from_version(&version, options)?;
    let mut args = command.args;
    if request.memory_mb > 0 {
        // JVM 参数必须位于主类之前；放在版本自带参数之后可以覆盖其中的 -Xmx
        let index = version
            .main_class
            .as_deref()
            .and_then(|main_class| args.iter().position(|arg| arg.as_str() == main_class))
            .unwrap_or(0);
        args.insert(index, format!("-Xmx{}M", request.memory_mb));
    }
    let mut child = Command::new(&command.executable);
    child
        .args(&args)
        .current_dir(&command.working_dir)
        .envs(command.env);
    apply_display_environment(&mut child);
    child.spawn().map_err(LaunchError::Spawn)
}

/// SDL 在 Wayland 会话里可能因为合成器缺少 fifo-v1 而退回 XWayland，
/// 而部分环境下 XWayland 创建不了 OpenGL 上下文（Minecraft 26.x 的 SDL 后端）。
/// 用户没有显式指定 SDL_VIDEO_DRIVER 时，优先使用原生 Wayland。
fn apply_display_environment(command: &mut Command) {
    let on_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty());
    let driver_set = std::env::var_os("SDL_VIDEO_DRIVER").is_some_and(|value| !value.is_empty());
    if on_wayland && !driver_set {
        command.env("SDL_VIDEO_DRIVER", "wayland");
    }
}

fn ensure_java_available(java: &Path) -> Result<(), LaunchError> {
    let output = Command::new(java)
        .arg("-version")
        .output()
        .map_err(|error| {
            LaunchError::Java(format!(
                "cannot run Java executable `{}`: {error}",
                java.display()
            ))
        })?;
    if output.status.success() {
        Ok(())
    } else {
        Err(LaunchError::Java(format!(
            "`{} -version` exited with {}",
            java.display(),
            output.status
        )))
    }
}

fn game_directory(
    minecraft_dir: &Path,
    request: &LaunchRequest<'_>,
) -> Result<PathBuf, LaunchError> {
    if let Some(dir) = request.game_dir {
        return std::path::absolute(dir).map_err(LaunchError::Absolute);
    }
    if request.isolated {
        return Ok(minecraft_dir.join("versions").join(request.version_id));
    }
    // 原版启动器把游戏目录固定在 .minecraft 根目录，存档与资源跨版本共享
    Ok(minecraft_dir.to_path_buf())
}

/// 合并父版本与加载器 profile 后，同一个模块可能带上多个版本（例如 1.21.4
/// 原版自带 asm 9.6，而 Fabric 0.20.1 要求 asm 9.10.1）。Fabric 启动时会校验
/// classpath，发现重复的 ASM 就中止启动，因此这里按模块只保留最高版本。
fn dedupe_libraries(libraries: &mut Vec<Library>) {
    let mut latest: HashMap<(String, String, Option<String>), (Vec<u32>, usize)> = HashMap::new();
    let mut dropped = vec![false; libraries.len()];
    for (index, library) in libraries.iter().enumerate() {
        let Some((key, version)) = library_module(&library.name) else {
            continue;
        };
        let version = version_key(&version);
        match latest.get(&key).cloned() {
            Some((kept, _)) if kept > version => dropped[index] = true,
            Some((_, kept_index)) => {
                dropped[kept_index] = true;
                latest.insert(key, (version, index));
            }
            None => {
                latest.insert(key, (version, index));
            }
        }
    }
    let mut index = 0;
    libraries.retain(|_| {
        let keep = !dropped[index];
        index += 1;
        keep
    });
}

/// Maven 坐标拆成去重键与版本号，`group:artifact:version[:classifier]`。
fn library_module(name: &str) -> Option<((String, String, Option<String>), String)> {
    let mut parts = name.split(':');
    let group = parts.next()?.to_owned();
    let artifact = parts.next()?.to_owned();
    let version = parts.next()?.to_owned();
    let classifier = parts.next().map(str::to_owned);
    Some(((group, artifact, classifier), version))
}

fn version_key(version: &str) -> Vec<u32> {
    version
        .split(['.', '-', '_', '+'])
        .map(|part| {
            let digits: String = part
                .chars()
                .take_while(|character| character.is_ascii_digit())
                .collect();
            digits.parse().unwrap_or(0)
        })
        .collect()
}

fn core_account(account: &LaunchAccount<'_>) -> Account {
    match account {
        LaunchAccount::Microsoft(token) => Account::Microsoft {
            username: token.profile.name.clone(),
            uuid: token.profile.id.clone(),
            access_token: token.access_token.clone(),
        },
        // 离线身份必须沿用本地算出的 UUID，随机 UUID 会让联机存档对不上
        LaunchAccount::Offline(profile) => Account::Offline {
            username: profile.name.clone(),
            uuid: profile.id.clone(),
        },
    }
}
