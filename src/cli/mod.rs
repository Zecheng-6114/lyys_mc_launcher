use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::{Args, Parser, Subcommand};
use mc_launcher_core::loader::common::{LoaderSpec, LoaderVersion};
use mc_launcher_core::utils::get_java_executable;
use thiserror::Error;

use crate::core::auth::{AccountSession, Auth, AuthError, SessionState};
use crate::core::config::{self, ConfigError, InstanceConfig, LauncherConfig};
use crate::core::i18n::{self, t, tf};
use crate::core::install;
use crate::core::instance::{self, InstanceError, InstanceLayout, InstanceRecord};
use crate::core::java;
use crate::core::launch::{self, LaunchAccount, LaunchError, LaunchRequest};
use crate::core::logging;
use crate::core::modpack::{self, InstallOptions, PackProgress};
use crate::core::modrinth::{self, ModSearchRequest, ModrinthError};
use crate::core::server::{self, ServerDef, ServerError, ServerLoader};
#[cfg(feature = "self-update")]
use crate::core::update;
use crate::gui;

#[derive(Debug, Error)]
pub enum CliError {
    #[error(transparent)]
    Auth(#[from] AuthError),
    #[error(transparent)]
    Launch(#[from] LaunchError),
    #[error(transparent)]
    Modrinth(#[from] ModrinthError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Core(#[from] mc_launcher_core::LauncherError),
    #[error("the game exited with {0}")]
    Game(std::process::ExitStatus),
    #[error("install task failed: {0}")]
    Task(String),
    #[error("unknown loader {0}, expected fabric, quilt, forge or neoforge")]
    UnknownLoader(String),
    #[error("unknown server loader {0}, expected vanilla, fabric, quilt, forge or neoforge")]
    UnknownServerLoader(String),
    #[error(transparent)]
    Server(#[from] ServerError),
    #[error(transparent)]
    Instance(#[from] InstanceError),
    #[cfg(feature = "self-update")]
    #[error(transparent)]
    Update(#[from] update::UpdateError),
    /// `detail` is the English text written to file logs; `key` and `args`
    /// render the translated terminal message separately.
    #[error("{detail}")]
    Usage {
        key: &'static str,
        args: Vec<(String, String)>,
        detail: String,
    },
    #[error("gui failed: {0}")]
    Gui(String),
}

/// Build a usage error. `key`/`args` select the translated terminal text;
/// the English rendering of the same key is kept for file logs.
fn usage(key: &'static str, args: &[(&str, &str)]) -> CliError {
    CliError::Usage {
        key,
        args: args
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        detail: i18n::tf_en(key, args),
    }
}

impl CliError {
    /// Stable identifier written to file logs across versions and locales.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Auth(_) => "auth",
            Self::Launch(_) => "launch",
            Self::Modrinth(_) => "modrinth",
            Self::Config(_) => "config",
            Self::Core(_) => "core",
            Self::Game(_) => "game_exit",
            Self::Task(_) => "install_task",
            Self::Server(_) => "server",
            Self::Instance(_) => "instance",
            Self::UnknownServerLoader(_) | Self::UnknownLoader(_) => "unknown_loader",
            #[cfg(feature = "self-update")]
            Self::Update(_) => "update",
            Self::Usage { .. } => "usage",
            Self::Gui(_) => "gui",
        }
    }

    /// English diagnostic for file logs, formatted from the structured
    /// error and never passed through the i18n system.
    pub fn log_detail(&self) -> String {
        match self {
            Self::Usage { detail, .. } => detail.clone(),
            other => other.to_string(),
        }
    }

    /// Translated message for the terminal.
    pub fn user_message(&self) -> String {
        match self {
            Self::Auth(error) => error.message(),
            Self::Launch(error) => error.message(),
            Self::Modrinth(error) => error.message(),
            Self::Usage { key, args, .. } => usage_message(key, args),
            Self::Game(status) => {
                let status = status.to_string();
                tf("cli.error.game_exit", &[("status", status.as_str())])
            }
            Self::UnknownServerLoader(loader) => tf(
                "cli.error.unknown_server_loader",
                &[("loader", loader.as_str())],
            ),
            Self::UnknownLoader(loader) => {
                tf("cli.error.unknown_loader", &[("loader", loader.as_str())])
            }
            other => other.wrapped_message(),
        }
    }

    /// 其余变体都是「本地化模板 + 英文详情」的同一种模式，按 key 统一渲染。
    fn wrapped_message(&self) -> String {
        let (key, detail) = match self {
            Self::Config(error) => ("cli.error.config", error.to_string()),
            Self::Core(error) => ("cli.error.core", error.to_string()),
            Self::Task(detail) => ("cli.error.task_failed", detail.clone()),
            Self::Server(error) => ("cli.error.server", error.to_string()),
            Self::Instance(error) => ("cli.error.instance", error.to_string()),
            #[cfg(feature = "self-update")]
            Self::Update(error) => ("cli.error.update", error.to_string()),
            Self::Gui(detail) => ("cli.error.gui_failed", detail.clone()),
            // 这些变体由 user_message 直接渲染，这里列出只为保持穷尽检查。
            Self::Auth(_)
            | Self::Launch(_)
            | Self::Modrinth(_)
            | Self::Usage { .. }
            | Self::Game(_)
            | Self::UnknownLoader(_)
            | Self::UnknownServerLoader(_) => unreachable!("handled by user_message"),
        };
        tf(key, &[("error", detail.as_str())])
    }
}

/// 渲染 Usage 错误的终端文案：把存储的参数对转成 tf 需要的 (&str, &str) 形式。
fn usage_message(key: &'static str, args: &[(String, String)]) -> String {
    let pairs = args
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect::<Vec<_>>();
    tf(key, &pairs)
}

#[derive(Parser)]
#[command(version, about = "LYYS MC Launcher")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Manage Microsoft and offline accounts.
    Account(AccountArgs),
    /// Install a Minecraft version, optionally with a mod loader.
    Install(InstallArgs),
    /// Launch an installed instance and wait for the game to exit.
    Launch(LaunchArgs),
    /// List independent instances and legacy versions in the active directory.
    List,
    /// List, create or remove instances.
    Instance(InstanceArgs),
    /// List the Java runtimes found on this machine.
    Java,
    /// Search projects on Modrinth.
    Search(SearchArgs),
    /// Download a Modrinth project file into an instance.
    Download(DownloadArgs),
    /// Inspect or install a local modpack archive.
    Modpack(ModpackArgs),
    /// Install and manage Minecraft servers.
    Server(ServerArgs),
    /// Show or change launcher configuration.
    Config(ConfigArgs),
    /// Check for a launcher update and install it.
    #[cfg(feature = "self-update")]
    Update(UpdateArgs),
    /// Start the graphical interface (default when no command is given).
    Gui,
}

#[derive(Args)]
struct AccountArgs {
    #[command(subcommand)]
    action: AccountAction,
}

#[derive(Subcommand)]
enum AccountAction {
    /// Sign in with a Microsoft account (device code flow).
    Login,
    /// Add an offline account by name.
    Offline { name: String },
    /// List all saved accounts, marking the active one.
    List,
    /// Select the account used for launching.
    Use {
        /// Account name or UUID.
        account: String,
    },
    /// Remove a saved account.
    Remove {
        /// Account name or UUID.
        account: String,
    },
    /// Show the currently selected account.
    Current,
}

#[derive(Args)]
struct InstallArgs {
    /// Minecraft version to install, e.g. 1.20.1.
    version: String,
    /// Minecraft directory to install into (defaults to the active one).
    #[arg(long)]
    minecraft_dir: Option<PathBuf>,
    /// Mod loader to install: fabric, quilt, forge or neoforge.
    #[arg(long)]
    loader: Option<String>,
    /// Exact loader version; defaults to the latest compatible one.
    #[arg(long, requires = "loader")]
    loader_version: Option<String>,
    /// Display name for the new instance.
    #[arg(long)]
    name: Option<String>,
    /// Java executable used by the Forge/NeoForge installer (defaults to the configured one).
    #[arg(long)]
    java: Option<PathBuf>,
}

#[derive(Args)]
struct LaunchArgs {
    /// Installed version or instance to launch, e.g. 1.20.1.
    version: String,
    /// Minecraft directory containing the version (defaults to the active one).
    #[arg(long)]
    minecraft_dir: Option<PathBuf>,
    /// Game directory to run the version from.
    #[arg(long)]
    game_dir: Option<PathBuf>,
    /// Java executable to run the game with.
    #[arg(long)]
    java: Option<PathBuf>,
    /// Maximum Java heap in MiB for this launch; 0 uses the JVM default.
    #[arg(long)]
    memory: Option<u32>,
    /// Override the configured version isolation for this launch.
    #[arg(long, conflicts_with_all = ["game_dir", "no_isolate"])]
    isolate: bool,
    /// Disable version isolation for this launch.
    #[arg(long, conflicts_with = "game_dir")]
    no_isolate: bool,
}

#[derive(Args)]
struct InstanceArgs {
    #[command(subcommand)]
    action: InstanceAction,
}

#[derive(Subcommand)]
enum InstanceAction {
    /// List managed instances and legacy versions.
    List,
    /// Create an instance from an already installed version.
    Create {
        /// Installed version id, e.g. 1.20.1.
        version: String,
        /// Display name; empty uses the version id.
        #[arg(long)]
        name: Option<String>,
        /// Minecraft directory containing the version (defaults to the active one).
        #[arg(long)]
        minecraft_dir: Option<PathBuf>,
    },
    /// Remove an instance; independent game files are deleted, version-isolated files are kept.
    Remove {
        /// Instance id or display name.
        instance: String,
    },
}

#[derive(Args)]
struct ConfigArgs {
    #[command(subcommand)]
    action: ConfigAction,
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Print the configuration.
    Show,
    /// Update the global configuration.
    Set {
        /// Register the directory (if it is new) and make it the active one.
        #[arg(long)]
        minecraft_dir: Option<PathBuf>,
        /// Java executable used when no version-specific override exists.
        #[arg(long)]
        java: Option<PathBuf>,
        /// Enable version isolation.
        #[arg(long, conflicts_with = "no_isolate")]
        isolate: bool,
        /// Disable version isolation.
        #[arg(long)]
        no_isolate: bool,
        /// Maximum Java heap in MiB; 0 uses the JVM default.
        #[arg(long)]
        memory: Option<u32>,
    },
    /// Manage the Minecraft directories known to the launcher.
    Dir {
        /// Register a directory (if it is new) and make it active.
        #[arg(long)]
        add: Option<PathBuf>,
        /// Make an already registered directory the active one.
        #[arg(long = "use")]
        use_dir: Option<PathBuf>,
        /// Forget a registered directory.
        #[arg(long)]
        remove: Option<PathBuf>,
        /// Display name applied together with --add or --use.
        #[arg(long)]
        name: Option<String>,
        /// Layout for a new directory: version (version isolation) or instance (independent).
        #[arg(long, value_name = "LAYOUT")]
        layout: Option<String>,
    },
    /// Use the global configuration or override it for one instance.
    Instance {
        /// Version or instance id to configure.
        version: String,
        /// Fall back to the global configuration.
        #[arg(long, conflicts_with_all = ["isolate", "no_isolate", "java", "memory"])]
        global: bool,
        /// Enable version isolation for this instance.
        #[arg(long, conflicts_with = "no_isolate")]
        isolate: bool,
        /// Disable version isolation for this instance.
        #[arg(long)]
        no_isolate: bool,
        /// Java executable for this instance.
        #[arg(long)]
        java: Option<PathBuf>,
        /// Maximum Java heap in MiB for this instance; 0 inherits the global value.
        #[arg(long)]
        memory: Option<u32>,
    },
}

#[derive(Args)]
struct SearchArgs {
    /// Search query; leave empty to list popular projects.
    #[arg(long)]
    query: Option<String>,
    /// Project type: mod, modpack, resourcepack, shader or datapack.
    #[arg(long = "type", value_enum, default_value = "mod")]
    kind: ContentType,
    /// Only show projects for this Minecraft version.
    #[arg(long)]
    minecraft: Option<String>,
    /// Only show mods for this loader: fabric, quilt, forge or neoforge.
    #[arg(long)]
    loader: Option<String>,
}

#[derive(Args)]
struct DownloadArgs {
    /// Modrinth project slug or id.
    project: String,
    /// Project type: mod, resourcepack, shader or datapack (modpacks use `modpack install`).
    #[arg(long = "type", value_enum, default_value = "mod")]
    kind: ContentType,
    /// Minecraft version used to pick a compatible file.
    #[arg(long)]
    minecraft: String,
    /// Mod loader; required when installing mods.
    #[arg(long)]
    loader: Option<String>,
    /// Minecraft directory that owns the target instance (defaults to the active one).
    #[arg(long)]
    minecraft_dir: Option<PathBuf>,
    /// Instance whose isolation setting decides the game directory.
    #[arg(long)]
    instance: Option<String>,
    /// Write the file into this directory instead of the default location.
    #[arg(long)]
    target: Option<PathBuf>,
    /// Save name used for data packs.
    #[arg(long)]
    world: Option<String>,
}

#[derive(Args)]
struct ModpackArgs {
    #[command(subcommand)]
    action: ModpackAction,
}

#[derive(Subcommand)]
enum ModpackAction {
    /// Install a modpack from a .mrpack, CurseForge or server pack archive.
    Install(ModpackInstallArgs),
    /// Print what a modpack archive contains without installing it.
    Info {
        /// Path to the modpack archive.
        file: PathBuf,
    },
}

#[derive(Args)]
struct ModpackInstallArgs {
    /// Path to the modpack archive.
    file: PathBuf,
    /// Minecraft directory to install into (defaults to the active one).
    #[arg(long)]
    minecraft_dir: Option<PathBuf>,
    /// Java used by the Forge/NeoForge installer.
    #[arg(long)]
    java: Option<PathBuf>,
    /// Also install files the pack marks as optional.
    #[arg(long)]
    with_optional: bool,
    /// Display name for the new instance.
    #[arg(long)]
    name: Option<String>,
    /// Instance layout: version (version isolation) or instance (independent).
    #[arg(long, default_value = "version", value_name = "LAYOUT")]
    layout: String,
}

#[derive(Args)]
struct ServerArgs {
    #[command(subcommand)]
    action: ServerAction,
}

#[derive(Subcommand)]
enum ServerAction {
    /// Install a server for a Minecraft version.
    Install(ServerInstallArgs),
    /// List saved servers.
    List,
    /// Remove a saved server record (files are kept).
    Remove {
        /// Server name or directory.
        server: String,
    },
    /// Start a server and attach to its console; type `stop` to shut it down.
    Start {
        /// Server name or directory.
        server: String,
    },
}

#[derive(Args)]
struct ServerInstallArgs {
    /// Minecraft version, e.g. 1.20.1.
    version: String,
    /// Server loader: vanilla, fabric, quilt, forge or neoforge.
    #[arg(long, default_value = "vanilla")]
    loader: String,
    /// Exact loader version; defaults to the latest compatible one.
    #[arg(long)]
    loader_version: Option<String>,
    /// Display name; defaults to the version and loader.
    #[arg(long)]
    name: Option<String>,
    /// Server directory; defaults to <data dir>/servers/<name>.
    #[arg(long)]
    dir: Option<PathBuf>,
    /// Maximum Java heap in MiB written into the start script.
    #[arg(long)]
    memory: Option<u32>,
    /// Server port written into server.properties.
    #[arg(long)]
    port: Option<u16>,
    /// Java executable used by the installer and start script.
    #[arg(long)]
    java: Option<PathBuf>,
    /// Write eula=true; without this flag eula.txt is created with eula=false.
    #[arg(long)]
    accept_eula: bool,
}

#[derive(Args)]
#[cfg(feature = "self-update")]
struct UpdateArgs {
    /// Only report whether a newer version exists.
    #[arg(long)]
    check: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum ContentType {
    Mod,
    Modpack,
    Resourcepack,
    Shader,
    Datapack,
}

impl From<ContentType> for modrinth::ProjectType {
    fn from(kind: ContentType) -> Self {
        match kind {
            ContentType::Mod => Self::Mod,
            ContentType::Modpack => Self::Modpack,
            ContentType::Resourcepack => Self::ResourcePack,
            ContentType::Shader => Self::ShaderPack,
            ContentType::Datapack => Self::DataPack,
        }
    }
}

pub async fn run() -> Result<(), CliError> {
    logging::init();
    let language = detect_language();
    i18n::set_language(language);
    let command = Cli::parse().command;
    logging::info(&format!(
        "launcher {} started, command {}, terminal language {}",
        env!("CARGO_PKG_VERSION"),
        command_name(&command),
        language.code()
    ));
    log_command_params(&command);
    let result = match command {
        Some(Command::Account(args)) => run_account(args.action).await,
        Some(Command::Install(args)) => run_install(args).await,
        Some(Command::Launch(args)) => run_launch(args).await,
        Some(Command::List) => run_list(),
        Some(Command::Instance(args)) => run_instance(args).await,
        Some(Command::Java) => run_java_list(),
        Some(Command::Search(args)) => run_search(args).await,
        Some(Command::Download(args)) => run_download(args).await,
        Some(Command::Modpack(args)) => run_modpack(args).await,
        Some(Command::Server(args)) => run_server(args).await,
        Some(Command::Config(args)) => run_config(args.action),
        #[cfg(feature = "self-update")]
        Some(Command::Update(args)) => run_update(args).await,
        Some(Command::Gui) | None => gui::run().map_err(CliError::Gui),
    };
    log_command_outcome(&result);
    result
}

/// 在解析参数之前选定终端语言：配置读取失败不应阻断命令执行，退回系统语言探测。
fn detect_language() -> i18n::Language {
    match LauncherConfig::load() {
        Ok(config) => {
            i18n::Language::from_code(&config.language).unwrap_or_else(i18n::Language::detect)
        }
        // 配置读取失败不阻断命令执行，退回系统语言探测。
        Err(_) => i18n::Language::detect(),
    }
}

/// 把命令结果记入文件日志；错误本身的终端输出由入口统一处理。
fn log_command_outcome(result: &Result<(), CliError>) {
    match result {
        Ok(()) => logging::info("command finished successfully"),
        Err(error) => logging::error(error.code(), &error.log_detail()),
    }
}

fn command_name(command: &Option<Command>) -> &'static str {
    match command {
        Some(Command::Account(_)) => "account",
        Some(Command::Install(_)) => "install",
        Some(Command::Launch(_)) => "launch",
        Some(Command::List) => "list",
        Some(Command::Instance(_)) => "instance",
        Some(Command::Java) => "java",
        Some(Command::Search(_)) => "search",
        Some(Command::Download(_)) => "download",
        Some(Command::Modpack(_)) => "modpack",
        Some(Command::Server(_)) => "server",
        Some(Command::Config(_)) => "config",
        #[cfg(feature = "self-update")]
        Some(Command::Update(_)) => "update",
        Some(Command::Gui) | None => "gui",
    }
}

/// 子命令执行前记录参数摘要；命令名已由启动行记录，这里只补充关键参数。
fn log_command_params(command: &Option<Command>) {
    match command {
        Some(Command::Account(args)) => log_account_params(&args.action),
        Some(Command::Install(args)) => log_install_params(args),
        Some(Command::Launch(args)) => log_launch_params(args),
        Some(Command::Instance(args)) => log_instance_params(&args.action),
        Some(Command::Search(args)) => log_search_params(args),
        Some(Command::Download(args)) => log_download_params(args),
        Some(Command::Modpack(args)) => log_modpack_params(&args.action),
        Some(Command::Server(args)) => log_server_params(&args.action),
        Some(Command::Config(args)) => log_config_params(&args.action),
        Some(Command::List) | Some(Command::Java) | Some(Command::Gui) | None => {}
        #[cfg(feature = "self-update")]
        Some(Command::Update(args)) => logging::info(&format!("update check only {}", args.check)),
    }
}

fn log_account_params(action: &AccountAction) {
    let action = match action {
        AccountAction::Login => "login",
        AccountAction::Offline { .. } => "offline",
        AccountAction::List => "list",
        AccountAction::Use { .. } => "use",
        AccountAction::Remove { .. } => "remove",
        AccountAction::Current => "current",
    };
    logging::info(&format!("account action {action}"));
}

fn log_install_params(args: &InstallArgs) {
    logging::info(&format!(
        "install version {}, loader {}, loader version {}, minecraft dir {}, name {}",
        args.version,
        args.loader.as_deref().unwrap_or("-"),
        args.loader_version.as_deref().unwrap_or("-"),
        log_path(args.minecraft_dir.as_ref()),
        args.name.as_deref().unwrap_or("-"),
    ));
}

fn log_launch_params(args: &LaunchArgs) {
    logging::info(&format!(
        "launch version {}, minecraft dir {}, game dir {}, java {}, memory {}, isolate {}, no isolate {}",
        args.version,
        log_path(args.minecraft_dir.as_ref()),
        log_path(args.game_dir.as_ref()),
        log_path(args.java.as_ref()),
        log_memory(args.memory),
        args.isolate,
        args.no_isolate,
    ));
}

fn log_instance_params(action: &InstanceAction) {
    match action {
        InstanceAction::List => logging::info("instance action list"),
        InstanceAction::Create {
            version,
            name,
            minecraft_dir,
        } => logging::info(&format!(
            "instance action create, version {version}, name {}, minecraft dir {}",
            name.as_deref().unwrap_or("-"),
            log_path(minecraft_dir.as_ref()),
        )),
        InstanceAction::Remove { instance } => {
            logging::info(&format!("instance action remove, instance {instance}"))
        }
    }
}

fn log_search_params(args: &SearchArgs) {
    logging::info(&format!(
        "search query {}, type {}, minecraft {}, loader {}",
        args.query.as_deref().unwrap_or(""),
        content_type_name(args.kind),
        args.minecraft.as_deref().unwrap_or("-"),
        args.loader.as_deref().unwrap_or("-"),
    ));
}

fn log_download_params(args: &DownloadArgs) {
    logging::info(&format!(
        "download project {}, type {}, minecraft {}, minecraft dir {}, target {}, instance {}",
        args.project,
        content_type_name(args.kind),
        args.minecraft,
        log_path(args.minecraft_dir.as_ref()),
        log_path(args.target.as_ref()),
        args.instance.as_deref().unwrap_or("-"),
    ));
}

fn log_modpack_params(action: &ModpackAction) {
    match action {
        ModpackAction::Install(args) => logging::info(&format!(
            "modpack action install, file {}, layout {}, minecraft dir {}, name {}",
            args.file.display(),
            args.layout,
            log_path(args.minecraft_dir.as_ref()),
            args.name.as_deref().unwrap_or("-"),
        )),
        ModpackAction::Info { file } => {
            logging::info(&format!("modpack action info, file {}", file.display()))
        }
    }
}

fn log_server_params(action: &ServerAction) {
    match action {
        ServerAction::Install(args) => logging::info(&format!(
            "server action install, version {}, loader {}, loader version {}, name {}, dir {}, port {}",
            args.version,
            args.loader,
            args.loader_version.as_deref().unwrap_or("-"),
            args.name.as_deref().unwrap_or("-"),
            log_path(args.dir.as_ref()),
            args.port
                .map_or_else(|| "default".to_owned(), |port| port.to_string()),
        )),
        ServerAction::List => logging::info("server action list"),
        ServerAction::Remove { server } => {
            logging::info(&format!("server action remove, server {server}"))
        }
        ServerAction::Start { server } => {
            logging::info(&format!("server action start, server {server}"))
        }
    }
}

fn log_config_params(action: &ConfigAction) {
    match action {
        ConfigAction::Show => logging::info("config action show"),
        ConfigAction::Set {
            minecraft_dir,
            java,
            isolate,
            no_isolate,
            memory,
        } => logging::info(&format!(
            "config action set, minecraft dir {}, java {}, isolate {}, no isolate {}, memory {}",
            log_path(minecraft_dir.as_ref()),
            log_path(java.as_ref()),
            isolate,
            no_isolate,
            log_memory(*memory),
        )),
        ConfigAction::Dir {
            add,
            use_dir,
            remove,
            name,
            layout,
        } => logging::info(&format!(
            "config action dir, add {}, use {}, remove {}, name {}, layout {}",
            log_path(add.as_ref()),
            log_path(use_dir.as_ref()),
            log_path(remove.as_ref()),
            name.as_deref().unwrap_or("-"),
            layout.as_deref().unwrap_or("-"),
        )),
        ConfigAction::Instance {
            version,
            global,
            isolate,
            no_isolate,
            java,
            memory,
        } => logging::info(&format!(
            "config action instance, version {}, global {}, isolate {}, no isolate {}, java {}, memory {}",
            version,
            global,
            isolate,
            no_isolate,
            log_path(java.as_ref()),
            log_memory(*memory),
        )),
    }
}

/// 日志里的可选路径统一写成 `-` 表示未指定。
fn log_path(path: Option<&PathBuf>) -> String {
    path.map(|path| path.display().to_string())
        .unwrap_or_else(|| "-".to_owned())
}

/// 日志里的可选内存统一写成 `auto` 表示交给 JVM 决定。
fn log_memory(memory: Option<u32>) -> String {
    memory.map_or_else(|| "auto".to_owned(), |memory| memory.to_string())
}

/// 内容类型的稳定英文名，供日志使用。
fn content_type_name(kind: ContentType) -> &'static str {
    match kind {
        ContentType::Mod => "mod",
        ContentType::Modpack => "modpack",
        ContentType::Resourcepack => "resourcepack",
        ContentType::Shader => "shader",
        ContentType::Datapack => "datapack",
    }
}

async fn run_account(action: AccountAction) -> Result<(), CliError> {
    let auth = Auth::new()?;
    match action {
        AccountAction::Login => {
            let session = auth
                .login(|prompt| {
                    println!(
                        "{}",
                        tf(
                            "cli.login.open",
                            &[
                                ("url", prompt.verification_uri.as_str()),
                                ("code", prompt.user_code.as_str()),
                            ],
                        )
                    );
                    let minutes = (prompt.expires_in / 60).to_string();
                    println!(
                        "{}",
                        tf("cli.login.code_valid", &[("minutes", minutes.as_str())])
                    );
                })
                .await?;
            println!(
                "{}",
                tf(
                    "cli.login.logged_in",
                    &[
                        ("name", session.profile.name.as_str()),
                        ("uuid", session.profile.id.as_str()),
                    ],
                )
            );
        }
        AccountAction::List => print_accounts(&auth)?,
        AccountAction::Offline { name } => {
            let session = auth.add_offline(&name).await?;
            println!(
                "{}",
                tf(
                    "cli.account.offline_added",
                    &[
                        ("name", session.profile.name.as_str()),
                        ("uuid", session.profile.id.as_str()),
                    ],
                )
            );
        }
        AccountAction::Use { account } => {
            let resolved = resolve_account(&auth, &account)?;
            auth.set_active(&resolved.profile.id)?;
            println!(
                "{}",
                tf(
                    "cli.account.active_set",
                    &[("account", resolved.profile.name.as_str())]
                )
            );
        }
        AccountAction::Remove { account } => {
            let resolved = resolve_account(&auth, &account)?;
            auth.remove(&resolved.profile.id)?;
            println!(
                "{}",
                tf(
                    "cli.account.removed",
                    &[("account", resolved.profile.name.as_str())]
                )
            );
        }
        AccountAction::Current => {
            let session = auth.refresh_current().await?;
            println!("{}", account_line("*", &session));
        }
    }
    Ok(())
}

/// 按 UUID 或玩家名解析账号；名称先精确匹配再忽略大小写。
fn resolve_account(auth: &Auth, query: &str) -> Result<AccountSession, CliError> {
    let query = query.trim();
    let accounts = auth.list()?;
    let matched = accounts
        .iter()
        .find(|account| account.profile.id.eq_ignore_ascii_case(query))
        .or_else(|| {
            accounts
                .iter()
                .find(|account| account.profile.name == query)
        })
        .or_else(|| {
            accounts
                .iter()
                .find(|account| account.profile.name.eq_ignore_ascii_case(query))
        });
    match matched {
        Some(account) => Ok(account.clone()),
        None => Err(usage("cli.error.account_not_found", &[("account", query)])),
    }
}

async fn run_install(args: InstallArgs) -> Result<(), CliError> {
    let mut config = LauncherConfig::load()?;
    let minecraft_dir = resolve_minecraft_dir(args.minecraft_dir, &config)?;
    let version_id = args.version;
    let layout = config
        .layout_for_dir(&minecraft_dir)
        .unwrap_or(InstanceLayout::Version);
    let java = resolve_java_override(args.java, &config).unwrap_or_else(|| PathBuf::from("java"));
    let loader = match args.loader {
        Some(name) => Some(parse_loader(&name, args.loader_version)?),
        None => None,
    };
    let mirror = config.download_mirror.trim().to_owned();
    let installed_version =
        install_version(&minecraft_dir, &version_id, loader, &java, &mirror).await?;
    let name = args.name.as_deref().unwrap_or("");
    let instance =
        instance::create_for_version(&minecraft_dir, &installed_version, name, layout, "local")?;
    // 显式指定 --minecraft-dir 时把目录登记下来，list/launch 才能直接看到。
    config.register_dir(&minecraft_dir.display().to_string());
    config.save()?;
    logging::info(&format!(
        "installed version {version_id} as instance {} in {}",
        instance.id(),
        minecraft_dir.display()
    ));
    let directory = minecraft_dir.display().to_string();
    println!(
        "{}",
        tf(
            "install.installed_into",
            &[("name", version_id.as_str()), ("dir", directory.as_str())],
        )
    );
    report_instance_created(&instance);
    Ok(())
}

/// 核心库的下载走阻塞式 HTTP 客户端，放到阻塞线程池里执行，避免和异步运行时互相卡住。
async fn install_version(
    minecraft_dir: &Path,
    version_id: &str,
    loader: Option<LoaderSpec>,
    java: &Path,
    mirror: &str,
) -> Result<String, CliError> {
    let install_dir = minecraft_dir.to_path_buf();
    let install_version = version_id.to_owned();
    let java = java.to_path_buf();
    let mirror = mirror.to_owned();
    let result = tokio::task::spawn_blocking(move || match loader {
        Some(loader) => {
            let mut printed = false;
            let mut reporter = |progress: install::InstallProgress| {
                printed = true;
                let downloaded = progress.downloaded.to_string();
                let skipped = progress.skipped.to_string();
                print!(
                    "\r{}",
                    tf(
                        "install.summary",
                        &[
                            ("downloaded", downloaded.as_str()),
                            ("skipped", skipped.as_str())
                        ],
                    )
                );
                if std::io::Write::flush(&mut std::io::stdout()).is_err() {
                    // 进度行刷新失败（例如输出管道已关闭）不影响安装。
                }
            };
            let result = install::install_loader_with_reporter(
                &install_dir,
                &install_version,
                loader,
                &java,
                &mirror,
                &mut reporter,
            );
            if printed {
                println!();
            }
            result
        }
        None => install::install(&install_dir, &install_version, &mirror),
    })
    .await
    .map_err(|error| CliError::Task(error.to_string()))??;
    Ok(result.version_id)
}

fn parse_layout(value: &str) -> Result<InstanceLayout, CliError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "version" => Ok(InstanceLayout::Version),
        "instance" => Ok(InstanceLayout::Instance),
        other => Err(usage("cli.error.layout", &[("layout", other)])),
    }
}

