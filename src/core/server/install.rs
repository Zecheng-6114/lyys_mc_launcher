//! 服务端安装：原版、Fabric、Quilt、Forge、NeoForge。
//!
//! 原版与 Fabric 直接下载服务端 jar；Quilt 与 Forge/NeoForge 需要运行官方安装器。
//! 安装完成后统一生成 eula、server.properties 与启动脚本。

use std::path::{Path, PathBuf};
use std::process::Command;

use mc_launcher_core::loader::{LoaderKind, forge, neoforge};
use mc_launcher_core::net::download::{Checksum, DownloadPlan, DownloadTask, execute_plan};
use mc_launcher_core::net::http;
use mc_launcher_core::progress::ProgressEvent;
use serde::Deserialize;

use super::{ServerDef, ServerError, ServerLoader};
use crate::core::config;
use crate::core::i18n::tf;
use crate::core::install as client_install;
use crate::core::logging;

const FABRIC_INSTALLER_URL: &str = "https://meta.fabricmc.net/v2/versions/installer";
const QUILT_INSTALLER_VERSIONS_URL: &str = "https://meta.quiltmc.org/v3/versions/installer";
const QUILT_INSTALLER_BASE: &str =
    "https://maven.quiltmc.org/repository/release/org/quiltmc/quilt-installer";

#[derive(Deserialize)]
struct InstallerEntry {
    version: String,
}

/// 安装服务端并写回解析后的加载器版本。
///
/// `reporter` 接收阶段说明文本，供图形界面与命令行展示进度。
pub fn install(
    def: &ServerDef,
    mirror: &str,
    accept_eula: bool,
    reporter: &mut dyn FnMut(String),
) -> Result<ServerDef, ServerError> {
    let mut def = def.clone();
    logging::info(&format!(
        "server install started: name='{}', version={}, loader={}, loader_version='{}', port={}, java={}, memory={}, dir={}",
        def.name,
        def.minecraft_version,
        def.loader.label(),
        def.loader_version,
        def.port,
        def.java_executable().display(),
        def.memory_mb,
        def.dir.display()
    ));
    std::fs::create_dir_all(&def.dir)?;
    match def.loader {
        ServerLoader::Vanilla => install_vanilla(&def, mirror, reporter)?,
        ServerLoader::Fabric => install_fabric(&mut def, mirror, reporter)?,
        ServerLoader::Quilt => install_quilt(&mut def, mirror, reporter)?,
        ServerLoader::Forge => install_installer_loader(&mut def, mirror, reporter, true)?,
        ServerLoader::NeoForge => install_installer_loader(&mut def, mirror, reporter, false)?,
    }
    reporter(tf("server.stage.scripts", &[]));
    write_server_files(&def, accept_eula)?;
    logging::info(&format!(
        "server install finished: name='{}', version={}, loader={}, loader_version={}, dir={}",
        def.name,
        def.minecraft_version,
        def.loader.label(),
        def.loader_version,
        def.dir.display()
    ));
    Ok(def)
}

fn install_vanilla(
    def: &ServerDef,
    mirror: &str,
    reporter: &mut dyn FnMut(String),
) -> Result<(), ServerError> {
    reporter(tf("server.stage.metadata", &[]));
    let json = client_install::fetch_version_json(&def.minecraft_version, mirror)?;
    let server = json
        .downloads
        .get("server")
        .ok_or(ServerError::NoServerDownload)?;
    let task = DownloadTask {
        url: client_install::mirror_url(&server.url, mirror),
        destination: def.dir.join("server.jar"),
        checksum: Some(Checksum::Sha1(server.sha1.clone())),
        label: "server.jar".to_owned(),
    };
    reporter(tf("server.stage.download", &[("name", "server.jar")]));
    execute_plan(
        &DownloadPlan { tasks: vec![task] },
        &mut |_event: ProgressEvent| {},
    )?;
    Ok(())
}

