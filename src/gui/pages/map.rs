//! 启动页的「存档地图」区：选择实例存档，在视口内拖动/缩放渲染地图。

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui;

use crate::core::i18n::{t, tf};
use crate::core::logging;
use crate::core::worldmap::{self, MapImage};
use crate::gui::app::{App, Message};

/// 视口控件的固定显示边长（逻辑点）。渲染出的方块区域会被缩放绘制到这里。
const VIEW_PX: f32 = 480.0;
/// 视口缩放的最小边长（世界方块数）。
const MIN_SIDE: u32 = 64;
/// 过采样倍数：实际渲染边长 = 视口边长 × 该倍数。
const OVERSCAN: u32 = 2;

impl App {
    pub(crate) fn launch_map_section(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.separator();
        ui.label(t("map.title"));

        // 目录或实例切换后重新扫描存档。
        let game_dir = self.map_game_dir();
        if self.map_worlds_dir != game_dir.display().to_string() {
            self.map_scan();
        }

        self.map_world_controls(ui);

        if self.map_worlds.is_empty() {
            ui.label(t("map.empty"));
        }

        let ctx = ui.ctx().clone();
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(VIEW_PX, VIEW_PX), egui::Sense::drag());
        ui.painter()
            .rect_filled(rect, 2.0, egui::Color32::from_black_alpha(40));

        self.map_handle_interaction(ui, &response, &ctx);
        self.map_paint_view(ui, rect);