fn parse_loader(name: &str, version: Option<String>) -> Result<LoaderSpec, CliError> {
    let version = match version {
        Some(version) if !version.trim().is_empty() => LoaderVersion::Exact(version),
        _ => LoaderVersion::Latest,
    };
    match name.to_ascii_lowercase().as_str() {
        "fabric" => Ok(LoaderSpec::Fabric { version }),
        "quilt" => Ok(LoaderSpec::Quilt { version }),
        "forge" => Ok(LoaderSpec::Forge { version }),
        "neoforge" => Ok(LoaderSpec::NeoForge { version }),
        other => Err(CliError::UnknownLoader(other.to_owned())),
    }
}

async fn run_server(args: ServerArgs) -> Result<(), CliError> {
    match args.action {
        ServerAction::Install(args) => run_server_install(args).await,
        ServerAction::List => run_server_list(),
        ServerAction::Remove { server } => run_server_remove(&server),
        ServerAction::Start { server } => run_server_start(&server),
    }
}

async fn run_server_install(args: ServerInstallArgs) -> Result<(), CliError> {
    let config = LauncherConfig::load()?;
    let loader = parse_server_loader(&args.loader)?;
    let name = resolve_server_name(args.name.as_deref(), &args.version, loader);
    let dir = resolve_server_dir(args.dir, &name)?;
    let java = resolve_java_override(args.java, &config);
    let def = ServerDef {
        name: name.clone(),
        dir,
        minecraft_version: args.version,
        loader,
        loader_version: args.loader_version.unwrap_or_default(),
        java: java
            .map(|path| path.display().to_string())
            .unwrap_or_default(),
        memory_mb: args.memory.unwrap_or_else(server::default_memory_mb),
        port: args.port.unwrap_or(25565),
    };
    let mut servers = server::load()?;
    if servers.iter().any(|existing| existing.dir == def.dir) {
        return Err(CliError::Server(ServerError::Duplicate(
            def.dir.display().to_string(),
        )));
    }
    println!(
        "{}",
        tf(
            "cli.server.installing",
            &[
                ("name", name.as_str()),
                ("version", def.minecraft_version.as_str()),
                ("loader", loader.label()),
            ],
        )
    );
    let mirror = config.download_mirror.trim().to_owned();
    let accept_eula = args.accept_eula;
    let installed = tokio::task::spawn_blocking(move || {
        let mut reporter = |stage: String| println!("{stage}");
        server::install::install(&def, &mirror, accept_eula, &mut reporter)
    })
    .await
    .map_err(|error| CliError::Task(error.to_string()))??;
    let directory = installed.dir.display().to_string();
    server::add(&mut servers, installed)?;
    logging::info(&format!("installed server {} in {}", name, directory));
    println!(
        "{}",
        tf(
            "cli.server.installed",
            &[("name", name.as_str()), ("dir", directory.as_str())],
        )
    );
    Ok(())
}