fn install_fabric(
    def: &mut ServerDef,
    mirror: &str,
    reporter: &mut dyn FnMut(String),
) -> Result<(), ServerError> {
    let loader_version =
        resolve_loader_version(def, LoaderKind::Fabric, mirror, ServerLoader::Fabric)?;
    let installer_version = latest_installer_version(FABRIC_INSTALLER_URL, mirror)?;
    let url = format!(
        "https://meta.fabricmc.net/v2/versions/loader/{}/{}/{}/server/jar",
        def.minecraft_version, loader_version, installer_version
    );
    let task = DownloadTask {
        url: client_install::mirror_url(&url, mirror),
        destination: def.dir.join("server.jar"),
        checksum: None,
        label: "server.jar".to_owned(),
    };
    reporter(tf("server.stage.download", &[("name", "server.jar")]));
    execute_plan(
        &DownloadPlan { tasks: vec![task] },
        &mut |_event: ProgressEvent| {},
    )?;
    def.loader_version = loader_version;
    Ok(())
}

fn install_quilt(
    def: &mut ServerDef,
    mirror: &str,
    reporter: &mut dyn FnMut(String),
) -> Result<(), ServerError> {
    let loader_version =
        resolve_loader_version(def, LoaderKind::Quilt, mirror, ServerLoader::Quilt)?;
    let installer_version = latest_installer_version(QUILT_INSTALLER_VERSIONS_URL, mirror)?;
    let installer_url = format!(
        "{QUILT_INSTALLER_BASE}/{0}/quilt-installer-{0}.jar",
        installer_version
    );
    let installer = cache_installer(&format!("quilt-installer-{installer_version}.jar"))?;
    let task = DownloadTask {
        url: installer_url,
        destination: installer.clone(),
        checksum: None,
        label: "quilt-installer".to_owned(),
    };
    reporter(tf("server.stage.download", &[("name", "Quilt installer")]));
    execute_plan(
        &DownloadPlan { tasks: vec![task] },
        &mut |_event: ProgressEvent| {},
    )?;
    let java = def.java_executable();
    client_install::ensure_java_available(&java)?;
    reporter(tf("server.stage.installer", &[("name", "Quilt")]));
    let install_dir = format!("--install-dir={}", def.dir.display());
    let installer_args = [
        "install",
        "server",
        def.minecraft_version.as_str(),
        loader_version.as_str(),
        install_dir.as_str(),
    ];
    run_installer(&java, &installer, &installer_args, &def.dir)?;
    if !def.dir.join("quilt-server-launch.jar").is_file() {
        return Err(ServerError::Installer(
            "the Quilt installer finished without creating quilt-server-launch.jar".to_owned(),
        ));
    }
    def.loader_version = loader_version;
    Ok(())
}

/// Forge 与 NeoForge 共用官方安装器的 `--installServer` 流程。
fn install_installer_loader(
    def: &mut ServerDef,
    mirror: &str,
    reporter: &mut dyn FnMut(String),
    is_forge: bool,
) -> Result<(), ServerError> {
    let kind = if is_forge {
        LoaderKind::Forge
    } else {
        LoaderKind::NeoForge
    };
    let loader_name = if is_forge { "forge" } else { "neoforge" };
    let mut loader_version = resolve_loader_version(def, kind, mirror, def.loader)?;
    if is_forge {
        loader_version =
            client_install::normalize_forge_version(&def.minecraft_version, &loader_version);
    }
    let installer_url = client_install::mirror_url(
        &if is_forge {
            forge::installer_url(&loader_version)
        } else {
            neoforge::installer_url(&loader_version)
        },
        mirror,
    );
    let installer = cache_installer(&format!("{loader_name}-{loader_version}-installer.jar"))?;
    let task = DownloadTask {
        url: installer_url,
        destination: installer.clone(),
        checksum: None,
        label: format!("{loader_name} installer"),
    };
    reporter(tf("server.stage.download", &[("name", def.loader.label())]));
    execute_plan(
        &DownloadPlan { tasks: vec![task] },
        &mut |_event: ProgressEvent| {},
    )?;
    let java = def.java_executable();
    client_install::ensure_java_available(&java)?;
    reporter(tf(
        "server.stage.installer",
        &[("name", def.loader.label())],
    ));
    run_installer(&java, &installer, &["--installServer"], &def.dir)?;
    def.loader_version = loader_version;
    Ok(())
}

fn resolve_loader_version(
    def: &ServerDef,
    kind: LoaderKind,
    mirror: &str,
    loader: ServerLoader,
) -> Result<String, ServerError> {
    let configured = def.loader_version.trim();
    if !configured.is_empty() {
        return Ok(configured.to_owned());
    }
    let versions = client_install::loader_versions(kind, &def.minecraft_version, mirror)?;
    versions
        .into_iter()
        .next()
        .ok_or_else(|| ServerError::NoLoaderVersion {
            loader: loader.label().to_owned(),
            version: def.minecraft_version.clone(),
        })
}

