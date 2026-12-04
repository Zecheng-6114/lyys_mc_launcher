//! 本启动器的独立实例：一个实例对应 instances/<id>/instance.json 与独立游戏目录。
//!
//! 实例记录同时服务于 GUI 与 CLI。旧的 versions/<version_id> 实例继续按原有配置工作，
//! 这里只负责新格式。

use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::logging;

pub const INSTANCE_FILE: &str = "instance.json";
pub const FORMAT_VERSION: u32 = 1;
pub const DEFAULT_GAME_DIR: &str = ".minecraft";

#[derive(Debug, Error)]
pub enum InstanceError {
    #[error("failed to read or write the instance: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse the instance: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("invalid instance id: {0}")]
    InvalidId(String),
    #[error("invalid instance path: {0}")]
    InvalidPath(String),
    #[error("instance already exists: {0}")]
    Duplicate(String),
    #[error("instance not found: {0}")]
    NotFound(String),
}

/// 实例的游戏目录布局。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstanceLayout {
    /// 独立实例：instances/<id>/.minecraft。
    #[default]
    Instance,
    /// 版本隔离：versions/<version_id>。
    Version,
}

/// instance.json 的磁盘结构。
///
/// 字段全部带默认值，旧版本或手工编辑的文件缺少字段时仍可读取。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceRecord {
    #[serde(default = "default_format")]
    pub format: u32,
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// 指向 <Minecraft 目录>/versions/<version_id> 下的运行时。
    pub version_id: String,
    /// 相对实例目录的游戏目录，默认是 .minecraft；版本隔离时记录版本目录。
    #[serde(default = "default_game_dir")]
    pub game_dir: String,
    /// 创建时选择的布局；旧实例没有该字段时按独立实例处理。
    #[serde(default)]
    pub layout: InstanceLayout,
    #[serde(default)]
    pub java_path: String,
    #[serde(default)]
    pub memory_mb: u32,
    /// 实例来源，local 或 modpack；仅用于展示与排查，不影响启动。
    #[serde(default)]
    pub source: String,
}

impl InstanceRecord {
    pub fn new(id: String, name: String, version_id: String) -> Self {
        Self {
            format: FORMAT_VERSION,
            id,
            name,
            version_id,
            game_dir: DEFAULT_GAME_DIR.to_owned(),
            layout: InstanceLayout::Instance,
            java_path: String::new(),
            memory_mb: 0,
            source: String::new(),
        }
    }
}

/// 扫描并校验后的实例。
#[derive(Debug, Clone)]
pub struct Instance {
    pub record: InstanceRecord,
    /// 解析后的游戏目录；相对路径已拼到实例目录下。
    pub game_dir: PathBuf,
    /// 对应的版本 JSON 是否存在。
    pub runtime_installed: bool,
}

impl Instance {
    pub fn id(&self) -> &str {
        &self.record.id
    }

    pub fn display_name(&self) -> &str {
        let name = self.record.name.trim();
        if name.is_empty() {
            &self.record.id
        } else {
            name
        }
    }
}

pub struct ScanResult {
    pub instances: Vec<Instance>,
    pub warnings: Vec<String>,
}

pub fn instances_dir(minecraft_dir: &Path) -> PathBuf {
    minecraft_dir.join("instances")
}

pub fn instance_dir(minecraft_dir: &Path, id: &str) -> PathBuf {
    instances_dir(minecraft_dir).join(id)
}

pub fn record_path(minecraft_dir: &Path, id: &str) -> PathBuf {
    instance_dir(minecraft_dir, id).join(INSTANCE_FILE)
}

/// 读取 instances 下所有实例；损坏的条目写入 warnings，不阻断其余实例。
pub fn scan(minecraft_dir: &Path) -> ScanResult {
    let mut instances = Vec::new();
    let mut warnings = Vec::new();
    let dir = instances_dir(minecraft_dir);
    let Ok(entries) = fs::read_dir(&dir) else {
        return ScanResult {
            instances,
            warnings,
        };
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(id) = path.file_name().and_then(|name| name.to_str()) else {
            warnings.push(format!(
                "{}: non-UTF-8 instance directory name",
                path.display()
            ));
            continue;
        };
        match load(minecraft_dir, id) {
            Ok(instance) => {
                if instance.record.format > FORMAT_VERSION {
                    warnings.push(format!(
                        "{}: unsupported instance format {}, reading as version {}",
                        id, instance.record.format, FORMAT_VERSION
                    ));
                }
                instances.push(instance);
            }
            Err(error) => warnings.push(format!("{id}: {error}")),
        }
    }
    instances.sort_by(|left, right| {
        left.display_name()
            .to_lowercase()
            .cmp(&right.display_name().to_lowercase())
            .then_with(|| left.id().cmp(right.id()))
    });
    ScanResult {
        instances,
        warnings,
    }
}