fn run_server_list() -> Result<(), CliError> {
    let servers = server::load()?;
    if servers.is_empty() {
        println!("{}", t("cli.server.list_empty"));
        return Ok(());
    }
    for server in &servers {
        let directory = server.dir.display().to_string();
        println!(
            "{}",
            tf(
                "cli.server.item",
                &[
                    ("name", server.name.as_str()),
                    ("version", server.minecraft_version.as_str()),
                    ("loader", server.loader.label()),
                    ("dir", directory.as_str()),
                ],
            )
        );
    }
    Ok(())
}

fn run_server_remove(key: &str) -> Result<(), CliError> {
    let mut servers = server::load()?;
    let Some(removed) = server::remove(&mut servers, key)? else {
        return Err(usage("cli.server.not_found", &[("server", key)]));
    };
    logging::info(&format!("removed server {}", removed.name));
    println!(
        "{}",
        tf("cli.server.removed", &[("name", removed.name.as_str())])
    );
    Ok(())
}

fn run_server_start(key: &str) -> Result<(), CliError> {
    let servers = server::load()?;
    let Some(def) = server::find(&servers, key).cloned() else {
        return Err(usage("cli.server.not_found", &[("server", key)]));
    };
    if !def.installed() {
        return Err(usage("cli.server.not_installed", &[("server", key)]));
    }
    let directory = def.dir.display().to_string();
    let mut handle = server::process::ServerHandle::start(&def, |line| println!("{line}"))?;
    logging::info(&format!("started server {} in {}", def.name, directory));
    println!(
        "{}",
        tf("cli.server.started", &[("dir", directory.as_str())])
    );
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    loop {
        while let Ok(line) = rx.try_recv() {
            if line.trim().is_empty() {
                continue;
            }
            handle.send(&line)?;
        }
        if let Some(status) = handle.try_wait()? {
            let status = status.to_string();
            logging::info(&format!(
                "server {} exited with status {}",
                def.name, status
            ));
            println!(
                "{}",
                tf("cli.server.exited", &[("status", status.as_str())])
            );
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

fn parse_server_loader(name: &str) -> Result<ServerLoader, CliError> {
    match name.to_ascii_lowercase().as_str() {
        "" | "vanilla" => Ok(ServerLoader::Vanilla),
        "fabric" => Ok(ServerLoader::Fabric),
        "quilt" => Ok(ServerLoader::Quilt),
        "forge" => Ok(ServerLoader::Forge),
        "neoforge" => Ok(ServerLoader::NeoForge),
        other => Err(CliError::UnknownServerLoader(other.to_owned())),
    }
}

fn default_server_name(version: &str, loader: ServerLoader) -> String {
    if loader == ServerLoader::Vanilla {
        format!("server-{version}")
    } else {
        format!("server-{version}-{}", loader.label().to_ascii_lowercase())
    }
}

/// --name 为空时由版本与加载器推导默认名，否则同名服务器在列表里无法区分。
fn resolve_server_name(name: Option<&str>, version: &str, loader: ServerLoader) -> String {
    name.map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| default_server_name(version, loader))
}

fn resolve_server_dir(dir: Option<PathBuf>, name: &str) -> Result<PathBuf, CliError> {
    match dir {
        Some(dir) => Ok(dir),
        None => Ok(server::default_dir(name)?),
    }
}

async fn run_instance(args: InstanceArgs) -> Result<(), CliError> {
    match args.action {
        InstanceAction::List => run_instance_list(),
        InstanceAction::Create {
            version,
            name,
            minecraft_dir,
        } => run_instance_create(&version, name.as_deref(), minecraft_dir),
        InstanceAction::Remove { instance } => run_instance_remove(&instance),
    }
}

fn run_instance_create(
    version: &str,
    name: Option<&str>,
    minecraft_dir: Option<PathBuf>,
) -> Result<(), CliError> {
    let config = LauncherConfig::load()?;
    let minecraft_dir = resolve_minecraft_dir(minecraft_dir, &config)?;
    let layout = config
        .layout_for_dir(&minecraft_dir)
        .unwrap_or(InstanceLayout::Version);
    let installed = install::installed_versions(&minecraft_dir)
        .map_err(|error| mc_launcher_core::LauncherError::Io { source: error })?;
    if !installed.iter().any(|id| id == version) {
        return Err(usage(
            "cli.error.version_not_installed",
            &[("version", version)],
        ));
    }
    let name = name.unwrap_or("");
    let created = instance::create_for_version(&minecraft_dir, version, name, layout, "local")?;
    logging::info(&format!(
        "created instance {} for version {} in {}",
        created.id(),
        version,
        minecraft_dir.display()
    ));
    report_instance_created(&created);
    Ok(())
}

/// 输出「实例已创建」一行；install 与 instance create 共用同一文案格式。
fn report_instance_created(instance: &instance::Instance) {
    let game_dir = instance.game_dir.display().to_string();
    println!(
        "{}",
        tf(
            "cli.instance.created",
            &[
                ("name", instance.display_name()),
                ("id", instance.id()),
                ("dir", game_dir.as_str()),
            ],
        )
    );
}

/// 扫描独立实例，以及未被任何实例覆盖的旧版本。
fn list_entries(minecraft_dir: &Path) -> Result<(instance::ScanResult, Vec<String>), CliError> {
    let scan = instance::scan(minecraft_dir);
    let versions = install::installed_versions(minecraft_dir)
        .map_err(|error| mc_launcher_core::LauncherError::Io { source: error })?;
    let shadowed: std::collections::HashSet<&str> = scan
        .instances
        .iter()
        .map(|instance| instance.record.version_id.as_str())
        .collect();
    let legacy = versions
        .into_iter()
        .filter(|version| !shadowed.contains(version.as_str()))
        .collect();
    Ok((scan, legacy))
}

fn run_instance_list() -> Result<(), CliError> {
    let config = LauncherConfig::load()?;
    let minecraft_dir = resolve_minecraft_dir(None, &config)?;
    let dir = minecraft_dir.display().to_string();
    let (scan, legacy) = list_entries(&minecraft_dir)?;
    if scan.instances.is_empty() && legacy.is_empty() {
        println!("{}", tf("cli.instance.none", &[("dir", dir.as_str())]));
        return Ok(());
    }
    println!(
        "{}",
        tf("cli.instance.list_header", &[("dir", dir.as_str())])
    );
    for instance in &scan.instances {
        println!(
            "{}",
            tf(
                "cli.instance.item",
                &[
                    ("name", instance.display_name()),
                    ("id", instance.id()),
                    ("version", instance.record.version_id.as_str()),
                    ("source", instance.record.source.as_str()),
                ],
            )
        );
    }
    for version in &legacy {
        let name = config.instance_name(version);
        if name.is_empty() {
            println!("  {version}");
        } else {
            println!("    {name}  ({version})");
        }
    }
    for warning in &scan.warnings {
        println!(
            "{}",
            tf("cli.instance.warning", &[("warning", warning.as_str())])
        );
    }
    Ok(())
}

fn run_instance_remove(query: &str) -> Result<(), CliError> {
    let config = LauncherConfig::load()?;
    let minecraft_dir = resolve_minecraft_dir(None, &config)?;
    let Some(instance) = instance::find(&minecraft_dir, query) else {
        return Err(usage(
            "cli.error.instance_not_found",
            &[("instance", query)],
        ));
    };
    let id = instance.record.id.clone();
    instance::remove(&minecraft_dir, &id)?;
    println!(
        "{}",
        tf("cli.instance.removed", &[("instance", id.as_str())])
    );
    logging::info(&format!(
        "removed instance {id} from {}",
        minecraft_dir.display()
    ));
    Ok(())
}

async fn run_launch(args: LaunchArgs) -> Result<(), CliError> {
    validate_memory(args.memory)?;
    let config = LauncherConfig::load()?;
    // 后续 launch_from_* 还要借用 args，这里克隆目录而不是移动字段。
    let minecraft_dir = resolve_minecraft_dir(args.minecraft_dir.clone(), &config)?;
    let managed = instance::find(&minecraft_dir, &args.version);
    let installed = install::installed_versions(&minecraft_dir)
        .map_err(|error| mc_launcher_core::LauncherError::Io { source: error })?;
    let (version_id, default_game_dir, java, isolate, memory_mb) = match managed {
        Some(instance) => launch_from_instance(&args, &config, instance),
        None => launch_from_version(&args, &config, &installed)?,
    };
    let game_dir = args.game_dir.clone().or(default_game_dir);

    let auth = Auth::new()?;
    let session = auth.refresh_current().await?;
    if session.state == SessionState::Offline {
        auth.ensure_offline_allowed().await?;
    }
    let token;
    let account = if session.state == SessionState::Offline {
        LaunchAccount::Offline(&session.profile)
    } else {
        token = auth.current_game_token().await?;
        LaunchAccount::Microsoft(&token)
    };
    let mut child = launch::launch(LaunchRequest {
        minecraft_dir: &minecraft_dir,
        version_id: &version_id,
        account,
        java: java.as_deref(),
        java_candidates: &config.java_versions,
        game_dir: game_dir.as_deref(),
        isolated: isolate,
        memory_mb,
    })?;
    println!(
        "{}",
        tf(
            "cli.launch.launched",
            &[
                ("name", args.version.as_str()),
                ("pid", child.id().to_string().as_str()),
            ],
        )
    );
    logging::info(&format!(
        "launched version {}, pid {}",
        args.version,
        child.id()
    ));
    // 子进程继承终端输出，不等到它退出就交还 shell 会把游戏日志和提示符搅在一起
    let status = child.wait().map_err(AuthError::from)?;
    if !status.success() {
        return Err(CliError::Game(status));
    }
    Ok(())
}

/// 托管实例的启动参数：独立实例始终使用自己的游戏目录，隔离开关只对旧版本生效。
fn launch_from_instance(
    args: &LaunchArgs,
    config: &LauncherConfig,
    instance: instance::Instance,
) -> (String, Option<PathBuf>, Option<PathBuf>, bool, u32) {
    let record = instance.record;
    let java = match args.java.clone() {
        Some(java) => Some(java),
        None => configured_java(&record.java_path).or_else(|| configured_java(&config.java_path)),
    };
    let memory_mb = args.memory.unwrap_or_else(|| {
        if record.memory_mb > 0 {
            record.memory_mb
        } else {
            config.memory_mb
        }
    });
    (
        record.version_id,
        Some(instance.game_dir),
        java,
        false,
        memory_mb,
    )
}

/// 旧版本（非托管实例）的启动参数；版本必须已安装在目录中。
fn launch_from_version(
    args: &LaunchArgs,
    config: &LauncherConfig,
    installed: &[String],
) -> Result<(String, Option<PathBuf>, Option<PathBuf>, bool, u32), CliError> {
    if !installed.iter().any(|id| id == &args.version) {
        return Err(usage(
            "cli.error.version_not_installed",
            &[("version", args.version.as_str())],
        ));
    }
    let java = match args.java.clone() {
        Some(java) => Some(java),
        None => configured_java(config.effective_java(&args.version)),
    };
    let isolate = if args.isolate {
        true
    } else if args.no_isolate {
        false
    } else {
        config.effective_isolate(&args.version)
    };
    let memory_mb = args
        .memory
        .unwrap_or_else(|| config.effective_memory(&args.version));
    Ok((args.version.clone(), None, java, isolate, memory_mb))
}

/// Print the versions installed in the active Minecraft directory.
fn run_list() -> Result<(), CliError> {
    let config = LauncherConfig::load()?;
    let minecraft_dir = resolve_minecraft_dir(None, &config)?;
    let dir = minecraft_dir.display().to_string();
    let (scan, legacy) = list_entries(&minecraft_dir)?;
    if scan.instances.is_empty() && legacy.is_empty() {
        println!("{}", tf("cli.list.none", &[("dir", dir.as_str())]));
        return Ok(());
    }
    println!("{}", tf("cli.list.header", &[("dir", dir.as_str())]));
    for instance in &scan.instances {
        println!("  {}  ({})", instance.display_name(), instance.record.id);
    }
    for version in &legacy {
        let name = config.instance_name(version);
        if name.is_empty() {
            println!("  {version}");
        } else {
            println!("  {name}  ({version})");
        }
    }
    Ok(())
}

/// Print the Java runtimes found on this machine, marking the configured one.
fn run_java_list() -> Result<(), CliError> {
    let config = LauncherConfig::load()?;
    let minecraft_dir = resolve_minecraft_dir(None, &config)?;
    let selected = config.java_path.trim();
    let runtimes = java::discover(&minecraft_dir, &config.java_versions);
    println!("{}", t("settings.java.installed"));
    if runtimes.is_empty() {
        println!("{}", t("cli.java.none"));
        return Ok(());
    }
    for runtime in &runtimes {
        let path = runtime.executable.display().to_string();
        let marker = if path == selected {
            format!(" {}", t("cli.java.selected"))
        } else {
            String::new()
        };
        println!("Java {}{}  {}", runtime.version, marker, path);
    }
    Ok(())
}

async fn run_search(args: SearchArgs) -> Result<(), CliError> {
    let kind = modrinth::ProjectType::from(args.kind);
    let loader = if kind == modrinth::ProjectType::Mod {
        args.loader.as_deref()
    } else {
        None
    };
    let result = modrinth::search(ModSearchRequest {
        query: args.query.as_deref().unwrap_or(""),
        project_type: kind,
        game_version: args.minecraft.as_deref(),
        loader,
        offset: 0,
    })
    .await?;
    if result.hits.is_empty() {
        println!("{}", t("cli.search.none"));
        return Ok(());
    }
    for hit in &result.hits {
        let downloads = group_thousands(hit.downloads);
        println!(
            "{}",
            tf(
                "cli.search.hit",
                &[
                    ("title", hit.title.as_str()),
                    ("downloads", downloads.as_str())
                ],
            )
        );
        println!("  https://modrinth.com/{}/{}", kind.url_segment(), hit.slug);
    }
    println!();
    let total_hits = group_thousands(result.total_hits);
    let shown = result.hits.len().to_string();
    println!(
        "{}",
        tf(
            "cli.search.results",
            &[("total", total_hits.as_str()), ("shown", shown.as_str())]
        )
    );
    Ok(())
}

async fn run_download(args: DownloadArgs) -> Result<(), CliError> {
    let kind = modrinth::ProjectType::from(args.kind);
    if kind == modrinth::ProjectType::Modpack {
        return Err(usage("cli.error.modpack_command", &[]));
    }
    let game_version = args.minecraft.trim();
    if game_version.is_empty() {
        return Err(usage("cli.error.minecraft_empty", &[]));
    }
    let loader = args.loader.as_deref().map(str::trim).unwrap_or("");
    if kind == modrinth::ProjectType::Mod && loader.is_empty() {
        return Err(usage("cli.error.mods_loader", &[]));
    }

    let target = download_target(&args, kind)?;

    let outcome = match kind {
        modrinth::ProjectType::Mod => {
            modrinth::install_with_dependencies(
                &args.project,
                game_version,
                loader,
                &target,
                &mut |_| {},
            )
            .await?
        }
        _ => modrinth::install_content(&args.project, game_version, &target, &mut |_| {}).await?,
    };
    for installed in &outcome.installed {
        println!(
            "{}",
            tf(
                "cli.install.installed_detail",
                &[
                    ("name", installed.filename.as_str()),
                    ("version", installed.version_number.as_str()),
                ],
            )
        );
    }
    logging::info(&format!(
        "downloaded {} file(s) into {}",
        outcome.installed.len(),
        target.display()
    ));
    let directory = target.display().to_string();
    println!("{}", tf("common.saved_to", &[("path", directory.as_str())]));
    if !outcome.skipped.is_empty() {
        let skipped = outcome.skipped.join(", ");
        println!(
            "{}",
            tf(
                "content.missing_dependencies",
                &[("list", skipped.as_str())]
            )
        );
    }
    Ok(())
}

/// 没有 --target 时按内容类型推导落盘目录；实例开启版本隔离时写入 versions/<id>。
fn download_target(args: &DownloadArgs, kind: modrinth::ProjectType) -> Result<PathBuf, CliError> {
    if let Some(dir) = args.target.as_ref() {
        return Ok(dir.clone());
    }
    let config = LauncherConfig::load()?;
    // 这里只读取路径，克隆以免把 args.minecraft_dir 移出后无法再借用其它字段。
    let base = resolve_minecraft_dir(args.minecraft_dir.clone(), &config)?;
    let isolate = args.instance.as_deref().map_or(config.isolate, |instance| {
        config.effective_isolate(instance)
    });
    let game_dir = match args.instance.as_deref() {
        Some(instance) if isolate => base.join("versions").join(instance),
        _ => base,
    };
    match kind {
        modrinth::ProjectType::Mod => Ok(game_dir.join("mods")),
        modrinth::ProjectType::ResourcePack => Ok(game_dir.join("resourcepacks")),
        modrinth::ProjectType::ShaderPack => Ok(game_dir.join("shaderpacks")),
        modrinth::ProjectType::DataPack => {
            let world = args.world.as_deref().map(str::trim).unwrap_or("");
            if world.is_empty() {
                return Err(usage("cli.error.datapack_world", &[]));
            }
            Ok(game_dir.join("saves").join(world).join("datapacks"))
        }
        modrinth::ProjectType::Modpack => Err(usage("cli.error.modpack_command", &[])),
    }
}

async fn run_modpack(args: ModpackArgs) -> Result<(), CliError> {
    match args.action {
        ModpackAction::Install(args) => run_modpack_install(args).await,
        ModpackAction::Info { file } => {
            ensure_modpack_file(&file)?;
            let pack = modpack::inspect(&file)
                .await
                .map_err(|error| CliError::Task(error.to_string()))?;
            println!(
                "{}",
                tf(
                    "cli.modpack.title",
                    &[
                        ("name", pack.name.as_str()),
                        ("version", pack.version.as_str())
                    ]
                )
            );
            println!(
                "{}",
                tf(
                    "cli.modpack.provider",
                    &[("provider", pack.provider.name())]
                )
            );
            println!(
                "{}",
                tf(
                    "cli.modpack.minecraft",
                    &[("version", pack.game_version.as_str())]
                )
            );
            if let Some(loader) = &pack.loader {
                println!(
                    "{}",
                    tf(
                        "cli.modpack.loader",
                        &[("loader", modpack::describe_loader(loader).as_str())],
                    )
                );
            }
            if !pack.author.trim().is_empty() {
                println!(
                    "{}",
                    tf("cli.modpack.author", &[("author", pack.author.as_str())])
                );
            }
            if !pack.description.trim().is_empty() {
                println!("{}", pack.description);
            }
            let files = pack.installable_files(true).to_string();
            let size = human_size(pack.installable_bytes(true));
            println!(
                "{}",
                tf(
                    "cli.modpack.files",
                    &[("files", files.as_str()), ("size", size.as_str())],
                )
            );
            Ok(())
        }
    }
}

async fn run_modpack_install(args: ModpackInstallArgs) -> Result<(), CliError> {
    ensure_modpack_file(&args.file)?;
    logging::info(&format!("installing modpack {}", args.file.display()));
    let mut config = LauncherConfig::load()?;
    let minecraft_dir = resolve_minecraft_dir(args.minecraft_dir, &config)?;
    let layout = config
        .layout_for_dir(&minecraft_dir)
        .unwrap_or(InstanceLayout::Version);
    let java = resolve_java_override(args.java, &config).unwrap_or_else(|| PathBuf::from("java"));
    let mirror = config.download_mirror.trim().to_owned();
    let name = modpack_instance_name(args.name.as_deref(), &args.file);
    let instance_id = instance::unique_id(&minecraft_dir, &name);
    let game_dir = (layout == InstanceLayout::Instance).then(|| {
        minecraft_dir
            .join("instances")
            .join(&instance_id)
            .join(instance::DEFAULT_GAME_DIR)
    });
    let options = InstallOptions {
        minecraft_dir: &minecraft_dir,
        java: &java,
        mirror: &mirror,
        with_optional: args.with_optional,
        game_dir: game_dir.as_deref(),
    };
    println!("{}", t("modpack.installing"));
    let reporter = Arc::new(|progress: PackProgress| {
        let line = progress.describe();
        if line.is_empty() {
            return;
        }
        print!("\r{line}");
        if std::io::Write::flush(&mut std::io::stdout()).is_err() {
            // 进度行刷新失败（例如输出管道已关闭）不影响安装。
        }
    });
    let report = modpack::install_file(&args.file, &options, reporter)
        .await
        .map_err(|error| CliError::Task(error.to_string()));
    println!();
    let report = report?;
    logging::info(&format!(
        "installed modpack as version {} in {}",
        report.version_id,
        report.game_dir.display()
    ));
    let mut record = InstanceRecord::new(instance_id, name, report.version_id.clone());
    record.source = "modpack".to_owned();
    record.layout = layout;
    if layout == InstanceLayout::Version {
        record.game_dir = format!("versions/{}", report.version_id);
    }
    let created = instance::create(&minecraft_dir, record, false)?;
    config.register_dir(&minecraft_dir.display().to_string());
    config.save()?;
    logging::info(&format!(
        "installed modpack as instance {} in {}",
        created.id(),
        minecraft_dir.display()
    ));
    print_modpack_install_report(&report);
    Ok(())
}

/// 打印整合包安装结果；只有存在被跳过的可选文件时才追加提示。
fn print_modpack_install_report(report: &modpack::InstallReport) {
    println!(
        "{}",
        tf(
            "modpack.installed",
            &[("version", report.version_id.as_str())]
        )
    );
    println!("{}", report.timings.summary());
    let files = report.files.to_string();
    let overrides = report.overrides.to_string();
    println!(
        "{}",
        tf(
            "modpack.installed_detail",
            &[("files", files.as_str()), ("overrides", overrides.as_str())]
        )
    );
    if !report.excluded.is_empty() {
        let skipped = report.excluded.join(", ");
        println!(
            "{}",
            tf("modpack.skipped_optional", &[("files", skipped.as_str())])
        );
    }
    let game_dir = report.game_dir.display().to_string();
    println!("{}", tf("common.saved_to", &[("path", game_dir.as_str())]));
}

#[cfg(feature = "self-update")]
async fn run_update(args: UpdateArgs) -> Result<(), CliError> {
    let current = env!("CARGO_PKG_VERSION");
    let Some(release) = update::check().await? else {
        logging::info(&format!(
            "launcher update check: already latest ({current})"
        ));
        println!("{}", tf("cli.update.latest", &[("version", current)]));
        return Ok(());
    };
    if args.check {
        println!(
            "{}",
            tf(
                "cli.update.available",
                &[("current", current), ("version", release.version.as_str())],
            )
        );
        logging::info(&format!(
            "launcher update available: {} (current {current})",
            release.version
        ));
        return Ok(());
    }
    println!(
        "{}",
        tf(
            "cli.update.downloading",
            &[("version", release.version.as_str())]
        )
    );
    update::install(&release).await?;
    logging::info(&format!(
        "updated launcher from {current} to {}",
        release.version
    ));
    println!(
        "{}",
        tf(
            "cli.update.updated",
            &[("version", release.version.as_str())]
        )
    );
    Ok(())
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn group_thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut output = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, character) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            output.push(',');
        }
        output.push(character);
    }
    output
}