        ui.label(
            egui::RichText::new(tf(
                "map.hint",
                &[("size", self.map_size.to_string().as_str())],
            ))
            .weak()
            .small(),
        );
        if let Some(error) = &self.map_error {
            ui.colored_label(ui.visuals().error_fg_color, error.as_str());
        }
    }

    /// 存档选择行：世界下拉、打开按钮与渲染中的转圈。
    fn map_world_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(t("map.world"));
            // 先克隆选项列表：否则对 self.map_worlds 的不可变借用会与
            // selectable_value 需要的 &mut self.map_world_index 冲突。
            let options: Vec<(usize, String)> =
                self.map_worlds.iter().cloned().enumerate().collect();
            let selected = self
                .map_world_index
                .and_then(|index| self.map_worlds.get(index).cloned())
                .unwrap_or_else(|| t("map.none").to_owned());
            let previous_index = self.map_world_index;
            egui::ComboBox::from_id_salt("map_world")
                .selected_text(&selected)
                .show_ui(ui, |ui| {
                    for (index, name) in options {
                        ui.selectable_value(&mut self.map_world_index, Some(index), &name);
                    }
                });
            if self.map_world_index != previous_index {
                if let Some(name) = self
                    .map_world_index
                    .and_then(|index| self.map_worlds.get(index))
                {
                    logging::info(&format!("worldmap: selected world {name}"));
                }
            }
            let can_open = self.map_world_index.is_some();
            if ui
                .add_enabled(can_open, egui::Button::new(t("map.open")))
                .clicked()
            {
                let ctx = ui.ctx().clone();
                self.map_open_selected(&ctx);
            }
            if self.map_rendering {
                ui.add(egui::widgets::Spinner::new().size(14.0));
            }
        });
    }

    /// 视口交互：拖动只平移现有纹理，松手提交中心；滚轮缩放后重渲。
    fn map_handle_interaction(
        &mut self,
        ui: &egui::Ui,
        response: &egui::Response,
        ctx: &egui::Context,
    ) {
        // 拖拽期间只平移现有纹理；松手提交中心后保持平移不变，
        // 直到对应的新纹理到达才扣减，画面不会回弹到旧位置。
        if response.dragged() {
            self.map_drag_offset += response.drag_delta();
        }
        if response.drag_stopped() {
            let delta = self.map_drag_offset - self.map_offset_base;
            if delta != egui::Vec2::ZERO {
                let blocks_per_px = self.map_size as f32 / VIEW_PX;
                self.map_center.0 = self
                    .map_center
                    .0
                    .saturating_sub((delta.x * blocks_per_px) as i32);
                self.map_center.1 = self
                    .map_center
                    .1
                    .saturating_add((delta.y * blocks_per_px) as i32);
                self.map_offset_base = self.map_drag_offset;
                logging::info(&format!(
                    "worldmap: view center moved to ({}, {})",
                    self.map_center.0, self.map_center.1
                ));
                self.map_render(ctx);
            }
        }
        if response.hovered() {
            let zoom = ui.input(|state| state.zoom_delta());
            if (zoom - 1.0).abs() > 0.01 {
                let side = (self.map_size as f32 / zoom) as u32;
                let side = side.clamp(MIN_SIDE, worldmap::MAX_SIDE);
                if side != self.map_size {
                    self.map_size = side;
                    // 比例变了，旧纹理不再对应任何平移量，回到中心重渲。
                    self.map_drag_offset = egui::Vec2::ZERO;
                    self.map_offset_base = egui::Vec2::ZERO;
                    self.map_request_render(ctx);
                }
            }
        }
    }

    /// 按当前比例与拖动位移绘制纹理，没有纹理时给出状态提示。
    fn map_paint_view(&self, ui: &egui::Ui, rect: egui::Rect) {
        if let Some(texture) = &self.map_texture {
            // 纹理覆盖 map_tex_blocks 个方块（含过采样），显示窗口只有
            // map_size 个方块；把纹理按当前比例摊到屏幕上再与视口求交，
            // 只画落在视口内的部分并换算 UV，绘制天然不越出矩形。
            let blocks_per_px = self.map_size as f32 / VIEW_PX;
            let tex_px = self.map_tex_blocks as f32 / blocks_per_px.max(f32::EPSILON);
            let drawn = egui::Rect::from_center_size(
                rect.center() + self.map_drag_offset,
                egui::vec2(tex_px, tex_px),
            );
            let visible = drawn.intersect(rect);
            if visible.is_positive() {
                let uv = egui::Rect::from_min_max(
                    egui::pos2(
                        (visible.min.x - drawn.min.x) / tex_px,
                        (visible.min.y - drawn.min.y) / tex_px,
                    ),
                    egui::pos2(
                        (visible.max.x - drawn.min.x) / tex_px,
                        (visible.max.y - drawn.min.y) / tex_px,
                    ),
                );
                ui.painter()
                    .image(texture.id(), visible, uv, egui::Color32::WHITE);
            }
        } else {
            let hint = if self.map_world.is_some() {
                t("map.rendering")
            } else {
                t("map.select")
            };
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                hint,
                egui::FontId::proportional(14.0),
                ui.visuals().weak_text_color(),
            );
        }
    }

    /// 当前选中实例对应的游戏目录：独立实例使用自己的目录，旧实例按隔离开关计算。
    fn map_game_dir(&self) -> PathBuf {
        let key = self.launch_version.trim();
        if !key.is_empty() {
            if let Some(dir) = self.instance_game_dir(key) {
                return dir;
            }
        }
        self.minecraft_dir()
    }

    /// 重新扫描存档目录；目录变化后旧的世界句柄与画面作废。
    fn map_scan(&mut self) {
        let game_dir = self.map_game_dir();
        self.map_worlds_dir = game_dir.display().to_string();
        // 递增序号让在途的旧渲染结果失效，避免切目录后画面被过期数据覆盖。
        self.map_seq += 1;
        self.map_rendering = false;
        self.map_pending = false;
        let started = std::time::Instant::now();
        match worldmap::list_worlds(&game_dir) {
            Ok(worlds) => {
                logging::info(&format!(
                    "worldmap: scanned {} world(s) in {} ({} ms)",
                    worlds.len(),
                    game_dir.display(),
                    started.elapsed().as_millis()
                ));
                self.map_worlds = worlds;
                self.map_retain_world_index();
                self.map_reset_view();
                self.map_error = None;
            }
            Err(error) => {
                logging::error("worldmap", &error.to_string());
                self.map_worlds.clear();
                self.map_world_index = None;
                self.map_reset_view();
                self.map_error = Some(error.to_string());
            }
        }
    }

    /// 尽量保留之前选中的存档名，找不到则回退到第一个。
    fn map_retain_world_index(&mut self) {
        let keep = self
            .map_world_index
            .and_then(|index| self.map_worlds.get(index).cloned());
        let index = keep
            .and_then(|name| self.map_worlds.iter().position(|world| world == &name))
            .or_else(|| (!self.map_worlds.is_empty()).then_some(0));
        self.map_world_index = index;
    }

    /// 存档列表变化后，旧世界句柄、纹理与拖动位移都不再与视口对应。
    fn map_reset_view(&mut self) {
        self.map_world = None;
        self.map_texture = None;
        self.map_drag_offset = egui::Vec2::ZERO;
        self.map_offset_base = egui::Vec2::ZERO;
    }

    /// 打开选中的存档，把视口移到出生点并渲染第一帧。
    fn map_open_selected(&mut self, ctx: &egui::Context) {
        let Some(name) = self
            .map_world_index
            .and_then(|index| self.map_worlds.get(index).cloned())
        else {
            return;
        };
        let dir = worldmap::world_dir(&self.map_game_dir(), &name);
        match worldmap::World::open(&dir) {
            Ok(world) => {
                logging::info(&format!(
                    "worldmap: opened world {} ({})",
                    name,
                    dir.display()
                ));
                let world = Arc::new(world);
                self.map_center = world.spawn();
                self.map_size = 512;
                self.map_texture = None;
                self.map_drag_offset = egui::Vec2::ZERO;
                self.map_offset_base = egui::Vec2::ZERO;
                self.map_error = None;
                self.map_world = Some(world);
                self.map_render(ctx);
            }
            Err(error) => {
                logging::error("worldmap", &error.to_string());
                self.map_world = None;
                self.map_texture = None;
                self.map_error = Some(tf(
                    "map.open_failed",
                    &[("error", error.to_string().as_str())],
                ));
            }
        }
    }

    /// 请求渲染：若已有渲染在途则记为待办，完成后自动补渲一次，避免拖拽卡顿。
    fn map_request_render(&mut self, ctx: &egui::Context) {
        if self.map_rendering {
            self.map_pending = true;
        } else {
            self.map_render(ctx);
        }
    }

    fn map_render(&mut self, ctx: &egui::Context) {
        let Some(world) = self.map_world.clone() else {
            return;
        };
        let (center_x, center_z) = self.map_center;
        // 过采样：多渲染一倍边长，拖拽露出的边缘直接取自现有纹理，
        // 不必等待重渲；渲染量随视口缩放同步变化，代价可控。
        let blocks = (self.map_size * OVERSCAN).min(worldmap::MAX_SIDE).max(1);
        self.map_seq += 1;
        let seq = self.map_seq;
        self.map_rendering = true;
        self.map_pending = false;
        let tx = self.tx.clone();
        let repaint = ctx.clone();
        self.handle.spawn(async move {
            let result =
                tokio::task::spawn_blocking(move || world.render(center_x, center_z, blocks))
                    .await
                    .map_err(|error| error.to_string())
                    .and_then(|rendered| rendered.map_err(|error| error.to_string()));
            if tx.send(Message::MapRendered { seq, result }).is_err() {
                // 渲染完成时界面已退出，接收通道关闭属于预期情况。
            }
            repaint.request_repaint();
        });
    }

    /// 处理渲染结果；过期序号的结果直接丢弃，只更新最新一次请求。
    pub(crate) fn apply_map_render(
        &mut self,
        ctx: &egui::Context,
        seq: u64,
        result: Result<MapImage, String>,
    ) {
        if seq != self.map_seq {
            return;
        }
        self.map_rendering = false;
        match result {
            Ok(image) => {
                let color = egui::ColorImage::from_rgba_unmultiplied(
                    [image.width, image.height],
                    &image.rgba,
                );
                self.map_texture =
                    Some(ctx.load_texture("worldmap", color, egui::TextureOptions::NEAREST));
                self.map_tex_blocks = image.width as u32;
                // 新纹理已覆盖到提交时的中心：扣减已提交平移，用户仍未提交的
                // 拖拽增量继续以平移显示，画面无缝衔接。
                self.map_drag_offset -= self.map_offset_base;
                self.map_offset_base = egui::Vec2::ZERO;
            }
            Err(error) => {
                logging::error("worldmap", &error);
                self.map_error = Some(tf("map.render_failed", &[("error", error.as_str())]));
            }
        }
        if self.map_pending {
            self.map_render(ctx);
        }
    }
}
