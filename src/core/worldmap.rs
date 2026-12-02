//! 存档地图渲染，封装 conic-worldmap。
//!
//! GUI 与 CLI 共用这里的逻辑：列出游戏目录下的存档，打开某个世界并把可见区域
//! 渲染成 RGBA 位图（1 个世界方块 = 1 像素）。渲染结果只含像素缓冲，由调用方决定
//! 是显示为纹理还是写成 PNG。

use std::path::{Path, PathBuf};

use conic_worldmap::{RenderOptions, RenderRequest, WorldMap};
use thiserror::Error;

/// 单次渲染允许的最大边长（世界方块数）。
///
/// conic-worldmap 按 1 方块 1 像素输出，边长 2048 即约 16 MB 的 RGBA 缓冲；
/// 再大内存与耗时都会失控，因此视口缩放到此为止。
pub const MAX_SIDE: u32 = 2048;

#[derive(Debug, Error)]
pub enum WorldmapError {
    #[error(transparent)]
    World(#[from] conic_worldmap::WorldError),
    #[error("failed to read the saves directory: {0}")]
    Io(#[from] std::io::Error),
}

/// 渲染结果：RGBA 像素缓冲，左上角对应请求矩形的左上角。
pub struct MapImage {
    pub rgba: Vec<u8>,
    pub width: usize,
    pub height: usize,
}

/// 已打开的世界句柄。
///
/// 内部持有 conic-worldmap 的区域缓存，跨多次渲染复用可避免重复解压区块，
/// 因此视口平移/缩放时应尽量复用同一个 `World` 而不是每次重新打开。
pub struct World {
    inner: WorldMap,
}

impl World {
    pub fn open(world_dir: &Path) -> Result<World, WorldmapError> {
        Ok(World {
            inner: WorldMap::open(world_dir)?,
        })
    }

    /// 出生点的世界方块坐标，用作视口初始中心。
    pub fn spawn(&self) -> (i32, i32) {
        self.inner.spawn()
    }

    /// 以 `(center_x, center_z)` 为中心渲染 `size × size` 方块的区域。
    pub fn render(
        &self,
        center_x: i32,
        center_z: i32,
        size: u32,
    ) -> Result<MapImage, WorldmapError> {
        let size = size.clamp(1, MAX_SIDE);
        let result = self.inner.render(
            &RenderRequest::new(center_x, center_z, size, size),
            &RenderOptions::default(),
        )?;
        Ok(MapImage {
            rgba: result.pixels,
            width: result.width,
            height: result.height,
        })
    }
}

/// 列出 `game_dir/saves` 下含 `level.dat` 的存档目录名，按名称排序。
pub fn list_worlds(game_dir: &Path) -> Result<Vec<String>, WorldmapError> {
    let saves = game_dir.join("saves");
    let mut worlds = Vec::new();
    // 没有 saves 目录视为「无存档」，而不是错误：全新实例本就还没进过游戏。
    let Ok(entries) = std::fs::read_dir(&saves) else {
        return Ok(worlds);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && path.join("level.dat").is_file() {
            if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                worlds.push(name.to_owned());
            }
        }
    }
    worlds.sort();
    Ok(worlds)
}

/// 某个存档的世界目录。
pub fn world_dir(game_dir: &Path, name: &str) -> PathBuf {
    game_dir.join("saves").join(name.trim())
}