fn validate_java_path(path: &Path) -> Result<(), CliError> {
    if !path.is_file() {
        let text = path.display().to_string();
        return Err(usage(
            "cli.error.java_not_found",
            &[("path", text.as_str())],
        ));
    }
    Ok(())
}

fn run_config(action: ConfigAction) -> Result<(), CliError> {
    let mut config = LauncherConfig::load()?;
    match action {
        ConfigAction::Show => run_config_show(&config),
        ConfigAction::Set {
            minecraft_dir,
            java,
            isolate,
            no_isolate,
            memory,
        } => run_config_set(
            &mut config,
            minecraft_dir,
            java,
            isolate,
            no_isolate,
            memory,
        ),
        ConfigAction::Dir {
            add,
            use_dir,
            remove,
            name,
            layout,
        } => run_config_dir(&mut config, add, use_dir, remove, name, layout),
        ConfigAction::Instance {
            version,
            global,
            isolate,
            no_isolate,
            java,
            memory,
        } => run_config_instance(
            &mut config,
            version,
            global,
            isolate,
            no_isolate,
            java,
            memory,
        ),
    }
}

/// 打印全局配置与已登记的目录。
fn run_config_show(config: &LauncherConfig) -> Result<(), CliError> {
    let path = config::path()?;
    let path = path.display().to_string();
    println!("{}", tf("cli.config.file", &[("path", path.as_str())]));
    let java = if config.java_path.trim().is_empty() {
        t("settings.java.auto")
    } else {
        config.java_path.trim()
    };
    println!("{}", tf("cli.config.java_path", &[("path", java)]));
    let memory = memory_label(config.memory_mb);
    println!(
        "{}",
        tf("cli.config.memory", &[("memory", memory.as_str())])
    );
    if !config.java_versions.is_empty() {
        println!("{}", t("cli.java.known"));
        for path in &config.java_versions {
            println!("  {path}");
        }
    }
    println!(
        "{}",
        tf(
            "common.version_isolation",
            &[("value", yes_no(config.isolate))]
        )
    );
    print_dirs(config);
    Ok(())
}