fn latest_installer_version(url: &str, mirror: &str) -> Result<String, ServerError> {
    let entries: Vec<InstallerEntry> = http::get_json(&client_install::mirror_url(url, mirror))?;
    entries
        .into_iter()
        .next()
        .map(|entry| entry.version)
        .ok_or_else(|| ServerError::Installer(format!("no installer version at {url}")))
}

fn cache_installer(file_name: &str) -> Result<PathBuf, ServerError> {
    let dir = config::cache_dir()?.join("server-installers");
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join(file_name))
}

fn run_installer(
    java: &Path,
    installer: &Path,
    args: &[&str],
    dir: &Path,
) -> Result<(), ServerError> {
    let output = Command::new(java)
        .arg("-jar")
        .arg(installer)
        .args(args)
        .current_dir(dir)
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    logging::info(&format!(
        "server installer {} {:?} exited with {}",
        installer.display(),
        args,
        output.status
    ));
    for line in stdout.lines().chain(stderr.lines()) {
        logging::info(line);
    }
    if output.status.success() {
        return Ok(());
    }
    let mut tail: Vec<&str> = stderr
        .lines()
        .chain(stdout.lines())
        .filter(|line| !line.trim().is_empty())
        .rev()
        .take(6)
        .collect();
    tail.reverse();
    let detail = if tail.is_empty() {
        format!("installer exited with {}", output.status)
    } else {
        tail.join("\n")
    };
    Err(ServerError::Installer(detail))
}

/// 生成 eula、server.properties 与启动脚本；已存在的用户文件不覆盖。
fn write_server_files(def: &ServerDef, accept_eula: bool) -> Result<(), ServerError> {
    let eula_path = def.dir.join("eula.txt");
    if accept_eula || !eula_path.is_file() {
        std::fs::write(&eula_path, format!("eula={}\n", accept_eula))?;
    }
    let properties = def.dir.join("server.properties");
    if !properties.is_file() {
        let content = format!(
            "motd={}\nserver-port={}\nonline-mode=true\nmax-players=20\ndifficulty=easy\n",
            def.name, def.port
        );
        std::fs::write(&properties, content)?;
    }
    if matches!(def.loader, ServerLoader::Forge | ServerLoader::NeoForge) {
        write_jvm_args(def)?;
    }
    write_start_scripts(def)?;
    Ok(())
}

/// Forge/NeoForge 的启动脚本会读取 user_jvm_args.txt，内存写在这里。
fn write_jvm_args(def: &ServerDef) -> Result<(), ServerError> {
    let path = def.dir.join("user_jvm_args.txt");
    let existing = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        // 文件不存在是首次安装的正常情况；其他读取失败也按空内容处理并留痕。
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            logging::error(
                "server",
                &format!("failed to read {}: {error}", path.display()),
            );
            String::new()
        }
    };
    if existing.contains("-Xmx") {
        return Ok(());
    }
    let mut content = existing;
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    if def.memory_mb > 0 {
        content.push_str(&format!("-Xmx{}M\n", def.memory_mb));
    }
    std::fs::write(path, content)?;
    Ok(())
}

fn write_start_scripts(def: &ServerDef) -> Result<(), ServerError> {
    let memory = if def.memory_mb > 0 {
        format!("-Xmx{}M ", def.memory_mb)
    } else {
        String::new()
    };
    let (bat, sh) = match def.server_jar() {
        Some(jar) => (
            format!("@echo off\r\ncd /d %~dp0\r\njava {memory}-jar {jar} nogui\r\npause\r\n"),
            format!("#!/bin/sh\ncd \"$(dirname \"$0\")\"\nexec java {memory}-jar {jar} nogui\n"),
        ),
        None => (
            "@echo off\r\ncd /d %~dp0\r\ncall run.bat nogui\r\npause\r\n".to_owned(),
            "#!/bin/sh\ncd \"$(dirname \"$0\")\"\nexec sh run.sh nogui\n".to_owned(),
        ),
    };
    std::fs::write(def.dir.join("start.bat"), bat)?;
    let sh_path = def.dir.join("start.sh");
    std::fs::write(&sh_path, sh)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&sh_path)?.permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&sh_path, permissions)?;
    }
    Ok(())
}