pub fn load(minecraft_dir: &Path, id: &str) -> Result<Instance, InstanceError> {
    if !valid_id(id) {
        return Err(InstanceError::InvalidId(id.to_owned()));
    }
    let dir = instance_dir(minecraft_dir, id);
    let text = fs::read_to_string(dir.join(INSTANCE_FILE))?;
    let record: InstanceRecord = serde_json::from_str(&text)?;
    if record.id.trim() != id {
        return Err(InstanceError::InvalidId(format!(
            "{} (directory {id})",
            record.id
        )));
    }
    let game_dir = match record.layout {
        InstanceLayout::Instance => resolve_game_dir(&dir, &record.game_dir)?,
        InstanceLayout::Version => minecraft_dir.join("versions").join(&record.version_id),
    };
    let runtime_installed = version_json(minecraft_dir, &record.version_id).is_file();
    Ok(Instance {
        record,
        game_dir,
        runtime_installed,
    })
}

pub fn create(
    minecraft_dir: &Path,
    mut record: InstanceRecord,
    make_game_dir: bool,
) -> Result<Instance, InstanceError> {
    if !valid_id(&record.id) {
        logging::error(
            "instance",
            &format!("cannot create instance with invalid id: {}", record.id),
        );
        return Err(InstanceError::InvalidId(record.id.clone()));
    }
    record.format = FORMAT_VERSION;
    let dir = instance_dir(minecraft_dir, &record.id);
    if dir.join(INSTANCE_FILE).exists() {
        logging::error(
            "instance",
            &format!("cannot create instance {}: already exists", record.id),
        );
        return Err(InstanceError::Duplicate(record.id.clone()));
    }
    // 整合包会先把游戏文件写进实例目录，这里允许目录已经存在，只补 instance.json。
    let created_dir = !dir.exists();
    fs::create_dir_all(&dir)?;
    if record.layout == InstanceLayout::Instance
        && make_game_dir
        && is_relative_game_dir(&record.game_dir)
    {
        let game_dir = resolve_game_dir(&dir, &record.game_dir)?;
        fs::create_dir_all(&game_dir)?;
    }
    if let Err(error) = write_record(&dir, &record) {
        if created_dir && fs::remove_dir_all(&dir).is_err() {
            // 实例目录是本次新建的，写记录失败后尽力回滚；回滚失败不影响原始错误。
        }
        return Err(error);
    }
    let instance = load(minecraft_dir, &record.id)?;
    logging::info(&format!(
        "instance created: id={} name={} version={} layout={:?} game_dir={}",
        instance.record.id,
        instance.display_name(),
        instance.record.version_id,
        instance.record.layout,
        instance.game_dir.display()
    ));
    Ok(instance)
}

pub fn save(minecraft_dir: &Path, record: &InstanceRecord) -> Result<Instance, InstanceError> {
    if !valid_id(&record.id) {
        return Err(InstanceError::InvalidId(record.id.clone()));
    }
    let dir = instance_dir(minecraft_dir, &record.id);
    if !dir.is_dir() {
        logging::error(
            "instance",
            &format!(
                "cannot save instance {}: directory {} not found",
                record.id,
                dir.display()
            ),
        );
        return Err(InstanceError::NotFound(record.id.clone()));
    }
    let mut record = record.clone();
    record.format = FORMAT_VERSION;
    write_record(&dir, &record)?;
    let instance = load(minecraft_dir, &record.id)?;
    logging::info(&format!(
        "instance saved: id={} name={} version={} layout={:?} game_dir={}",
        instance.record.id,
        instance.display_name(),
        instance.record.version_id,
        instance.record.layout,
        instance.game_dir.display()
    ));
    Ok(instance)
}

pub fn remove(minecraft_dir: &Path, id: &str) -> Result<(), InstanceError> {
    if !valid_id(id) {
        return Err(InstanceError::InvalidId(id.to_owned()));
    }
    let dir = instance_dir(minecraft_dir, id);
    if !dir.is_dir() {
        logging::error(
            "instance",
            &format!(
                "cannot remove instance {id}: directory {} not found",
                dir.display()
            ),
        );
        return Err(InstanceError::NotFound(id.to_owned()));
    }
    fs::remove_dir_all(&dir)?;
    logging::info(&format!("instance removed: id={id} dir={}", dir.display()));
    Ok(())
}

/// 按 id 或显示名查找；id 精确匹配优先，其次忽略大小写匹配显示名。
pub fn find(minecraft_dir: &Path, query: &str) -> Option<Instance> {
    let query = query.trim();
    if query.is_empty() {
        return None;
    }
    let scan = scan(minecraft_dir);
    scan.instances
        .iter()
        .find(|instance| instance.id() == query)
        .or_else(|| {
            scan.instances
                .iter()
                .find(|instance| instance.display_name().eq_ignore_ascii_case(query))
        })
        .cloned()
}

/// 由显示名生成一个尚未占用的实例 id。
///
/// 非 ASCII 名称无法稳定地转成路径，退回 instance 加序号；显示名保留原文。
pub fn unique_id(minecraft_dir: &Path, name: &str) -> String {
    let base = slug(name);
    let base = if base.is_empty() {
        "instance".to_owned()
    } else {
        base
    };
    let root = instances_dir(minecraft_dir);
    let mut candidate = base.clone();
    let mut index = 2_u32;
    while root.join(&candidate).exists() {
        candidate = format!("{base}-{index}");
        index += 1;
    }
    candidate
}