/// 更新全局项；只有显式传入的字段才会被修改。
fn run_config_set(
    config: &mut LauncherConfig,
    minecraft_dir: Option<PathBuf>,
    java: Option<PathBuf>,
    isolate: bool,
    no_isolate: bool,
    memory: Option<u32>,
) -> Result<(), CliError> {
    validate_memory(memory)?;
    if let Some(dir) = minecraft_dir {
        config.select_dir(&dir.display().to_string());
    }
    if let Some(java) = java {
        validate_java_path(&java)?;
        config.java_path = java.display().to_string();
    }
    if isolate {
        config.isolate = true;
    } else if no_isolate {
        config.isolate = false;
    }
    if let Some(memory) = memory {
        config.memory_mb = memory;
    }
    let path = config.save()?;
    let path = path.display().to_string();
    println!("{}", tf("common.config_saved", &[("path", path.as_str())]));
    Ok(())
}

/// 管理已登记的目录；add / use / remove 三种动作互斥。
fn run_config_dir(
    config: &mut LauncherConfig,
    add: Option<PathBuf>,
    use_dir: Option<PathBuf>,
    remove: Option<PathBuf>,
    name: Option<String>,
    layout: Option<String>,
) -> Result<(), CliError> {
    let layout = match layout {
        Some(value) => Some(parse_layout(&value)?),
        None => None,
    };
    let selected = [add.is_some(), use_dir.is_some(), remove.is_some()]
        .iter()
        .filter(|chosen| **chosen)
        .count();
    if selected > 1 {
        return Err(usage("cli.dir.one_action", &[]));
    }
    if name.is_some() && add.is_none() && use_dir.is_none() {
        return Err(usage("cli.dir.name_requires_target", &[]));
    }
    if let Some(path) = add {
        config_dir_add(config, &path, layout, name)?;
    } else if let Some(path) = use_dir {
        config_dir_use(config, &path, layout, name)?;
    } else if let Some(path) = remove {
        config_dir_remove(config, &path)?;
    } else {
        print_dirs(config);
        return Ok(());
    }
    let path = config.save()?;
    let path = path.display().to_string();
    println!("{}", tf("common.config_saved", &[("path", path.as_str())]));
    Ok(())
}

