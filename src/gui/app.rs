use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};

use eframe::egui;
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;

use mc_launcher_core::loader::LoaderKind;
use mc_launcher_core::loader::common::{LoaderSpec, LoaderVersion};

use crate::core::auth::{AccountSession, Auth, AuthError, SessionState};
use crate::core::config::{ConfigError, DEFAULT_MINECRAFT_DIR, LauncherConfig};
use crate::core::i18n::{self, Language, t, tf};
use crate::core::install::{self, AvailableVersion};
use crate::core::instance::{self, InstanceLayout};
use crate::core::java::{self, JavaRuntime};
use crate::core::logging;
use crate::core::modpack;
use crate::core::modrinth::{
    InstallOutcome, InstalledMod, ModSearchHit, ModSearchResult, ProjectType,
};
use crate::core::region::Region;
use crate::core::server::{self, ServerDef};
use crate::core::tasks::{TaskEvent, TaskManager};
#[cfg(feature = "self-update")]
use crate::core::update::{self, Release};

use super::background::contour::paint_contour_background;

/// Records which jar each installed mod slug maps to, so the UI can tell that a mod is installed.
pub(crate) const MOD_MANIFEST_FILE: &str = ".lyys_mods.json";

#[derive(Clone, Copy)]
pub(crate) enum Task {
    Login,
    Launch,
}

pub(crate) enum Message {
    Log(String),
    TaskDone(Task),
    TaskEvent(TaskEvent),
    Versions(Result<Vec<AvailableVersion>, String>),
    LoaderVersions {
        key: (LoaderChoice, String),
        result: Result<Vec<String>, String>,
    },
    ModSearch {
        page: u32,
        result: Result<ModSearchResult, String>,
    },
    ModInstalled {
        dir: PathBuf,
        game_version: String,
        loader: String,
        kind: ProjectType,
        result: Result<InstallOutcome, String>,
    },
    /// 内容下载的行内进度文本。
    ModProgress(String),
    ModUpdates {
        dir: PathBuf,
        updates: HashMap<String, (String, String)>,
    },
    JavaVersions(Vec<JavaRuntime>),
    ModpackProgress(String),
    ModpackDone {
        /// 发起安装时使用的 Minecraft 目录。
        dir: PathBuf,
        result: Result<modpack::InstallReport, String>,
        /// 新实例的 (id, 显示名, 布局)。
        instance: Option<(String, String, InstanceLayout)>,
    },
    /// 系统文件夹选择框的结果；`None` 表示用户取消或当前环境不支持。
    DirPicked {
        target: DirPickTarget,
        path: Option<String>,
    },
    /// 地区检测结果；`None` 表示时区和 IP 都没能判断出来。
    Region(Option<Region>),
    OfflineAdded {
        name: String,
        result: Result<(), AuthError>,
    },
    /// 服务端安装阶段说明。
    ServerProgress(String),
    /// 服务端安装结果；成功时携带解析后的定义。
    ServerInstalled(Result<ServerDef, String>),
    /// 服务端控制台输出的一行。
    ServerLine(String),
    /// 存档地图的一次渲染结果；`seq` 用于丢弃过期的视口渲染。
    MapRendered {
        seq: u64,
        result: Result<crate::core::worldmap::MapImage, String>,
    },
    /// 自更新检查结果；`Some(release)` 表示发现了可用的新版本。
    #[cfg(feature = "self-update")]
    UpdateChecked(Result<Option<Release>, String>),
    /// 自更新下载安装结果；`Ok` 携带新版本号。
    #[cfg(feature = "self-update")]
    UpdateInstalled(Result<String, String>),
}

/// 设置页自更新区块的状态。
#[cfg(feature = "self-update")]
#[derive(PartialEq)]
pub(crate) enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Installing,
    Installed(String),
    Failed(String),
}

/// 文件夹选择框的用途，决定结果写回哪里。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirPickTarget {
    /// 设置页“添加目录”输入框。
    NewDir,
    /// 设置页某个已登记目录的路径。
    Existing(usize),
    /// 安装页/启动页的目录切换器。
    Switch,
    /// 服务端安装表单的目录输入框。
    ServerDir,
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub(crate) enum Page {
    Install,
    Launch,
    Settings,
}

/// 安装页内的三个区：安装实例、安装内容与服务端。
#[derive(PartialEq, Eq, Clone, Copy)]
pub(crate) enum InstallSection {
    Instance,
    Content,
    Server,
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub(crate) enum LoaderChoice {
    Vanilla,
    Fabric,
    Quilt,
    Forge,
    NeoForge,
}

impl LoaderChoice {
    pub(crate) const ALL: [Self; 5] = [
        Self::Vanilla,
        Self::Fabric,
        Self::Quilt,
        Self::Forge,
        Self::NeoForge,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Vanilla => "Vanilla",
            Self::Fabric => "Fabric",
            Self::Quilt => "Quilt",
            Self::Forge => "Forge",
            Self::NeoForge => "NeoForge",
        }
    }

    pub(crate) fn to_spec(self, version: &str) -> Option<LoaderSpec> {
        let version = version.trim();
        let version = if version.is_empty() {
            LoaderVersion::Latest
        } else {
            LoaderVersion::Exact(version.to_owned())
        };
        match self {
            Self::Vanilla => None,
            Self::Fabric => Some(LoaderSpec::Fabric { version }),
            Self::Quilt => Some(LoaderSpec::Quilt { version }),
            Self::Forge => Some(LoaderSpec::Forge { version }),
            Self::NeoForge => Some(LoaderSpec::NeoForge { version }),
        }
    }

    pub(crate) fn kind(self) -> Option<LoaderKind> {
        match self {
            Self::Vanilla => None,
            Self::Fabric => Some(LoaderKind::Fabric),
            Self::Quilt => Some(LoaderKind::Quilt),
            Self::Forge => Some(LoaderKind::Forge),
            Self::NeoForge => Some(LoaderKind::NeoForge),
        }
    }
}

