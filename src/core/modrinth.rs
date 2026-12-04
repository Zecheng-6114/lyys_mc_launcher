use std::collections::hash_map::DefaultHasher;
use std::collections::{HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Deserialize;
use thiserror::Error;

use crate::core::config;
use crate::core::i18n::tf;
use crate::core::logging;

const SEARCH_URL: &str = "https://api.modrinth.com/v2/search";
const VERSION_URL: &str = "https://api.modrinth.com/v2/version";
const USER_AGENT: &str = concat!("lyys_mc_launcher/", env!("CARGO_PKG_VERSION"));
/// 搜索接口每页返回的条目数，GUI 用它计算总页数。
pub const PAGE_SIZE: u32 = 20;
/// 前置链异常时防止无限递归。
const MAX_INSTALLED_MODS: usize = 64;

#[derive(Debug, Error)]
pub enum ModrinthError {
    #[error("Modrinth request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("project not found on Modrinth: {0}")]
    ProjectNotFound(String),
    #[error("no compatible version found for {0}")]
    NoCompatibleVersion(String),
    #[error("{0} has no downloadable file")]
    NoFile(String),
    #[error("failed to save the mod: {0}")]
    Io(#[from] std::io::Error),
}

impl ModrinthError {
    /// Localized text for the interface; `Display` stays the English diagnostic.
    pub fn message(&self) -> String {
        match self {
            Self::ProjectNotFound(project) => tf(
                "cli.error.project_not_found",
                &[("project", project.as_str())],
            ),
            Self::NoCompatibleVersion(project) => tf(
                "cli.error.no_compatible_version",
                &[("project", project.as_str())],
            ),
            Self::NoFile(project) => tf("cli.error.no_file", &[("project", project.as_str())]),
            other => {
                let detail = other.to_string();
                tf("cli.error.modrinth", &[("error", detail.as_str())])
            }
        }
    }
}

/// 单个内容文件的下载进度，供 GUI 展示。
#[derive(Debug, Clone)]
pub struct ContentProgress {
    pub filename: String,
    pub downloaded: u64,
    /// 文件总字节数，接口未提供时为 0。
    pub total: u64,
}

impl ContentProgress {
    /// 渲染成一行人类可读的进度文本。
    pub fn describe(&self) -> String {
        let done = human_bytes(self.downloaded);
        if self.total > 0 {
            format!("{}  {done} / {}", self.filename, human_bytes(self.total))
        } else {
            format!("{}  {done}", self.filename)
        }
    }
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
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

/// 进度回调的最小间隔，避免高频重绘拖慢界面。
const CONTENT_PROGRESS_INTERVAL: std::time::Duration = std::time::Duration::from_millis(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectType {
    Mod,
    ResourcePack,
    ShaderPack,
    DataPack,
    Modpack,
}

impl ProjectType {
    /// Modrinth `project_type` facet value.
    pub fn facet(self) -> &'static str {
        match self {
            Self::Mod => "mod",
            Self::ResourcePack => "resourcepack",
            Self::ShaderPack => "shader",
            Self::DataPack => "datapack",
            Self::Modpack => "modpack",
        }
    }

    /// Path segment of the public project page.
    pub fn url_segment(self) -> &'static str {
        match self {
            Self::Mod => "mod",
            Self::ResourcePack => "resourcepack",
            Self::ShaderPack => "shader",
            Self::DataPack => "datapack",
            Self::Modpack => "modpack",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ModSearchHit {
    #[serde(default)]
    pub project_id: String,
    pub slug: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub icon_url: Option<String>,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub versions: Vec<String>,
    #[serde(default)]
    pub downloads: u64,
}

#[derive(Debug, Clone)]
pub struct ModSearchResult {
    pub hits: Vec<ModSearchHit>,
    pub total_hits: u64,
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    #[serde(default)]
    hits: Vec<ModSearchHit>,
    #[serde(default)]
    total_hits: u64,
}

pub struct ModSearchRequest<'a> {
    pub query: &'a str,
    pub project_type: ProjectType,
    pub game_version: Option<&'a str>,
    /// Modrinth loader facet, e.g. `fabric`, `quilt`, `forge`, `neoforge`.
    pub loader: Option<&'a str>,
    pub offset: u32,
}

#[derive(Debug, Deserialize)]
struct ModVersion {
    id: String,
    #[serde(default)]
    version_number: String,
    #[serde(default)]
    files: Vec<ModFile>,
    #[serde(default)]
    dependencies: Vec<VersionDependency>,
}

#[derive(Debug, Deserialize)]
struct ModFile {
    url: String,
    filename: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    primary: bool,
}

#[derive(Debug, Deserialize)]
struct VersionDependency {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    version_id: Option<String>,
    #[serde(default)]
    dependency_type: String,
}

/// A mod that was written into the mods directory.
#[derive(Debug, Clone)]
pub struct InstalledMod {
    pub project_id: String,
    pub filename: String,
    pub version_id: String,
    pub version_number: String,
    /// Project ids of the required dependencies.
    pub dependencies: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct InstallOutcome {
    /// The requested mod first, then the dependencies that were installed.
    pub installed: Vec<InstalledMod>,
    /// Required dependencies that had no compatible version.
    pub skipped: Vec<String>,
}

impl InstallOutcome {
    pub fn root(&self) -> Option<&InstalledMod> {
        self.installed.first()
    }
}

/// Search Modrinth for projects of `request.project_type` matching the filters.
pub async fn search(request: ModSearchRequest<'_>) -> Result<ModSearchResult, ModrinthError> {
    logging::info(&format!(
        "modrinth search: type={}, query='{}', game_version={}, loader={}, offset={}",
        request.project_type.facet(),
        request.query,
        request.game_version.unwrap_or(""),
        request.loader.unwrap_or(""),
        request.offset
    ));
    let mut facets: Vec<Vec<String>> = vec![vec![format!(
        "project_type:{}",
        request.project_type.facet()
    )]];
    if let Some(game_version) = request
        .game_version
        .filter(|value| !value.trim().is_empty())
    {
        facets.push(vec![format!("versions:{game_version}")]);
    }
    if let Some(loader) = request.loader {
        facets.push(vec![format!("categories:{loader}")]);
    }

    // facet 是字符串数组的数组，序列化不会失败；失败时保持空串，与旧行为一致。
    let facets_json = match serde_json::to_string(&facets) {
        Ok(value) => value,
        Err(_) => String::new(),
    };
    let params: Vec<(&str, String)> = vec![
        ("query", request.query.to_owned()),
        ("facets", facets_json),
        ("offset", request.offset.to_string()),
        ("limit", PAGE_SIZE.to_string()),
    ];
    let response = client()?
        .get(SEARCH_URL)
        .query(&params)
        .send()
        .await?
        .error_for_status()?
        .json::<SearchResponse>()
        .await?;

    logging::info(&format!(
        "modrinth search returned {} hits (total {}) for type={}, offset={}",
        response.hits.len(),
        response.total_hits,
        request.project_type.facet(),
        request.offset
    ));
    Ok(ModSearchResult {
        hits: response.hits,
        total_hits: response.total_hits,
    })
}

/// 分块下载单个文件，同时向 `progress` 汇报字节进度。
async fn download_bytes(
    client: &reqwest::Client,
    file: &ModFile,
    progress: &mut (dyn FnMut(ContentProgress) + Send),
) -> Result<Vec<u8>, ModrinthError> {
    let mut response = client
        .get(file.url.as_str())
        .send()
        .await?
        .error_for_status()?;
    let total = file.size;
    let mut data: Vec<u8> = Vec::with_capacity((total as usize).min(16 * 1024 * 1024));
    let mut downloaded: u64 = 0;
    let mut last_emit = std::time::Instant::now();
    while let Some(chunk) = response.chunk().await? {
        data.extend_from_slice(&chunk);
        downloaded += chunk.len() as u64;
        let finished = total > 0 && downloaded >= total;
        if finished || last_emit.elapsed() >= CONTENT_PROGRESS_INTERVAL {
            last_emit = std::time::Instant::now();
            progress(ContentProgress {
                filename: file.filename.clone(),
                downloaded,
                total,
            });
        }
    }
    Ok(data)
}

/// Modrinth 内容文件的缓存路径；缓存目录不可用时返回 `None`。
///
/// 版本 id 唯一标识文件内容，命中即可直接复用，重复安装不再消耗流量。
fn content_cache_path(version_id: &str, filename: &str) -> Option<PathBuf> {
    // 版本 id 来自外部接口，拒绝含路径分隔符的异常值
    let id = Path::new(version_id).file_name()?.to_str()?;
    Some(
        config::cache_dir()
            .ok()?
            .join("content")
            .join(id)
            .join(sanitize_filename(filename)),
    )
}

/// 文件是否已就位：大小已知按大小比较，接口未给出大小时只判断存在。
fn content_is_cached(path: &Path, size: u64) -> bool {
    if size == 0 {
        return path.is_file();
    }
    std::fs::metadata(path).is_ok_and(|metadata| metadata.len() == size)
}

/// 缓存命中但目标不是同一份内容时，用缓存覆盖目标。
fn copy_cached_content(source: &Path, file: &ModFile, target: &Path) -> Result<(), ModrinthError> {
    if !content_is_cached(target, file.size) {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(source, target)?;
    }
    Ok(())
}

/// 缓存命中时把文件复制到目标并汇报完成进度，返回是否已处理。
fn copy_from_cache(
    cache: Option<&Path>,
    file: &ModFile,
    target: &Path,
    progress: &mut (dyn FnMut(ContentProgress) + Send),
) -> Result<bool, ModrinthError> {
    let Some(path) = cache.filter(|path| content_is_cached(path, file.size)) else {
        return Ok(false);
    };
    copy_cached_content(path, file, target)?;
    progress(ContentProgress {
        filename: file.filename.clone(),
        downloaded: file.size,
        total: file.size,
    });
    Ok(true)
}

/// 缓存用临时名加原子改名写入，避免并发任务读到半截文件。
fn write_cache_file(path: &Path, bytes: &[u8]) -> Result<(), ModrinthError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("file");
    let seq = CONTENT_PART_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_file_name(format!("{stem}.{}.{seq}.part", std::process::id()));
    std::fs::write(&temp, bytes)?;
    if std::fs::rename(&temp, path).is_err() {
        // 缓存写入失败不影响本次安装，忽略改名错误。
    }
    Ok(())
}

fn write_target_file(target: &Path, bytes: &[u8]) -> Result<(), ModrinthError> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(target, bytes)?;
    Ok(())
}

/// 取回内容文件写入 `target`：优先复用缓存目录，未命中时下载并回写缓存。
async fn fetch_to_target(
    client: &reqwest::Client,
    file: &ModFile,
    version_id: &str,
    target: &Path,
    progress: &mut (dyn FnMut(ContentProgress) + Send),
) -> Result<(), ModrinthError> {
    let cache = content_cache_path(version_id, &file.filename);
    if copy_from_cache(cache.as_deref(), file, target, &mut *progress)? {
        return Ok(());
    }
    let bytes = download_bytes(client, file, &mut *progress).await?;
    if let Some(path) = &cache {
        write_cache_file(path, &bytes)?;
    }
    write_target_file(target, &bytes)?;
    Ok(())
}

static CONTENT_PART_SEQ: AtomicU64 = AtomicU64::new(0);

/// 前置优先用作者指定的版本，拿不到再退回当前游戏版本下的最新兼容版本。
async fn resolve_version(
    client: &reqwest::Client,
    project_id: &str,
    pinned: Option<&str>,
    game_version: &str,
    loader: &str,
) -> Result<Option<ModVersion>, ModrinthError> {
    if let Some(version_id) = pinned {
        match fetch_version(client, version_id).await {
            Ok(version) => return Ok(Some(version)),
            Err(error) => logging::info(&format!(
                "pinned version {version_id} unavailable for {project_id}: {error}; falling back"
            )),
        }
    }
    Ok(
        fetch_versions(client, project_id, game_version, Some(loader))
            .await?
            .into_iter()
            .next(),
    )
}

/// 取出版本的主文件；没有主文件标记时退回第一个，`None` 表示版本不含文件。
fn take_primary_file(files: &mut Vec<ModFile>) -> Option<ModFile> {
    match files.iter().position(|file| file.primary) {
        Some(index) => Some(files.remove(index)),
        None if files.is_empty() => None,
        None => Some(files.remove(0)),
    }
}

/// 一次依赖链安装共享的客户端与目标信息，避免辅助函数参数过多。
struct InstallScope<'a> {
    client: &'a reqwest::Client,
    game_version: &'a str,
    loader: &'a str,
    mods_dir: &'a Path,
}

/// 处理队列中的一个项目：下载主文件并返回它和需要继续安装的前置。
///
/// 返回 `None` 表示作为前置安装时找不到可用版本或文件，由调用方计入跳过列表。
async fn install_project(
    scope: &InstallScope<'_>,
    project_id: &str,
    auto: bool,
    pinned: Option<&str>,
    progress: &mut (dyn FnMut(ContentProgress) + Send),
) -> Result<Option<(InstalledMod, Vec<(String, Option<String>)>)>, ModrinthError> {
    let Some(mut version) = resolve_version(
        scope.client,
        project_id,
        pinned,
        scope.game_version,
        scope.loader,
    )
    .await?
    else {
        if auto {
            return Ok(None);
        }
        logging::error(
            "modrinth",
            &format!(
                "no compatible version for {project_id} (game_version={}, loader={})",
                scope.game_version, scope.loader
            ),
        );
        return Err(ModrinthError::NoCompatibleVersion(project_id.to_owned()));
    };
    let Some(file) = take_primary_file(&mut version.files) else {
        if auto {
            return Ok(None);
        }
        logging::error(
            "modrinth",
            &format!(
                "version {} of {project_id} has no downloadable file",
                version.id
            ),
        );
        return Err(ModrinthError::NoFile(project_id.to_owned()));
    };

    let filename = sanitize_filename(&file.filename);
    fetch_to_target(
        scope.client,
        &file,
        &version.id,
        &scope.mods_dir.join(&filename),
        &mut *progress,
    )
    .await?;

    let required: Vec<(String, Option<String>)> = version
        .dependencies
        .iter()
        .filter(|dependency| dependency.dependency_type == "required")
        .filter_map(|dependency| {
            dependency
                .project_id
                .clone()
                .map(|project| (project, dependency.version_id.clone()))
        })
        .collect();
    let installed = InstalledMod {
        project_id: project_id.to_owned(),
        filename,
        version_id: version.id,
        version_number: version.version_number,
        dependencies: required
            .iter()
            .map(|(dependency, _)| dependency.clone())
            .collect(),
    };
    logging::info(&format!(
        "modrinth installed {}: version={} ({}) file={} dir={} required_deps={}",
        installed.project_id,
        installed.version_id,
        installed.version_number,
        installed.filename,
        scope.mods_dir.display(),
        installed.dependencies.len()
    ));
    Ok(Some((installed, required)))
}

/// Install `project` together with its required dependencies into `mods_dir`.
pub async fn install_with_dependencies(
    project: &str,
    game_version: &str,
    loader: &str,
    mods_dir: &Path,
    progress: &mut (dyn FnMut(ContentProgress) + Send),
) -> Result<InstallOutcome, ModrinthError> {
    logging::info(&format!(
        "modrinth install started: project={project}, game_version={game_version}, loader={loader}, dir={}",
        mods_dir.display()
    ));
    let client = client()?;
    std::fs::create_dir_all(mods_dir)?;
    let scope = InstallScope {
        client: &client,
        game_version,
        loader,
        mods_dir,
    };
    let mut installed = Vec::new();
    let mut skipped = Vec::new();
    let mut visited = HashSet::new();
    // (project id, 是否作为前置安装, 作者指定/兼容的最新版本 id)
    let mut queue: VecDeque<(String, bool, Option<String>)> = VecDeque::new();
    queue.push_back((project.to_owned(), false, None));

    while let Some((project_id, auto, pinned)) = queue.pop_front() {
        if !visited.insert(project_id.clone()) {
            continue;
        }
        if installed.len() >= MAX_INSTALLED_MODS {
            break;
        }

        let Some((mod_info, dependencies)) =
            install_project(&scope, &project_id, auto, pinned.as_deref(), &mut *progress).await?
        else {
            skipped.push(project_id);
            continue;
        };
        installed.push(mod_info);
        for (dependency, pinned) in dependencies {
            queue.push_back((dependency, true, pinned));
        }
    }

    logging::info(&format!(
        "modrinth install finished: project={project}, installed={}, skipped={}",
        installed.len(),
        skipped.len()
    ));
    if !skipped.is_empty() {
        logging::error(
            "modrinth",
            &format!(
                "skipped required dependencies for {project}: {}",
                skipped.join(", ")
            ),
        );
    }
    Ok(InstallOutcome { installed, skipped })
}

/// Install one resource pack, shader pack or data pack without a dependency chain.
pub async fn install_content(
    project: &str,
    game_version: &str,
    target_dir: &Path,
    progress: &mut (dyn FnMut(ContentProgress) + Send),
) -> Result<InstallOutcome, ModrinthError> {
    logging::info(&format!(
        "modrinth content install started: project={project}, game_version={game_version}, dir={}",
        target_dir.display()
    ));
    let client = client()?;
    std::fs::create_dir_all(target_dir)?;
    let versions = fetch_versions(&client, project, game_version, None).await?;
    let Some(version) = versions.into_iter().next() else {
        logging::error(
            "modrinth",
            &format!("no compatible version for {project} (game_version={game_version})"),
        );
        return Err(ModrinthError::NoCompatibleVersion(project.to_owned()));
    };
    let mut files = version.files;
    let file = match files.iter().position(|file| file.primary) {
        Some(index) => files.remove(index),
        None if files.is_empty() => {
            logging::error(
                "modrinth",
                &format!(
                    "version {} of {project} has no downloadable file",
                    version.id
                ),
            );
            return Err(ModrinthError::NoFile(project.to_owned()));
        }
        None => files.remove(0),
    };
    let filename = sanitize_filename(&file.filename);
    fetch_to_target(
        &client,
        &file,
        &version.id,
        &target_dir.join(&filename),
        progress,
    )
    .await?;
    logging::info(&format!(
        "modrinth content installed: project={project}, version={} ({}) file={} dir={}",
        version.id,
        version.version_number,
        filename,
        target_dir.display()
    ));
    Ok(InstallOutcome {
        installed: vec![InstalledMod {
            project_id: project.to_owned(),
            filename,
            version_id: version.id,
            version_number: version.version_number,
            dependencies: Vec::new(),
        }],
        skipped: Vec::new(),
    })
}

/// Download the primary file of the newest compatible version of `project` to `dest`.
///
/// Used for modpacks: the archive is downloaded first and then installed by
/// [`crate::core::modpack`].
pub async fn download_primary_file(
    project: &str,
    game_version: &str,
    loader: Option<&str>,
    dest: &Path,
    progress: &mut (dyn FnMut(ContentProgress) + Send),
) -> Result<(), ModrinthError> {
    let client = client()?;
    let versions = fetch_versions(&client, project, game_version, loader).await?;
    let Some(version) = versions.into_iter().next() else {
        logging::error(
            "modrinth",
            &format!("no compatible version for {project} (game_version={game_version})"),
        );
        return Err(ModrinthError::NoCompatibleVersion(project.to_owned()));
    };
    let mut files = version.files;
    let file = match files.iter().position(|file| file.primary) {
        Some(index) => files.remove(index),
        None if files.is_empty() => {
            logging::error(
                "modrinth",
                &format!(
                    "version {} of {project} has no downloadable file",
                    version.id
                ),
            );
            return Err(ModrinthError::NoFile(project.to_owned()));
        }
        None => files.remove(0),
    };
    logging::info(&format!(
        "modrinth downloading {project} version {} -> {}",
        version.id,
        dest.display()
    ));
    let result = fetch_to_target(&client, &file, &version.id, dest, progress).await;
    if let Err(error) = &result {
        logging::error(
            "modrinth",
            &format!(
                "failed to download {project} version {}: {error}",
                version.id
            ),
        );
    }
    result
}

/// Latest compatible version of `project`, as `(version id, version number)`.
pub async fn latest_version(
    project: &str,
    game_version: &str,
    loader: Option<&str>,
) -> Result<Option<(String, String)>, ModrinthError> {
    let client = client()?;
    let versions = fetch_versions(&client, project, game_version, loader).await?;
    Ok(versions
        .into_iter()
        .next()
        .map(|version| (version.id, version.version_number)))
}

/// 远程图标的本地缓存路径；缓存目录不可用时返回 `None`。
///
/// 文件名用 URL 哈希，保留原扩展名让加载器按格式解码。
pub fn icon_cache_path(icon_url: &str) -> Option<PathBuf> {
    let mut hasher = DefaultHasher::new();
    icon_url.hash(&mut hasher);
    let stem = format!("{:016x}", hasher.finish());
    let file_name = match image_extension(icon_url) {
        Some(ext) => format!("{stem}.{ext}"),
        None => stem,
    };
    Some(config::cache_dir().ok()?.join("icons").join(file_name))
}

/// 把远程图标下载到缓存文件，已缓存时跳过。
pub async fn cache_icon(icon_url: &str) -> Result<(), ModrinthError> {
    let Some(path) = icon_cache_path(icon_url) else {
        return Ok(());
    };
    if path.is_file() {
        return Ok(());
    }
    let bytes = client()?
        .get(icon_url)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // 界面在写入过程中读到残缺文件会缓存解码失败，因此先写临时文件再原子改名。
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("icon");
    let temp = path.with_file_name(format!("{stem}.{}.part", std::process::id()));
    std::fs::write(&temp, bytes)?;
    if let Err(error) = std::fs::rename(&temp, &path) {
        if std::fs::remove_file(&temp).is_err() {
            // 临时文件清理失败不影响缓存结果，忽略即可。
        }
        // 并发下载同一图标时目标可能已存在，此时缓存已就绪
        if !path.is_file() {
            return Err(error.into());
        }
    }
    Ok(())
}

fn image_extension(url: &str) -> Option<String> {
    let name = url.rsplit('/').next()?.split(['?', '#']).next()?;
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif").then_some(ext)
}

async fn fetch_versions(
    client: &reqwest::Client,
    project: &str,
    game_version: &str,
    loader: Option<&str>,
) -> Result<Vec<ModVersion>, ModrinthError> {
    // 字符串数组序列化不会失败；失败时退回空串，保持旧行为。
    let game_versions_json = match serde_json::to_string(&[game_version]) {
        Ok(value) => value,
        Err(_) => String::new(),
    };
    let mut params: Vec<(&str, String)> = vec![("game_versions", game_versions_json)];
    if let Some(loader) = loader.filter(|loader| !loader.trim().is_empty()) {
        let loaders_json = match serde_json::to_string(&[loader]) {
            Ok(value) => value,
            Err(_) => String::new(),
        };
        params.push(("loaders", loaders_json));
    }
    let url = format!("https://api.modrinth.com/v2/project/{project}/version");
    let response = client.get(url).query(&params).send().await?;
    // 404 意味着项目名写错，直接给出项目标识而不是原始 URL
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        logging::error("modrinth", &format!("project not found: {project}"));
        return Err(ModrinthError::ProjectNotFound(project.to_owned()));
    }
    Ok(response
        .error_for_status()?
        .json::<Vec<ModVersion>>()
        .await?)
}

async fn fetch_version(
    client: &reqwest::Client,
    version_id: &str,
) -> Result<ModVersion, ModrinthError> {
    Ok(client
        .get(format!("{VERSION_URL}/{version_id}"))
        .send()
        .await?
        .error_for_status()?
        .json::<ModVersion>()
        .await?)
}

fn sanitize_filename(filename: &str) -> String {
    // 文件名来自外部 API，只取最后一段，避免路径穿越
    Path::new(filename)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("mod.jar")
        .to_owned()
}

fn client() -> Result<reqwest::Client, ModrinthError> {
    Ok(reqwest::Client::builder().user_agent(USER_AGENT).build()?)
}