/// 登记新目录并设为活动；--name 只写到活动目录。
fn config_dir_add(
    config: &mut LauncherConfig,
    path: &Path,
    layout: Option<InstanceLayout>,
    name: Option<String>,
) -> Result<(), CliError> {
    if !path.is_dir() {
        let text = path.display().to_string();
        return Err(usage(
            "cli.error.directory_not_found",
            &[("path", text.as_str())],
        ));
    }
    let text = path.display().to_string();
    config.select_dir_with_layout(&text, layout.unwrap_or(InstanceLayout::Version));
    if let Some(name) = name {
        if let Some(dir) = config.active_dir_mut() {
            dir.name = name;
        }
    }
    Ok(())
}

/// 把已登记的目录设为活动，并可顺带更新布局与显示名称。
fn config_dir_use(
    config: &mut LauncherConfig,
    path: &Path,
    layout: Option<InstanceLayout>,
    name: Option<String>,
) -> Result<(), CliError> {
    let text = path.display().to_string();
    let index = config
        .dir_index(&text)
        .ok_or_else(|| usage("cli.dir.not_found", &[("path", text.as_str())]))?;
    config.active_minecraft_dir = config.minecraft_dirs[index].path.clone();
    if let Some(layout) = layout {
        config.minecraft_dirs[index].layout = layout;
    }
    if let Some(name) = name {
        config.minecraft_dirs[index].name = name;
    }
    Ok(())
}