pub fn valid_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 64 {
        return false;
    }
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    id.chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
}

fn slug(name: &str) -> String {
    let mut slug = String::new();
    for character in name.chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-');
    slug.chars().take(48).collect()
}

fn resolve_game_dir(instance_dir: &Path, game_dir: &str) -> Result<PathBuf, InstanceError> {
    let game_dir = game_dir.trim();
    if game_dir.is_empty() {
        return Ok(instance_dir.join(DEFAULT_GAME_DIR));
    }
    let path = Path::new(game_dir);
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(InstanceError::InvalidPath(game_dir.to_owned()));
    }
    Ok(instance_dir.join(path))
}

fn is_relative_game_dir(game_dir: &str) -> bool {
    !Path::new(game_dir.trim()).is_absolute()
}

fn write_record(dir: &Path, record: &InstanceRecord) -> Result<(), InstanceError> {
    let bytes = serde_json::to_vec_pretty(record)?;
    let temp = dir.join(format!(".{INSTANCE_FILE}.tmp"));
    let written = (|| -> Result<(), InstanceError> {
        let mut file = fs::File::create(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, dir.join(INSTANCE_FILE))?;
        Ok(())
    })();
    if written.is_err() && fs::remove_file(&temp).is_err() {
        // 写实例记录失败后尽力清理临时文件，清理失败不影响错误返回。
    }
    written
}

fn version_json(minecraft_dir: &Path, version_id: &str) -> PathBuf {
    minecraft_dir
        .join("versions")
        .join(version_id)
        .join(format!("{version_id}.json"))
}

fn default_format() -> u32 {
    FORMAT_VERSION
}

fn default_game_dir() -> String {
    DEFAULT_GAME_DIR.to_owned()
}

/// 为已安装的版本创建实例记录。
///
/// layout 决定游戏目录：独立实例使用 instances/<id>/.minecraft，
/// 版本隔离使用 versions/<version_id>。名称留空时用版本 id 生成 id。
pub fn create_for_version(
    minecraft_dir: &Path,
    version_id: &str,
    name: &str,
    layout: InstanceLayout,
    source_kind: &str,
) -> Result<Instance, InstanceError> {
    let base = if name.trim().is_empty() {
        version_id
    } else {
        name.trim()
    };
    let id = unique_id(minecraft_dir, base);
    let mut record = InstanceRecord::new(id, name.trim().to_owned(), version_id.to_owned());
    record.layout = layout;
    record.source = source_kind.to_owned();
    if layout == InstanceLayout::Version {
        record.game_dir = format!("versions/{version_id}");
    }
    create(minecraft_dir, record, layout == InstanceLayout::Instance)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// 测试临时目录名后缀，避免并行用例互相覆盖。
    fn stamp() -> u128 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    }

    #[test]
    fn accepts_safe_ids() {
        assert!(valid_id("survival-1"));
        assert!(valid_id("a"));
        assert!(!valid_id("../x"));
        assert!(!valid_id("a b"));
        assert!(!valid_id(""));
    }

    #[test]
    fn rejects_parent_paths() {
        let dir = Path::new("instances/x");
        assert!(resolve_game_dir(dir, "../outside").is_err());
        assert!(resolve_game_dir(dir, ".minecraft").is_ok());
        assert!(resolve_game_dir(dir, "D:/outside").is_ok());
    }

    #[test]
    fn creates_version_layout_without_minecraft_dir() {
        let root = std::env::temp_dir().join(format!(
            "lyys-instance-version-{}-{}",
            stamp(),
            std::process::id()
        ));
        let version_dir = root.join("versions").join("1.20.1");
        fs::create_dir_all(&version_dir).unwrap();
        fs::write(version_dir.join("1.20.1.json"), "{}").unwrap();
        let created = create_for_version(
            &root,
            "1.20.1",
            "Versioned",
            InstanceLayout::Version,
            "local",
        )
        .unwrap();
        assert_eq!(created.record.layout, InstanceLayout::Version);
        assert_eq!(created.game_dir, version_dir);
        assert!(
            !instance_dir(&root, created.id())
                .join(DEFAULT_GAME_DIR)
                .exists()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn creates_native_instance_with_minecraft_dir() {
        let root =
            std::env::temp_dir().join(format!("lyys-instance-{}-{}", stamp(), std::process::id()));
        let version_dir = root.join("versions").join("1.20.1");
        fs::create_dir_all(&version_dir).unwrap();
        fs::write(version_dir.join("1.20.1.json"), "{}").unwrap();
        let record = InstanceRecord::new(
            "survival".to_owned(),
            "Survival".to_owned(),
            "1.20.1".to_owned(),
        );
        let created = create(&root, record, true).unwrap();
        assert!(created.game_dir.is_dir());
        assert!(created.game_dir.ends_with(DEFAULT_GAME_DIR));
        assert!(record_path(&root, "survival").is_file());
        let loaded = load(&root, "survival").unwrap();
        assert_eq!(loaded.record.version_id, "1.20.1");
        assert!(loaded.runtime_installed);
        fs::remove_dir_all(root).unwrap();
    }
}