pub fn run() -> Result<(), String> {
    // 记录启动各阶段耗时，便于排查启动变慢的问题。
    let startup = std::time::Instant::now();
    logging::info("gui startup: begin");
    let auth = Auth::new().map_err(|error| {
        logging::error("auth", &error.to_string());
        error.to_string()
    })?;
    logging::info(&format!(
        "gui startup: auth ready after {} ms",
        startup.elapsed().as_millis()
    ));
    let handle = Handle::current();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([880.0, 620.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "LYYS MC Launcher",
        options,
        Box::new(move |cc| {
            logging::info(&format!(
                "gui startup: window created after {} ms",
                startup.elapsed().as_millis()
            ));
            egui_extras::install_image_loaders(&cc.egui_ctx);
            let app = App::new(auth, handle, cc.egui_ctx.clone(), startup);
            logging::info(&format!(
                "gui startup: app state ready after {} ms",
                startup.elapsed().as_millis()
            ));
            Ok(Box::new(app))
        }),
    );
    logging::info(&format!(
        "gui startup: window closed after {} ms",
        startup.elapsed().as_millis()
    ));
    result.map_err(|error| {
        logging::error("gui", &error.to_string());
        error.to_string()
    })
}

#[derive(Clone)]
pub(crate) struct InstalledInstance {
    /// 独立实例 id，或旧实例的版本 id。
    pub(crate) id: String,
    /// 显示名；为空时界面显示版本 id。
    pub(crate) name: String,
    /// 实际启动的版本 id。
    pub(crate) version_id: String,
    pub(crate) loader: Option<&'static str>,
    pub(crate) game_version: Option<String>,
    /// true 表示 instances/<id>/instance.json 管理的独立实例。
    pub(crate) managed: bool,
    /// 独立实例的磁盘记录，旧实例为 None。
    pub(crate) record: Option<instance::Instance>,
}

impl InstalledInstance {
    pub(crate) fn selection_label(&self) -> String {
        if self.name.trim().is_empty() {
            self.id.clone()
        } else if self.managed {
            self.name.clone()
        } else {
            format!("{}  ({})", self.name, self.id)
        }
    }
}

/// What the manifest remembers about one installed mod.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct ModRecord {
    pub(crate) filename: String,
    #[serde(default)]
    pub(crate) version_id: String,
    #[serde(default)]
    pub(crate) version_number: String,
    #[serde(default)]
    pub(crate) game_version: String,
    #[serde(default)]
    pub(crate) loader: String,
    /// True when the jar was pulled in as a required dependency.
    #[serde(default)]
    pub(crate) auto: bool,
    /// Project ids of the required dependencies.
    #[serde(default)]
    pub(crate) dependencies: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModAction {
    Install,
    Reinstall,
    Uninstall,
    Update,
}

pub(crate) struct App {
    pub(crate) auth: Arc<Auth>,
    pub(crate) handle: Handle,
    pub(crate) tx: mpsc::Sender<Message>,
    pub(crate) rx: mpsc::Receiver<Message>,
    pub(crate) accounts: Vec<AccountSession>,
    pub(crate) active: Option<String>,
    pub(crate) offline_name: String,
    pub(crate) offline_adding: bool,
    pub(crate) region: Option<Region>,
    pub(crate) region_requested: bool,
    pub(crate) page: Page,
    pub(crate) install_section: InstallSection,
    // 安装实例
    pub(crate) install_version: String,
    /// 安装时可选填写的实例显示名。
    pub(crate) install_name: String,
    /// 设置页里正在输入的待添加目录。
    pub(crate) new_dir_path: String,
    /// 待添加目录使用的布局。
    pub(crate) new_dir_layout: InstanceLayout,
    /// 是否已有文件夹选择框在等待结果。
    pub(crate) dir_picking: bool,
    pub(crate) install_loader: LoaderChoice,
    pub(crate) install_loader_version: String,
    pub(crate) loader_versions: Vec<String>,
    pub(crate) loader_versions_loading: bool,
    pub(crate) loader_versions_error: Option<String>,
    pub(crate) loader_versions_key: Option<(LoaderChoice, String)>,
    pub(crate) java_path: String,
    /// Java runtimes from the last scan, shown in the settings page.
    pub(crate) java_versions: Vec<JavaRuntime>,
    pub(crate) java_scanning: bool,
    pub(crate) versions: Vec<AvailableVersion>,
    pub(crate) versions_loading: bool,
    pub(crate) versions_error: Option<String>,
    pub(crate) versions_requested: bool,
    pub(crate) show_all_versions: bool,
    pub(crate) tasks: TaskManager,
    // 启动实例
    pub(crate) launch_version: String,
    pub(crate) installed: Vec<InstalledInstance>,
    pub(crate) installed_dir: String,
    pub(crate) installed_error: Option<String>,
    pub(crate) launching: bool,
    pub(crate) isolate: bool,
    /// 全局内存分配（MiB），0 表示交给 JVM 决定。
    pub(crate) memory_mb: u32,
    // 持久化配置
    pub(crate) config: LauncherConfig,
    pub(crate) config_status: Option<String>,
    // 搜索模组
    pub(crate) mod_query: String,
    pub(crate) mod_kind: ProjectType,
    pub(crate) mod_minecraft_version: String,
    pub(crate) mod_loader: Option<LoaderKind>,
    pub(crate) mod_instance_id: Option<String>,
    pub(crate) mod_datapack_world: String,
    pub(crate) datapack_worlds: Vec<String>,
    pub(crate) datapack_worlds_dir: String,
    pub(crate) mod_results: Vec<ModSearchHit>,
    pub(crate) mod_total: u64,
    /// 当前页码，从 1 开始。
    pub(crate) mod_page: u32,
    pub(crate) mod_searching: bool,
    pub(crate) mod_installing: Option<String>,
    pub(crate) mod_progress: Option<String>,
    pub(crate) mod_notice: Option<String>,
    pub(crate) mod_error: Option<String>,
    pub(crate) installed_mods: HashMap<String, ModRecord>,
    pub(crate) installed_mods_dir: String,
    pub(crate) installed_kind: Option<ProjectType>,
    pub(crate) mod_updates: HashMap<String, (String, String)>,
    // 安装整合包
    pub(crate) modpack_file: String,
    pub(crate) modpack_with_optional: bool,
    pub(crate) modpack_installing: bool,
    pub(crate) modpack_progress: Option<String>,
    pub(crate) modpack_notice: Option<String>,
    pub(crate) modpack_error: Option<String>,
    // 服务端
    pub(crate) servers: Vec<ServerDef>,
    pub(crate) server_selected: Option<usize>,
    pub(crate) server_version: String,
    pub(crate) server_name: String,
    pub(crate) server_dir: String,
    pub(crate) server_loader: LoaderChoice,
    pub(crate) server_loader_version: String,
    pub(crate) server_memory: u32,
    pub(crate) server_port: u16,
    pub(crate) server_eula: bool,
    pub(crate) server_installing: bool,
    pub(crate) server_progress: Option<String>,
    pub(crate) server_notice: Option<String>,
    pub(crate) server_error: Option<String>,
    /// 当前由界面启动的服务端进程；同一时间只允许一个。
    pub(crate) server_runtime: Option<server::process::ServerHandle>,
    pub(crate) server_console: Vec<String>,
    pub(crate) server_input: String,
    /// 已请求停止的时间，超时未退出则强制结束。
    pub(crate) server_stop_at: Option<std::time::Instant>,
    // 存档地图
    pub(crate) map_worlds: Vec<String>,
    /// 上次扫描存档时对应的游戏目录，用于检测目录/实例切换后重新扫描。
    pub(crate) map_worlds_dir: String,
    pub(crate) map_world_index: Option<usize>,
    /// 已打开的世界句柄；渲染线程通过 Arc 共享其区域缓存以避免重复解压。
    pub(crate) map_world: Option<Arc<crate::core::worldmap::World>>,
    /// 视口中心（世界方块坐标）。
    pub(crate) map_center: (i32, i32),
    /// 视口边长（世界方块数），缩放时改变。
    pub(crate) map_size: u32,
    pub(crate) map_texture: Option<egui::TextureHandle>,
    pub(crate) map_rendering: bool,
    /// 最近一次渲染请求序号，用于忽略过期结果。
    pub(crate) map_seq: u64,
    /// 渲染期间又收到平移/缩放请求，当前渲染完成后需再渲染一次。
    pub(crate) map_pending: bool,
    /// 拖拽期间纹理的临时平移量（屏幕像素）：只平移不重渲，松手时提交。
    pub(crate) map_drag_offset: egui::Vec2,
    /// 已提交进 map_center、但尚未反映到当前纹理的平移量。
    /// 新纹理到达后从 map_drag_offset 中扣减，画面才不会回弹。
    pub(crate) map_offset_base: egui::Vec2,
    /// 当前纹理实际覆盖的方块边长（含过采样），绘制时换算 UV 用。
    pub(crate) map_tex_blocks: u32,
    pub(crate) map_error: Option<String>,
    pub(crate) logging_in: bool,
    pub(crate) log: Vec<String>,
    /// 启动计时起点，首帧记录后清空；仅用于排查启动耗时。
    startup: Option<std::time::Instant>,
    #[cfg(feature = "self-update")]
    pub(crate) update_state: UpdateState,
}

impl App {
    fn new(
        auth: Auth,
        handle: Handle,
        egui_ctx: egui::Context,
        startup: std::time::Instant,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let task_tx = tx.clone();
        let task_ctx = egui_ctx;
        let tasks = TaskManager::new(move |event| {
            if task_tx.send(Message::TaskEvent(event)).is_err() {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            task_ctx.request_repaint();
        });
        let (mut config, load_error) = match LauncherConfig::load() {
            Ok(config) => (config, None),
            Err(error) => (LauncherConfig::default(), Some(error)),
        };
        // 首次运行或配置损坏时至少保留一个默认目录，设置页才有内容可管理
        config.normalize();
        let language = Language::from_code(&config.language).unwrap_or_else(Language::detect);
        i18n::set_language(language);
        logging::info(&format!(
            "gui started, launcher {}, terminal language {}",
            env!("CARGO_PKG_VERSION"),
            language.code()
        ));
        let config_status = load_error.map(Self::describe_config_load_error);
        // 留空表示启动时按游戏版本自动匹配本机 Java
        let java_path = config.java_path.trim().to_owned();
        let server_memory = if config.memory_mb > 0 {
            config.memory_mb
        } else {
            server::default_memory_mb()
        };
        let mut app = Self {
            auth: Arc::new(auth),
            handle,
            tx,
            rx,
            accounts: Vec::new(),
            active: None,
            offline_name: String::new(),
            offline_adding: false,
            region: None,
            region_requested: false,
            page: Page::Launch,
            install_section: InstallSection::Instance,
            install_version: String::new(),
            install_name: String::new(),
            new_dir_path: String::new(),
            new_dir_layout: InstanceLayout::Version,
            dir_picking: false,
            install_loader: LoaderChoice::Vanilla,
            install_loader_version: String::new(),
            loader_versions: Vec::new(),
            loader_versions_loading: false,
            loader_versions_error: None,
            loader_versions_key: None,
            java_path,
            java_versions: Vec::new(),
            java_scanning: false,
            versions: Vec::new(),
            versions_loading: false,
            versions_error: None,
            versions_requested: false,
            show_all_versions: false,
            tasks,
            launch_version: String::new(),
            installed: Vec::new(),
            installed_dir: String::new(),
            installed_error: None,
            launching: false,
            isolate: config.isolate,
            memory_mb: config.memory_mb,
            config,
            config_status,
            mod_query: String::new(),
            mod_kind: ProjectType::Mod,
            mod_minecraft_version: String::new(),
            mod_loader: None,
            mod_instance_id: None,
            mod_datapack_world: String::new(),
            datapack_worlds: Vec::new(),
            datapack_worlds_dir: String::new(),
            mod_results: Vec::new(),
            mod_total: 0,
            mod_page: 1,
            mod_searching: false,
            mod_installing: None,
            mod_progress: None,
            mod_notice: None,
            mod_error: None,
            installed_mods: HashMap::new(),
            installed_mods_dir: String::new(),
            installed_kind: None,
            mod_updates: HashMap::new(),
            modpack_file: String::new(),
            modpack_with_optional: false,
            modpack_installing: false,
            modpack_progress: None,
            modpack_notice: None,
            modpack_error: None,
            servers: Self::load_startup_servers(),
            server_selected: None,
            server_version: String::new(),
            server_name: String::new(),
            server_dir: String::new(),
            server_loader: LoaderChoice::Vanilla,
            server_loader_version: String::new(),
            server_memory,
            server_port: 25565,
            server_eula: false,
            server_installing: false,
            server_progress: None,
            server_notice: None,
            server_error: None,
            server_runtime: None,
            server_console: Vec::new(),
            server_input: String::new(),
            server_stop_at: None,
            map_worlds: Vec::new(),
            map_worlds_dir: String::new(),
            map_world_index: None,
            map_world: None,
            map_center: (0, 0),
            map_size: 512,
            map_texture: None,
            map_rendering: false,
            map_seq: 0,
            map_pending: false,
            map_drag_offset: egui::Vec2::ZERO,
            map_offset_base: egui::Vec2::ZERO,
            map_tex_blocks: 0,
            map_error: None,
            logging_in: false,
            log: Vec::new(),
            startup: Some(startup),
            #[cfg(feature = "self-update")]
            update_state: UpdateState::Idle,
        };
        logging::info(&format!(
            "gui startup: config loaded after {} ms",
            startup.elapsed().as_millis()
        ));
        app.prime_cached_versions();
        if app.server_version.trim().is_empty() {
            app.server_version = app.install_version.clone();
        }
        app.reload_accounts();
        logging::info(&format!(
            "gui startup: accounts ready after {} ms",
            startup.elapsed().as_millis()
        ));
        app.scan_installed();
        logging::info(&format!(
            "gui startup: instances scanned after {} ms",
            startup.elapsed().as_millis()
        ));
        app
    }

    /// 配置加载失败的界面提示文案；错误详情同时写入文件日志。
    fn describe_config_load_error(error: ConfigError) -> String {
        let error = error.to_string();
        logging::error("config", &error);
        tf("error.config_load", &[("error", error.as_str())])
    }

    /// 启动时读取服务端列表；失败只记日志，界面按空列表处理。
    fn load_startup_servers() -> Vec<ServerDef> {
        match server::load() {
            Ok(servers) => servers,
            Err(error) => {
                logging::error("server", &error.to_string());
                Vec::new()
            }
        }
    }

    /// 先用上次缓存的版本列表，避免每次启动都要等网络。
    fn prime_cached_versions(&mut self) {
        if let Some(versions) = install::cached_versions() {
            if let Some(latest) = versions.iter().find(|entry| entry.kind == "release") {
                self.install_version = latest.id.clone();
            }
            self.versions = versions;
            self.versions_requested = true;
        }
    }

    pub(crate) fn reload_accounts(&mut self) {
        match (self.auth.list(), self.auth.active_uuid()) {
            (Ok(accounts), Ok(active)) => {
                self.accounts = accounts;
                self.active = active;
            }
            (Err(error), _) | (_, Err(error)) => {
                let error = error.to_string();
                logging::error("auth", &error);
                self.log
                    .push(tf("error.accounts_read", &[("error", error.as_str())]));
            }
        }
    }

    /// 没有有效正版账号时才需要地区检测，用于决定是否可以添加离线账号。
    pub(crate) fn request_region(&mut self, ctx: &egui::Context) {
        if self.region.is_some() || self.region_requested {
            return;
        }
        if self
            .accounts
            .iter()
            .any(|account| account.state == SessionState::Valid)
        {
            return;
        }
        self.region_requested = true;
        let auth = Arc::clone(&self.auth);
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.handle.spawn(async move {
            let region = auth.region().await;
            if tx.send(Message::Region(region)).is_err() {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            ctx.request_repaint();
        });
    }

    /// 在后台请求 GitHub 发布列表，判断是否有新版本。
    #[cfg(feature = "self-update")]
    pub(crate) fn check_update(&mut self, ctx: &egui::Context) {
        if matches!(
            self.update_state,
            UpdateState::Checking | UpdateState::Installing
        ) {
            return;
        }
        self.update_state = UpdateState::Checking;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.handle.spawn(async move {
            let result = update::check().await.map_err(|error| error.to_string());
            if tx.send(Message::UpdateChecked(result)).is_err() {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            ctx.request_repaint();
        });
    }

    /// 下载并替换当前可执行文件。
    #[cfg(feature = "self-update")]
    pub(crate) fn install_update(&mut self, ctx: &egui::Context) {
        let UpdateState::Available(release) = &self.update_state else {
            return;
        };
        let release = release.clone();
        self.update_state = UpdateState::Installing;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.handle.spawn(async move {
            let result = match update::install(&release).await {
                Ok(()) => Ok(release.version),
                Err(error) => Err(error.to_string()),
            };
            if tx.send(Message::UpdateInstalled(result)).is_err() {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            ctx.request_repaint();
        });
    }

    /// 用更新后的二进制重新启动启动器并退出当前进程。
    #[cfg(feature = "self-update")]
    pub(crate) fn restart_for_update(&mut self, ctx: &egui::Context) {
        match std::env::current_exe()
            .and_then(|exe| std::process::Command::new(exe).spawn().map(|_| ()))
        {
            Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Err(error) => self.update_state = UpdateState::Failed(error.to_string()),
        }
    }

    /// 当前活动的 Minecraft 目录；配置异常时退回默认目录。
    pub(crate) fn minecraft_dir(&self) -> PathBuf {
        self.config
            .active_dir()
            .map(|dir| dir.path.trim())
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_MINECRAFT_DIR))
    }

    pub(crate) fn scan_installed(&mut self) {
        let started = std::time::Instant::now();
        let dir = self.minecraft_dir();
        self.installed_dir = dir.display().to_string();
        let scan = instance::scan(&dir);
        for warning in &scan.warnings {
            logging::error("instance", warning);
        }
        // 同一版本常被多个实例引用，按版本 id 复用解析结果，避免重复读取版本 json。
        let mut inspected = HashMap::new();
        let (mut instances, shadowed) =
            collect_managed_instances(&dir, scan.instances, &mut inspected);
        match install::installed_versions(&dir) {
            Ok(versions) => {
                self.installed_error = None;
                instances.extend(self.collect_legacy_instances(
                    &dir,
                    versions,
                    &shadowed,
                    &mut inspected,
                ));
            }
            Err(error) => {
                logging::error("instance", &error.to_string());
                self.installed_error = Some(error.to_string());
            }
        }
        if !instances
            .iter()
            .any(|instance| instance.id == self.launch_version)
        {
            self.launch_version = instances
                .first()
                .map(|instance| instance.id.clone())
                .unwrap_or_default();
        }
        let stale_target = self.mod_instance_id.as_ref().is_some_and(|target| {
            !instances
                .iter()
                .any(|instance| &instance.id == target)
        });
        if stale_target {
            self.mod_instance_id = None;
        }
        logging::info(&format!(
            "scanned {} instances in {} ({} ms)",
            instances.len(),
            dir.display(),
            started.elapsed().as_millis()
        ));
        self.installed = instances;
    }

    /// 收集未被独立实例覆盖的旧版本目录。
    fn collect_legacy_instances(
        &self,
        dir: &Path,
        ids: Vec<String>,
        shadowed: &std::collections::HashSet<String>,
        inspected: &mut HashMap<String, (Option<&'static str>, Option<String>)>,
    ) -> Vec<InstalledInstance> {
        let mut instances = Vec::new();
        for id in ids {
            if shadowed.contains(&id) {
                continue;
            }
            let (loader, game_version) = inspect_cached(dir, &id, inspected);
            let name = self.config.instance_name(&id).to_owned();
            instances.push(InstalledInstance {
                id: id.clone(),
                name,
                version_id: id,
                loader,
                game_version,
                managed: false,
                record: None,
            });
        }
        instances
    }

    pub(crate) fn instance_entry(&self, key: &str) -> Option<&InstalledInstance> {
        self.installed
            .iter()
            .find(|instance| instance.id == key.trim())
    }

    /// 独立实例使用 instance.json 记录的游戏目录；旧实例继续按版本隔离开关计算。
    pub(crate) fn instance_game_dir(&self, key: &str) -> Option<PathBuf> {
        let entry = self.instance_entry(key)?;
        if let Some(record) = &entry.record {
            return Some(record.game_dir.clone());
        }
        if self.legacy_isolate(key) {
            Some(self.minecraft_dir().join("versions").join(&entry.version_id))
        } else {
            Some(self.minecraft_dir())
        }
    }

    pub(crate) fn instance_uses_global(&self, instance: &str) -> bool {
        if let Some(entry) = self.instance_entry(instance).filter(|entry| entry.managed) {
            let Some(record) = &entry.record else {
                return true;
            };
            return record.record.java_path.trim().is_empty() && record.record.memory_mb == 0;
        }
        self.config
            .active_dir()
            .and_then(|dir| dir.instances.get(instance))
            .map(|config| config.use_global)
            .unwrap_or(true)
    }

    pub(crate) fn effective_isolate(&self, instance: &str) -> bool {
        if self
            .instance_entry(instance)
            .is_some_and(|entry| entry.managed)
        {
            return true;
        }
        self.legacy_isolate(instance)
    }

    fn legacy_isolate(&self, instance: &str) -> bool {
        match self
            .config
            .active_dir()
            .and_then(|dir| dir.instances.get(instance))
        {
            Some(config) if !config.use_global => config.isolate,
            _ => self.isolate,
        }
    }

    pub(crate) fn effective_java(&self, instance: &str) -> Option<PathBuf> {
        let configured = self.instance_java(instance);
        let path = if configured.is_empty() {
            self.java_path.trim()
        } else {
            configured
        };
        (!path.is_empty()).then(|| PathBuf::from(path))
    }

    /// 实例自身指定的 Java；为空表示沿用全局设置。
    fn instance_java(&self, instance: &str) -> &str {
        if let Some(entry) = self.instance_entry(instance) {
            if entry.managed {
                return entry
                    .record
                    .as_ref()
                    .map(|record| record.record.java_path.trim())
                    .unwrap_or("");
            }
            return self.legacy_instance_java(instance);
        }
        ""
    }

    /// 旧实例的 Java 设置受 use_global 控制，与 isolate 的判断方式保持一致。
    fn legacy_instance_java(&self, instance: &str) -> &str {
        match self
            .config
            .active_dir()
            .and_then(|dir| dir.instances.get(instance))
        {
            Some(config) if !config.use_global => config.java_path.trim(),
            _ => "",
        }
    }

    pub(crate) fn effective_memory(&self, instance: &str) -> u32 {
        if let Some(entry) = self.instance_entry(instance) {
            if entry.managed {
                let configured = entry
                    .record
                    .as_ref()
                    .map(|record| record.record.memory_mb)
                    .unwrap_or(0);
                return if configured == 0 {
                    self.memory_mb
                } else {
                    configured
                };
            }
        }
        self.config.effective_memory(instance)
    }

    /// Java executables the launcher knows about: the saved list plus this scan.
    pub(crate) fn java_candidates(&self) -> Vec<String> {
        let mut candidates = self.config.java_versions.clone();
        for runtime in &self.java_versions {
            let path = runtime.executable.display().to_string();
            if !candidates.contains(&path) {
                candidates.push(path);
            }
        }
        let selected = self.java_path.trim();
        if !selected.is_empty() && !candidates.iter().any(|path| path == selected) {
            candidates.push(selected.to_owned());
        }
        candidates
    }

    /// Scan this machine for Java runtimes on a background thread.
    pub(crate) fn scan_java(&mut self, ctx: egui::Context) {
        if self.java_scanning {
            return;
        }
        self.java_scanning = true;
        let dir = self.minecraft_dir();
        let known = self.java_candidates();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let runtimes = java::discover(&dir, &known);
            if tx.send(Message::JavaVersions(runtimes)).is_err() {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            ctx.request_repaint();
        });
    }

    /// Persist the configuration, syncing the runtime global values into it,
    /// then refresh the installed list.
    pub(crate) fn save_config(&mut self) {
        self.persist_config();
        self.scan_installed();
    }

    /// 只写配置文件，不刷新已安装列表。
    fn persist_config(&mut self) {
        self.config.java_path = self.java_path.trim().to_owned();
        self.config.java_versions = self.java_candidates();
        self.config.isolate = self.isolate;
        self.config.memory_mb = self.memory_mb;
        self.config.language = i18n::current().code().to_owned();
        self.config.download_mirror = self.config.download_mirror.trim().to_owned();
        self.save_config_file();
    }

    /// 保存配置并同步界面状态提示；失败详情写文件日志。
    fn save_config_file(&mut self) {
        match self.config.save() {
            Ok(path) => {
                let path = path.display().to_string();
                self.config_status = Some(tf("common.saved_to", &[("path", path.as_str())]));
            }
            Err(error) => {
                let error = error.to_string();
                logging::error("config", &error);
                self.config_status = Some(tf("error.save_failed", &[("error", error.as_str())]));
            }
        }
    }

    /// 添加目录（若不存在）并切换过去，立即保存。
    pub(crate) fn use_dir(&mut self, path: &str) {
        self.config.select_dir(path);
        self.save_config();
    }

    pub(crate) fn use_dir_with_layout(&mut self, path: &str, layout: InstanceLayout) {
        self.config.select_dir_with_layout(path, layout);
        self.save_config();
    }

    /// 移除指定目录，至少保留一个；移除当前目录时会切到第一个。
    pub(crate) fn remove_dir(&mut self, index: usize) {
        if self.config.minecraft_dirs.len() <= 1 || index >= self.config.minecraft_dirs.len() {
            return;
        }
        self.config.minecraft_dirs.remove(index);
        // 保存时会重新对齐当前目录，不会指向已删除的条目
        self.save_config();
    }

    /// 在后台线程打开系统文件夹选择框，避免对话框期间界面卡住。
    pub(crate) fn request_dir_pick(&mut self, target: DirPickTarget, ctx: &egui::Context) {
        if self.dir_picking {
            return;
        }
        self.dir_picking = true;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let _ = self.handle.spawn_blocking(move || {
            let picked = rfd::FileDialog::new().pick_folder();
            if tx
                .send(Message::DirPicked {
                    target,
                    path: picked.map(|path| path.display().to_string()),
                })
                .is_err()
            {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            ctx.request_repaint();
        });
    }

    /// 已登记目录的下拉选项：(路径, 显示标签)。
    fn dir_choices(&self) -> Vec<(String, String)> {
        self.config
            .minecraft_dirs
            .iter()
            .map(|dir| {
                let path = dir.path.trim().to_owned();
                let name = dir.name.trim();
                let label = if name.is_empty() {
                    path.clone()
                } else {
                    format!("{name}  ({path})")
                };
                (path, label)
            })
            .collect()
    }

    /// 目录下拉框与浏览按钮，安装页和启动页共用；标签由调用方摆放，方便对齐表单。
    pub(crate) fn dir_picker(&mut self, ui: &mut egui::Ui) {
        let current = self
            .config
            .active_dir()
            .map(|dir| dir.path.trim().to_owned())
            .unwrap_or_default();
        let choices = self.dir_choices();
        let selected_text = choices
            .iter()
            .find(|(path, _)| path == &current)
            .map(|(_, label)| label.clone())
            .unwrap_or_else(|| current.clone());
        let mut selected = current.clone();
        let browse = dir_picker_row(ui, &choices, &selected_text, &mut selected);
        if browse {
            self.request_dir_pick(DirPickTarget::Switch, ui.ctx());
        }
        if selected != current {
            self.use_dir(&selected);
        }
    }

    /// Save the Java choice (radio selection or scan results) right away,
    /// leaving other unsaved settings untouched.
    pub(crate) fn persist_java(&mut self) {
        self.config.java_path = self.java_path.trim().to_owned();
        self.config.java_versions = self.java_candidates();
        self.save_config_file();
    }

    pub(crate) fn start_login(&mut self, ctx: &egui::Context) {
        logging::info("account login started");
        self.logging_in = true;
        let auth = Arc::clone(&self.auth);
        let tx = self.tx.clone();
        let prompt_tx = tx.clone();
        let ctx = ctx.clone();
        self.handle.spawn(async move {
            let result = auth
                .login(move |prompt| {
                    if prompt_tx
                        .send(Message::Log(tf(
                            "gui.login.open",
                            &[
                                ("url", prompt.verification_uri.as_str()),
                                ("code", prompt.user_code.as_str()),
                            ],
                        )))
                        .is_err()
                    {
                        // 界面已退出，接收通道关闭属于预期情况。
                    }
                })
                .await;
            let line = match result {
                Ok(session) => {
                    logging::info(&format!("logged in as {}", session.profile.name));
                    tf(
                        "gui.login.logged_in",
                        &[("name", session.profile.name.as_str())],
                    )
                }
                Err(error) => {
                    logging::error("auth", &error.to_string());
                    let detail = error.message();
                    tf("error.login_failed", &[("error", detail.as_str())])
                }
            };
            if tx.send(Message::Log(line)).is_err() {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            if tx.send(Message::TaskDone(Task::Login)).is_err() {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            ctx.request_repaint();
        });
    }

    /// 后台安装任务事件的分发。
    fn handle_task_event(&mut self, event: TaskEvent) {
        match event {
            TaskEvent::Progress { id, progress } => {
                self.tasks.update_progress(id, progress);
            }
            TaskEvent::Done {
                id,
                ok,
                message,
                version_id,
            } => self.handle_install_done(id, ok, message, version_id),
        }
    }

    /// 安装任务收尾：记录结果、成功后登记独立实例，再刷新列表与任务队列。
    fn handle_install_done(
        &mut self,
        id: u64,
        ok: bool,
        message: String,
        version_id: Option<String>,
    ) {
        self.tasks.finish(id, ok, message.clone());
        logging::info(&format!(
            "install task {id} finished: ok={ok}, version={}",
            version_id.as_deref().unwrap_or("-")
        ));
        self.log.push(message);
        // 安装成功后创建独立实例；配置写回放在界面线程，
        // 避免后台安装线程覆盖尚未保存的设置。
        if let (true, Some(version)) = (ok, version_id) {
            let target = self
                .tasks
                .tasks()
                .iter()
                .find(|task| task.id == id)
                .map(|task| {
                    (
                        task.request.dir.clone(),
                        task.request.name.trim().to_owned(),
                        task.request.layout,
                    )
                });
            if let Some((dir, name, layout)) = target {
                // 与 instance::create_for_version 等价的记录构造；拆出来
                // 是为了和整合包安装共用 create_instance_record。
                let base = if name.is_empty() {
                    version.as_str()
                } else {
                    name.as_str()
                };
                let id = instance::unique_id(&dir, base);
                let mut record = instance::InstanceRecord::new(id, name, version.clone());
                record.layout = layout;
                record.source = "local".to_owned();
                if layout == InstanceLayout::Version {
                    record.game_dir = format!("versions/{version}");
                }
                let info = format!(
                    "created instance {} ({:?}) for version {}",
                    record.id, record.layout, version
                );
                self.create_instance_record(
                    &dir,
                    record,
                    layout == InstanceLayout::Instance,
                    &info,
                );
            }
        }
        self.scan_installed();
        self.tasks.dispatch();
    }

    /// 创建实例记录并切换选中项；失败时写文件日志与界面日志面板。
    /// 两个安装入口的成功日志文案不同，info 由调用方传入以保持日志内容不变。
    fn create_instance_record(
        &mut self,
        dir: &Path,
        record: instance::InstanceRecord,
        make_game_dir: bool,
        info: &str,
    ) {
        match instance::create(dir, record, make_game_dir) {
            Ok(created) => {
                logging::info(info);
                self.launch_version = created.id().to_owned();
            }
            Err(error) => {
                logging::error("instance", &error.to_string());
                self.log.push(tf(
                    "error.instance_create",
                    &[("error", error.to_string().as_str())],
                ));
            }
        }
    }

    /// 整合包安装收尾：成功登记实例记录，失败清理半成品实例。
    fn handle_modpack_done(
        &mut self,
        dir: PathBuf,
        result: Result<modpack::InstallReport, String>,
        target: Option<(String, String, InstanceLayout)>,
    ) {
        self.modpack_installing = false;
        self.modpack_progress = None;
        self.mod_installing = None;
        match result {
            Ok(report) => {
                let version = report.version_id.clone();
                logging::info(&format!(
                    "installed modpack as version {} in {}",
                    version,
                    dir.display()
                ));
                self.create_modpack_instance(&dir, &version, target);
                self.modpack_notice =
                    Some(tf("modpack.installed", &[("version", version.as_str())]));
                self.log
                    .push(tf("modpack.installed", &[("version", version.as_str())]));
                self.log.push(report.timings.summary());
                self.scan_installed();
            }
            Err(error) => {
                self.cleanup_modpack_instance(&dir, &target);
                logging::error("modpack", &error);
                let line = tf("error.modpack_failed", &[("error", error.as_str())]);
                self.modpack_error = Some(line.clone());
                self.log.push(line);
            }
        }
    }

    /// 按安装时登记的布局为整合包创建实例记录；target 为空表示不建实例。
    fn create_modpack_instance(
        &mut self,
        dir: &Path,
        version: &str,
        target: Option<(String, String, InstanceLayout)>,
    ) {
        if let Some((id, name, layout)) = target {
            let mut record = instance::InstanceRecord::new(id, name, version.to_owned());
            record.source = "modpack".to_owned();
            record.layout = layout;
            if layout == InstanceLayout::Version {
                record.game_dir = format!("versions/{version}");
            }
            let info = format!("created modpack instance {}", record.id);
            self.create_instance_record(dir, record, layout == InstanceLayout::Instance, &info);
        }
    }

    /// 整合包安装失败后回收半成品实例目录。
    fn cleanup_modpack_instance(
        &self,
        dir: &Path,
        target: &Option<(String, String, InstanceLayout)>,
    ) {
        if let Some((id, _, _)) = target {
            // 安装可能已在磁盘建出实例目录；从未建出时 NotFound 属预期，不必记日志。
            if let Err(error) = instance::remove(dir, id) {
                if !matches!(error, instance::InstanceError::NotFound(_)) {
                    logging::error(
                        "instance",
                        &format!("failed to clean up instance {id}: {error}"),
                    );
                }
            }
        }
    }

    /// 文件夹选择框结果写回；取消时只在日志面板提示。
    fn handle_dir_picked(&mut self, target: DirPickTarget, path: Option<String>) {
        self.dir_picking = false;
        match &path {
            Some(path) => logging::info(&format!("directory picked: {path}")),
            None => logging::info("directory pick cancelled"),
        }
        match path {
            Some(path) => match target {
                DirPickTarget::NewDir => self.new_dir_path = path,
                DirPickTarget::Existing(index) => self.set_dir_path(index, path),
                DirPickTarget::Switch => self.use_dir(&path),
                DirPickTarget::ServerDir => self.server_dir = path,
            },
            None => self.log.push(t("settings.browse_none").to_owned()),
        }
    }

    /// 改写已登记目录的路径；改动的是当前目录时同步 active 指针。
    fn set_dir_path(&mut self, index: usize, path: String) {
        let was_active = self.config.active_index() == Some(index);
        if let Some(dir) = self.config.minecraft_dirs.get_mut(index) {
            dir.path = path;
        }
        if was_active {
            if let Some(path) = self
                .config
                .minecraft_dirs
                .get(index)
                .map(|dir| dir.path.trim().to_owned())
            {
                self.config.active_minecraft_dir = path;
            }
        }
    }

    fn handle_offline_added(&mut self, name: String, result: Result<(), AuthError>) {
        self.offline_adding = false;
        match result {
            Ok(()) => {
                logging::info(&format!("offline account added: {name}"));
                if self.offline_name.trim() == name.as_str() {
                    self.offline_name.clear();
                }
                self.reload_accounts();
            }
            Err(error) => {
                logging::error("auth", &error.to_string());
                let detail = error.message();
                self.log
                    .push(tf("error.account_add", &[("error", detail.as_str())]));
            }
        }
    }

    fn handle_server_installed(&mut self, result: Result<ServerDef, String>) {
        self.server_installing = false;
        self.server_progress = None;
        match result {
            Ok(def) => {
                let directory = def.dir.clone();
                logging::info(&format!(
                    "server installed: {} in {}",
                    def.name,
                    directory.display()
                ));
                match server::load() {
                    Ok(mut list) => {
                        if let Err(error) = server::add(&mut list, def.clone()) {
                            logging::error("server", &error.to_string());
                            self.server_error = Some(error.to_string());
                        }
                        self.servers = list;
                        self.server_selected = self
                            .servers
                            .iter()
                            .position(|entry| entry.dir == directory);
                    }
                    Err(error) => {
                        logging::error("server", &error.to_string());
                        self.server_error = Some(error.to_string());
                    }
                }
                let notice = tf("server.installed", &[("name", def.name.as_str())]);
                logging::info(&notice);
                self.server_notice = Some(notice.clone());
                self.log.push(notice);
            }
            Err(error) => {
                logging::error("server", &error);
                let line = tf("server.install_failed", &[("error", error.as_str())]);
                self.server_error = Some(line.clone());
                self.log.push(line);
            }
        }
    }

    #[cfg(feature = "self-update")]
    fn handle_update_checked(&mut self, result: Result<Option<Release>, String>) {
        self.update_state = match result {
            Ok(Some(release)) => {
                logging::info(&format!("launcher update available: {}", release.version));
                UpdateState::Available(release)
            }
            Ok(None) => {
                logging::info("launcher update check: already latest");
                UpdateState::UpToDate
            }
            Err(error) => {
                logging::error("update", &error);
                UpdateState::Failed(error)
            }
        };
    }

    #[cfg(feature = "self-update")]
    fn handle_update_installed(&mut self, result: Result<String, String>) {
        self.update_state = match result {
            Ok(version) => {
                logging::info(&format!("updated launcher to {version}"));
                UpdateState::Installed(version)
            }
            Err(error) => {
                logging::error("update", &error);
                UpdateState::Failed(error)
            }
        };
    }

    fn handle_versions_loaded(&mut self, result: Result<Vec<AvailableVersion>, String>) {
        self.versions_loading = false;
        match result {
            Ok(versions) => {
                logging::info(&format!("loaded {} minecraft version(s)", versions.len()));
                install::store_versions(&versions);
                self.versions = versions;
                self.versions_error = None;
                self.apply_default_versions();
            }
            Err(error) => self.versions_error = Some(error),
        }
    }

    /// 版本列表首次加载后为安装页与服务端页预填默认版本，已有的选择不覆盖。
    fn apply_default_versions(&mut self) {
        if self.install_version.trim().is_empty() {
            if let Some(latest) = self.versions.iter().find(|entry| entry.kind == "release") {
                self.install_version = latest.id.clone();
            }
        }
        if self.server_version.trim().is_empty() {
            self.server_version = self.install_version.clone();
        }
    }

    fn handle_loader_versions(
        &mut self,
        key: (LoaderChoice, String),
        result: Result<Vec<String>, String>,
    ) {
        match result {
            Ok(versions) => {
                logging::info(&format!(
                    "loaded {} {} loader version(s) for {}",
                    versions.len(),
                    key.0.label(),
                    key.1
                ));
                if let Some(kind) = key.0.kind() {
                    install::store_loader_versions(kind, &key.1, &versions);
                }
                if self.loader_versions_key.as_ref() == Some(&key) {
                    self.loader_versions = versions;
                    self.loader_versions_error = None;
                    self.loader_versions_loading = false;
                }
            }
            Err(error) => {
                if self.loader_versions_key.as_ref() == Some(&key) {
                    self.loader_versions_error = Some(error);
                    self.loader_versions_loading = false;
                }
            }
        }
    }

    fn handle_mod_search(
        &mut self,
        ctx: &egui::Context,
        page: u32,
        result: Result<ModSearchResult, String>,
    ) {
        self.mod_searching = false;
        match result {
            Ok(result) => {
                logging::info(&format!(
                    "mod search returned {} result(s) on page {page}",
                    result.hits.len()
                ));
                self.mod_page = page;
                self.mod_results = result.hits;
                self.mod_total = result.total_hits;
                self.mod_error = None;
                self.cache_result_icons(ctx);
            }
            Err(error) => self.mod_error = Some(error),
        }
    }

    fn handle_mod_installed(
        &mut self,
        dir: PathBuf,
        game_version: String,
        loader: String,
        kind: ProjectType,
        result: Result<InstallOutcome, String>,
    ) {
        self.mod_installing = None;
        self.mod_progress = None;
        match result {
            Ok(outcome) => {
                // 安装期间切换了类型或目录时，不再把记录写进当前视图
                let same_target = self.mod_kind == kind
                    && self.installed_kind == Some(kind)
                    && self.installed_mods_dir == dir.display().to_string();
                if same_target {
                    self.merge_installed_mods(&dir, kind, &outcome, &game_version, &loader);
                }
                let root_name = outcome
                    .root()
                    .map(|installed| installed.filename.as_str())
                    .unwrap_or_else(|| t("content.generic"));
                let dependencies = outcome.installed.len().saturating_sub(1);
                let directory = dir.display().to_string();
                let mut notice = tf(
                    "install.installed_into",
                    &[("name", root_name), ("dir", directory.as_str())],
                );
                if dependencies > 0 {
                    let dependencies = dependencies.to_string();
                    notice.push_str(&tf(
                        "content.dependencies_suffix",
                        &[("count", dependencies.as_str())],
                    ));
                }
                if !outcome.skipped.is_empty() {
                    let skipped = outcome.skipped.join(", ");
                    notice.push_str(&tf(
                        "content.missing_dependencies_suffix",
                        &[("list", skipped.as_str())],
                    ));
                }
                self.mod_notice = Some(notice);
                logging::info(&format!(
                    "installed {} file(s) into {}",
                    outcome.installed.len(),
                    dir.display()
                ));
            }
            Err(error) => self.mod_error = Some(error),
        }
    }

    /// 把安装结果合并进清单：清理指向同一 jar 的旧键、删除被替换的旧文件，最后落盘。
    fn merge_installed_mods(
        &mut self,
        dir: &Path,
        kind: ProjectType,
        outcome: &InstallOutcome,
        game_version: &str,
        loader: &str,
    ) {
        for (index, installed) in outcome.installed.iter().enumerate() {
            self.merge_installed_mod(dir, installed, index, game_version, loader);
        }
        self.save_installed_mods(dir, kind);
    }

    /// 写入单个 jar 的清单记录；索引 0 是用户指定的主项目。
    fn merge_installed_mod(
        &mut self,
        dir: &Path,
        installed: &InstalledMod,
        index: usize,
        game_version: &str,
        loader: &str,
    ) {
        let old = self.installed_mods.get(&installed.project_id).cloned();
        if let Some(duplicate) = self.duplicate_mod_key(installed) {
            self.installed_mods.remove(&duplicate);
        }
        if let Some(old) = &old {
            remove_replaced_mod_file(dir, old, &installed.filename);
        }
        // 用户主动安装的项目不再算作自动前置
        let auto = if index == 0 {
            false
        } else {
            old.map(|record| record.auto).unwrap_or(true)
        };
        self.installed_mods.insert(
            installed.project_id.clone(),
            ModRecord {
                filename: installed.filename.clone(),
                version_id: installed.version_id.clone(),
                version_number: installed.version_number.clone(),
                game_version: game_version.to_owned(),
                loader: loader.to_owned(),
                auto,
                dependencies: installed.dependencies.clone(),
            },
        );
        self.mod_updates.remove(&installed.project_id);
    }

    /// 旧清单可能用 slug 作键，重装后清掉指向同一个 jar 的旧记录。
    fn duplicate_mod_key(&self, installed: &InstalledMod) -> Option<String> {
        self.installed_mods
            .iter()
            .find(|(key, record)| {
                key.as_str() != installed.project_id.as_str()
                    && record.filename == installed.filename
            })
            .map(|(key, _)| key.clone())
    }

    fn handle_mod_updates(&mut self, dir: PathBuf, updates: HashMap<String, (String, String)>) {
        logging::info(&format!(
            "mod update check: {} update(s) for {}",
            updates.len(),
            dir.display()
        ));
        if dir.display().to_string() == self.installed_mods_dir {
            self.mod_updates = updates
                .into_iter()
                .filter(|(key, (latest, _))| {
                    self.installed_mods
                        .get(key)
                        .map_or(false, |record| &record.version_id != latest)
                })
                .collect();
        }
    }
}

/// 目录下拉框与浏览按钮；返回是否点击了浏览按钮。
fn dir_picker_row(
    ui: &mut egui::Ui,
    choices: &[(String, String)],
    selected_text: &str,
    selected: &mut String,
) -> bool {
    let mut browse = false;
    ui.horizontal(|ui| {
        // 限宽，避免长路径把整行控件顶出可见区域
        egui::ComboBox::from_id_salt("active_minecraft_dir")
            .width(260.0)
            .selected_text(selected_text)
            .show_ui(ui, |ui| {
                for (path, label) in choices {
                    ui.selectable_value(selected, path.clone(), label);
                }
            });
        if ui.button(t("settings.browse")).clicked() {
            browse = true;
        }
    });
    browse
}

/// 删除被替换的旧 jar；用户可能已手动删除，NotFound 属预期。
fn remove_replaced_mod_file(dir: &Path, old: &ModRecord, current_filename: &str) {
    if old.filename == current_filename {
        return;
    }
    if let Err(error) = std::fs::remove_file(dir.join(&old.filename)) {
        if error.kind() != std::io::ErrorKind::NotFound {
            logging::error(
                "content",
                &format!("failed to remove old mod jar: {error}"),
            );
        }
    }
}

fn loader_tag(version_id: &str) -> Option<&'static str> {
    if version_id.starts_with("fabric-loader-") {
        Some("Fabric")
    } else if version_id.starts_with("quilt-loader-") {
        Some("Quilt")
    } else if version_id.starts_with("neoforge-") {
        Some("NeoForge")
    } else if version_id.contains("-forge-") {
        Some("Forge")
    } else {
        None
    }
}

fn inspect_instance(minecraft_dir: &Path, version_id: &str) -> (Option<&'static str>, Option<String>) {
    let path = minecraft_dir
        .join("versions")
        .join(version_id)
        .join(format!("{version_id}.json"));
    let Some(json) = read_version_json(&path) else {
        return (loader_tag(version_id), None);
    };
    let loader = loader_tag(version_id).or_else(|| json_loader_tag(&json));
    let game_version = json_game_version(&json, version_id, &path);
    (loader, game_version)
}

/// 同一次扫描中按版本 id 复用解析结果：多个实例共用同一版本时只读一次 json。
fn inspect_cached(
    minecraft_dir: &Path,
    version_id: &str,
    cache: &mut HashMap<String, (Option<&'static str>, Option<String>)>,
) -> (Option<&'static str>, Option<String>) {
    if let Some(inspected) = cache.get(version_id) {
        return inspected.clone();
    }
    let inspected = inspect_instance(minecraft_dir, version_id);
    cache.insert(version_id.to_owned(), inspected.clone());
    inspected
}

/// 读取版本 json；缺失由调用方的 runtime-missing 日志覆盖，其余 IO 失败需留痕。
fn read_version_json(path: &Path) -> Option<String> {
    match std::fs::read_to_string(path) {
        Ok(json) => Some(json),
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                logging::error(
                    "instance",
                    &format!("cannot read version json {}: {error}", path.display()),
                );
            }
            None
        }
    }
}

/// 版本 id 看不出加载器时，退回到 json 里出现的包名判断。
fn json_loader_tag(json: &str) -> Option<&'static str> {
    if json.contains("net.fabricmc") {
        Some("Fabric")
    } else if json.contains("org.quiltmc") {
        Some("Quilt")
    } else if json.contains("net.neoforged") {
        Some("NeoForge")
    } else if json.contains("net.minecraftforge") {
        Some("Forge")
    } else {
        None
    }
}

/// 游戏版本优先取 inheritsFrom；json 损坏时退回版本 id，与解析不到时行为一致。
fn json_game_version(json: &str, version_id: &str, path: &Path) -> Option<String> {
    // 没有 inheritsFrom 时结果固定是版本 id；版本 json 可能有数 MB，
    // 启动扫描时没必要为了一个必然的回退值解析整份文件。
    if !json.contains("\"inheritsFrom\"") {
        return Some(version_id.to_owned());
    }
    match serde_json::from_str::<serde_json::Value>(json) {
        Ok(value) => value
            .get("inheritsFrom")
            .and_then(|version| version.as_str())
            .map(str::to_owned)
            .or_else(|| Some(version_id.to_owned())),
        Err(error) => {
            logging::error(
                "instance",
                &format!("cannot parse version json {}: {error}", path.display()),
            );
            Some(version_id.to_owned())
        }
    }
}

/// 收集 instances/<id>/instance.json 管理的独立实例，并返回它们占用的版本 id；
/// 旧版本收集时据此去重，避免同一运行时在列表里出现两次。
fn collect_managed_instances(
    dir: &Path,
    entries: Vec<instance::Instance>,
    inspected: &mut HashMap<String, (Option<&'static str>, Option<String>)>,
) -> (Vec<InstalledInstance>, std::collections::HashSet<String>) {
    let mut instances = Vec::new();
    let mut shadowed = std::collections::HashSet::new();
    for entry in entries {
        if !entry.runtime_installed {
            logging::error(
                "instance",
                &format!("{}: runtime {} is missing", entry.record.id, entry.record.version_id),
            );
        }
        shadowed.insert(entry.record.version_id.clone());
        let (loader, game_version) =
            inspect_cached(dir, &entry.record.version_id, inspected);
        instances.push(InstalledInstance {
            id: entry.record.id.clone(),
            name: entry.record.name.trim().to_owned(),
            version_id: entry.record.version_id.clone(),
            loader,
            game_version,
            managed: true,
            record: Some(entry),
        });
    }
    (instances, shadowed)
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if let Some(startup) = self.startup.take() {
            logging::info(&format!(
                "gui startup: first frame after {} ms",
                startup.elapsed().as_millis()
            ));
        }
        let ctx = ui.ctx().clone();
        self.drain_messages(&ctx);
        self.sync_background(&ctx);
        self.render(ui);
    }
}

impl App {
    /// 消费后台线程投递的消息；同一帧内按到达顺序处理。
    fn drain_messages(&mut self, ctx: &egui::Context) {
        while let Ok(message) = self.rx.try_recv() {
            match message {
                Message::TaskDone(_)
                | Message::TaskEvent(_)
                | Message::ModpackProgress(_)
                | Message::ModpackDone { .. }
                | Message::Versions(_)
                | Message::LoaderVersions { .. }
                | Message::JavaVersions(_) => self.dispatch_task(message),
                Message::ModProgress(_)
                | Message::ModSearch { .. }
                | Message::ModInstalled { .. }
                | Message::ModUpdates { .. } => self.dispatch_content(ctx, message),
                Message::ServerProgress(_)
                | Message::ServerInstalled(_)
                | Message::ServerLine(_) => {
                    self.dispatch_server(message)
                }
                Message::DirPicked { .. } | Message::Region(_) | Message::OfflineAdded { .. } => {
                    self.dispatch_account(message)
                }
                Message::Log(_) | Message::MapRendered { .. } => self.dispatch_misc(ctx, message),
                #[cfg(feature = "self-update")]
                Message::UpdateChecked(_) | Message::UpdateInstalled(_) => {
                    self.dispatch_misc(ctx, message)
                }
            }
        }

        if !self.versions_requested {
            self.versions_requested = true;
            self.reload_versions(ctx);
        }
    }

    /// 任务进度、整合包安装与版本列表类消息。
    fn dispatch_task(&mut self, message: Message) {
        match message {
            Message::TaskDone(task) => match task {
                Task::Login => {
                    self.logging_in = false;
                    self.reload_accounts();
                }
                Task::Launch => self.launching = false,
            },
            Message::TaskEvent(event) => self.handle_task_event(event),
            Message::ModpackProgress(line) => self.modpack_progress = Some(line),
            Message::ModpackDone {
                dir,
                result,
                instance: target,
            } => self.handle_modpack_done(dir, result, target),
            Message::Versions(result) => self.handle_versions_loaded(result),
            Message::LoaderVersions { key, result } => self.handle_loader_versions(key, result),
            Message::JavaVersions(runtimes) => {
                self.java_versions = runtimes;
                self.java_scanning = false;
                self.persist_java();
            }
            _ => unreachable!("message routed to the wrong dispatch group"),
        }
    }

    /// 内容搜索、下载与更新类消息。
    fn dispatch_content(&mut self, ctx: &egui::Context, message: Message) {
        match message {
            Message::ModProgress(line) => self.mod_progress = Some(line),
            Message::ModSearch { page, result } => self.handle_mod_search(ctx, page, result),
            Message::ModInstalled {
                dir,
                game_version,
                loader,
                kind,
                result,
            } => self.handle_mod_installed(dir, game_version, loader, kind, result),
            Message::ModUpdates { dir, updates } => self.handle_mod_updates(dir, updates),
            _ => unreachable!("message routed to the wrong dispatch group"),
        }
    }

    /// 服务端安装与运行输出类消息。
    fn dispatch_server(&mut self, message: Message) {
        match message {
            Message::ServerProgress(line) => self.server_progress = Some(line),
            Message::ServerInstalled(result) => self.handle_server_installed(result),
            Message::ServerLine(line) => {
                if self.server_console.len() >= 800 {
                    self.server_console.remove(0);
                }
                self.server_console.push(line);
            }
            _ => unreachable!("message routed to the wrong dispatch group"),
        }
    }

    /// 账号、目录选择与地区检测类消息。
    fn dispatch_account(&mut self, message: Message) {
        match message {
            Message::DirPicked { target, path } => self.handle_dir_picked(target, path),
            Message::Region(region) => self.region = region,
            Message::OfflineAdded { name, result } => self.handle_offline_added(name, result),
            _ => unreachable!("message routed to the wrong dispatch group"),
        }
    }

    /// 日志、地图渲染与启动器自更新等其余消息。
    fn dispatch_misc(&mut self, ctx: &egui::Context, message: Message) {
        match message {
            Message::Log(line) => self.log.push(line),
            Message::MapRendered { seq, result } => self.apply_map_render(ctx, seq, result),
            #[cfg(feature = "self-update")]
            Message::UpdateChecked(result) => self.handle_update_checked(result),
            #[cfg(feature = "self-update")]
            Message::UpdateInstalled(result) => self.handle_update_installed(result),
            _ => unreachable!("message routed to the wrong dispatch group"),
        }
    }

    /// 每帧主动推进的后台任务与目录切换检测。
    fn sync_background(&mut self, ctx: &egui::Context) {
        self.request_region(ctx);
        self.poll_server_runtime(ctx);

        let current_dir = self.minecraft_dir().display().to_string();
        if current_dir != self.installed_dir {
            self.scan_installed();
        }
    }

    /// 账号栏、日志面板与页面主体。
    fn render(&mut self, ui: &mut egui::Ui) {
        self.accounts_panel(ui);
        self.render_log_panel(ui);

        egui::CentralPanel::default().show(ui, |ui| {
            paint_contour_background(ui.painter(), ui.max_rect(), ui.visuals());
            self.page_tabs(ui);
            ui.separator();
            match self.page {
                Page::Install => self.install_page(ui),
                Page::Launch => self.launch_page(ui),
                Page::Settings => self.settings_page(ui),
            }
        });
    }

    /// 底部日志面板。
    fn render_log_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("log")
            .resizable(true)
            .default_size(120.0)
            .min_size(60.0)
            .max_size(260.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for line in &self.log {
                            ui.monospace(line);
                        }
                    });
            });
    }
}