/// 移除目录登记；至少保留一个目录。
fn config_dir_remove(config: &mut LauncherConfig, path: &Path) -> Result<(), CliError> {
    let text = path.display().to_string();
    let index = config
        .dir_index(&text)
        .ok_or_else(|| usage("cli.dir.not_found", &[("path", text.as_str())]))?;
    if config.minecraft_dirs.len() <= 1 {
        return Err(usage("cli.dir.keep_one", &[]));
    }
    config.minecraft_dirs.remove(index);
    Ok(())
}

/// 使用全局配置或为单个实例设置覆盖；托管实例与旧版本的存储位置不同。
fn run_config_instance(
    config: &mut LauncherConfig,
    version: String,
    global: bool,
    isolate: bool,
    no_isolate: bool,
    java: Option<PathBuf>,
    memory: Option<u32>,
) -> Result<(), CliError> {
    // 实例覆盖只作用于当前目录，避免不同目录下的同名版本互相影响
    validate_memory(memory)?;
    if config.minecraft_dirs.is_empty() {
        config.select_dir(config::DEFAULT_MINECRAFT_DIR);
    }
    let minecraft_dir = resolve_minecraft_dir(None, config)?;
    if let Some(instance) = instance::find(&minecraft_dir, &version) {
        if !global && !isolate && !no_isolate && java.is_none() && memory.is_none() {
            return Err(usage("cli.error.instance_flags", &[]));
        }
        return save_instance_record(
            &minecraft_dir,
            &version,
            instance.record,
            global,
            java,
            memory,
        );
    }
    let dir = config
        .active_dir_mut()
        .expect("a minecraft directory exists after select_dir");
    if global {
        dir.instances.insert(
            version.clone(),
            InstanceConfig {
                use_global: true,
                ..Default::default()
            },
        );
    } else {
        save_version_override(dir, &version, isolate, no_isolate, java, memory)?;
    }
    let path = config.save()?;
    let path = path.display().to_string();
    println!(
        "{}",
        tf(
            "cli.config.instance_saved",
            &[("instance", version.as_str()), ("path", path.as_str())],
        )
    );
    Ok(())
}

/// 写回托管实例的覆盖项；--global 清空覆盖回到全局配置。
fn save_instance_record(
    minecraft_dir: &Path,
    version: &str,
    mut record: instance::InstanceRecord,
    global: bool,
    java: Option<PathBuf>,
    memory: Option<u32>,
) -> Result<(), CliError> {
    if global {
        record.java_path.clear();
        record.memory_mb = 0;
    } else {
        // 独立实例始终使用自己的游戏目录，隔离开关不再适用
        if let Some(java) = java {
            validate_java_path(&java)?;
            record.java_path = java.display().to_string();
        }
        if let Some(memory) = memory {
            record.memory_mb = memory;
        }
    }
    instance::save(minecraft_dir, &record)?;
    let path = instance::record_path(minecraft_dir, &record.id);
    println!(
        "{}",
        tf(
            "cli.config.instance_saved",
            &[
                ("instance", version),
                ("path", path.display().to_string().as_str())
            ],
        )
    );
    Ok(())
}

/// 写回全局配置里的版本覆盖（旧版本）；至少要指定一项具体配置。
fn save_version_override(
    dir: &mut config::MinecraftDirConfig,
    version: &str,
    isolate: bool,
    no_isolate: bool,
    java: Option<PathBuf>,
    memory: Option<u32>,
) -> Result<(), CliError> {
    if !isolate && !no_isolate && java.is_none() && memory.is_none() {
        return Err(usage("cli.error.instance_flags", &[]));
    }
    let entry = dir.instances.entry(version.to_owned()).or_default();
    entry.use_global = false;
    if isolate {
        entry.isolate = true;
    } else if no_isolate {
        entry.isolate = false;
    }
    if let Some(java) = java {
        validate_java_path(&java)?;
        entry.java_path = java.display().to_string();
    }
    if let Some(memory) = memory {
        entry.memory_mb = memory;
    }
    Ok(())
}

fn configured_java(value: &str) -> Option<PathBuf> {
    let value = value.trim();
    (!value.is_empty()).then(|| PathBuf::from(value))
}

/// install 系列命令共用的 Java 选择顺序：命令行覆盖 → 全局配置 → 系统探测。
fn resolve_java_override(java: Option<PathBuf>, config: &LauncherConfig) -> Option<PathBuf> {
    java.or_else(|| configured_java(&config.java_path))
        .or_else(|| get_java_executable().map(PathBuf::from))
}

/// modpack info 与 install 共用同一条「压缩包不存在」错误文案。
fn ensure_modpack_file(file: &Path) -> Result<(), CliError> {
    if file.exists() {
        return Ok(());
    }
    let path = file.display().to_string();
    Err(usage(
        "cli.error.modpack_file_not_found",
        &[("path", path.as_str())],
    ))
}

/// 整合包实例名优先取 --name，其次压缩包文件名，最后回退固定名称。
fn modpack_instance_name(name: Option<&str>, file: &Path) -> String {
    name.map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            file.file_stem()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "modpack".to_owned())
}

fn validate_memory(memory: Option<u32>) -> Result<(), CliError> {
    let Some(memory) = memory.filter(|value| *value > config::MAX_MEMORY_MB) else {
        return Ok(());
    };
    let value = memory.to_string();
    let max = config::MAX_MEMORY_MB.to_string();
    Err(usage(
        "cli.error.memory_range",
        &[("value", value.as_str()), ("max", max.as_str())],
    ))
}

fn memory_label(memory_mb: u32) -> String {
    if memory_mb == 0 {
        t("settings.memory_auto").to_owned()
    } else {
        format!("{memory_mb} MB")
    }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        t("common.on")
    } else {
        t("common.off")
    }
}

fn resolve_minecraft_dir(
    dir: Option<PathBuf>,
    config: &LauncherConfig,
) -> Result<PathBuf, AuthError> {
    if let Some(dir) = dir {
        return Ok(dir);
    }
    let configured = config.active_dir().map(|dir| dir.path.trim()).unwrap_or("");
    if !configured.is_empty() {
        return Ok(PathBuf::from(configured));
    }
    Ok(std::env::current_dir()?.join(config::DEFAULT_MINECRAFT_DIR))
}

fn print_dirs(config: &LauncherConfig) {
    if config.minecraft_dirs.is_empty() {
        println!("{}", t("cli.config.dirs_none"));
        return;
    }
    println!("{}", t("cli.config.dirs"));
    let active = config.active_index();
    for (index, dir) in config.minecraft_dirs.iter().enumerate() {
        print_dir_entry(index, active, dir);
    }
}

fn print_dir_entry(index: usize, active: Option<usize>, dir: &config::MinecraftDirConfig) {
    let path = dir.path.trim();
    let name = dir.name.trim();
    let layout = match dir.layout {
        InstanceLayout::Version => "version",
        InstanceLayout::Instance => "instance",
    };
    let label = if name.is_empty() {
        format!("{path}  [{layout}]")
    } else {
        format!("{name}  ({path})  [{layout}]")
    };
    let marker = if active == Some(index) {
        t("cli.config.dir_active")
    } else {
        ""
    };
    println!(
        "{}",
        tf(
            "cli.config.dir_item",
            &[("label", label.as_str()), ("active", marker)],
        )
    );
    if dir.instances.is_empty() {
        return;
    }
    println!("{}", t("cli.config.overrides"));
    for (id, entry) in &dir.instances {
        print_instance_entry(id, entry);
    }
}

fn print_instance_entry(id: &str, entry: &InstanceConfig) {
    if entry.use_global {
        println!("{}", tf("cli.config.instance_global", &[("instance", id)]));
        return;
    }
    let java = if entry.java_path.trim().is_empty() {
        t("common.global_paren").to_owned()
    } else {
        entry.java_path.trim().to_owned()
    };
    let memory = if entry.memory_mb == 0 {
        t("common.global_paren").to_owned()
    } else {
        memory_label(entry.memory_mb)
    };
    println!(
        "{}",
        tf(
            "cli.config.instance_detail",
            &[
                ("instance", id),
                ("isolate", yes_no(entry.isolate)),
                ("java", java.as_str()),
                ("memory", memory.as_str()),
            ],
        )
    );
}

fn print_accounts(auth: &Auth) -> Result<(), AuthError> {
    let accounts = auth.list()?;
    if accounts.is_empty() {
        println!("{}", t("cli.account.none"));
        return Ok(());
    }
    let active = auth.active_uuid()?;
    for account in accounts {
        let marker = if active.as_deref() == Some(account.profile.id.as_str()) {
            "*"
        } else {
            " "
        };
        println!("{}", account_line(marker, &account));
    }
    Ok(())
}

fn account_line(marker: &str, account: &AccountSession) -> String {
    let state = match account.state {
        SessionState::Valid => t("account.state.valid"),
        SessionState::NeedsRelogin => t("account.state.relogin"),
        SessionState::Offline => t("account.state.offline"),
    };
    format!(
        "{marker} {}  {}  {state}",
        account.profile.name, account.profile.id
    )
}
