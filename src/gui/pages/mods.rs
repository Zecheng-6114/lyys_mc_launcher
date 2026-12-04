use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui;

use mc_launcher_core::loader::LoaderKind;

use crate::core::config;
use crate::core::i18n::{t, tf};
use crate::core::instance::{self, InstanceLayout};
use crate::core::logging;
use crate::core::modpack::{self, InstallOptions, PackProgress};
use crate::core::modrinth::{self, ModSearchHit, ModSearchRequest, ProjectType};
use crate::gui::app::{App, InstalledInstance, MOD_MANIFEST_FILE, Message, ModAction, ModRecord};
use crate::gui::components::buttons::{ModResultArgs, mod_result};

impl App {
    pub(crate) fn mods_page(&mut self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new(t("content.powered_by")).weak());
        let can_switch_type = self.mod_installing.is_none();
        egui::Grid::new("content_filters")
            .num_columns(2)
            .spacing([10.0, 8.0])
            .show(ui, |ui| {
                self.mods_type_row(ui, can_switch_type);
                self.mods_query_row(ui);
                self.mods_version_row(ui);
            });
        self.mods_status_lines(ui);
        let game_dir = self.game_dir();
        let target_dir = self.content_dir(self.mod_kind);
        if self.mod_kind == ProjectType::Modpack {
            self.modpack_form(ui);
        } else {
            self.mods_content_area(ui, &game_dir, &target_dir);
        }
        if self.mod_results.is_empty() {
            self.mods_empty_hint(ui);
        } else {
            self.mods_results_area(ui, &target_dir);
        }
    }

    /// 内容类型切换行；切换后清空结果与已安装缓存，避免旧类型的状态混入新类型。
    fn mods_type_row(&mut self, ui: &mut egui::Ui, can_switch_type: bool) {
        ui.label(t("content.type"));
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(can_switch_type, |ui| {
                for kind in [
                    ProjectType::Mod,
                    ProjectType::ResourcePack,
                    ProjectType::ShaderPack,
                    ProjectType::DataPack,
                    ProjectType::Modpack,
                ] {
                    if ui
                        .selectable_value(&mut self.mod_kind, kind, content_label(kind))
                        .changed()
                    {
                        logging::info(&format!("content: switched type to {}", kind.facet()));
                        self.mod_page = 1;
                        self.mod_results.clear();
                        self.mod_total = 0;
                        self.mod_updates.clear();
                        self.installed_mods.clear();
                        self.installed_mods_dir = String::new();
                        self.installed_kind = None;
                    }
                }
            });
        });
        ui.end_row();
    }

    /// 关键词搜索行：回车与按钮共用同一提交条件。
    fn mods_query_row(&mut self, ui: &mut egui::Ui) {
        ui.label(t("content.query"));
        ui.horizontal(|ui| {
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.mod_query)
                    .id_salt("mod_query")
                    .hint_text(t("content.query_hint"))
                    .desired_width(220.0),
            );
            let submitted =
                response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if ui
                .add_enabled(!self.mod_searching, egui::Button::new(t("common.search")))
                .clicked()
                || submitted
            {
                self.start_mod_search(ui.ctx());
            }
            if self.mod_searching {
                ui.add(egui::widgets::Spinner::new().size(14.0));
            }
        });
        ui.end_row();
    }

    /// 版本与上下文筛选行：加载器、数据包世界、来源实例按当前类型条件显示。
    fn mods_version_row(&mut self, ui: &mut egui::Ui) {
        ui.label(t("content.minecraft"));
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.mod_minecraft_version)
                    .id_salt("mod_minecraft_version")
                    .hint_text(t("common.any_lower"))
                    .desired_width(100.0),
            );
            if self.mod_kind == ProjectType::Mod || self.mod_kind == ProjectType::Modpack {
                self.mods_loader_combo(ui);
            }
            if self.mod_kind == ProjectType::DataPack {
                self.mods_datapack_world_combo(ui);
            }
            if !self.installed.is_empty() && self.mod_kind != ProjectType::Modpack {
                self.mods_instance_combo(ui);
            }
        });
        ui.end_row();
    }

    fn mods_loader_combo(&mut self, ui: &mut egui::Ui) {
        ui.label(t("install.loader"));
        let previous_loader = self.mod_loader;
        egui::ComboBox::from_id_salt("mod_loader")
            .width(110.0)
            .selected_text(self.mod_loader.map(loader_label).unwrap_or(t("common.any")))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.mod_loader, None, t("common.any"));
                for kind in [
                    LoaderKind::Fabric,
                    LoaderKind::Quilt,
                    LoaderKind::Forge,
                    LoaderKind::NeoForge,
                ] {
                    ui.selectable_value(&mut self.mod_loader, Some(kind), loader_label(kind));
                }
            });
        if self.mod_loader != previous_loader {
            logging::info(&format!(
                "content: selected loader {}",
                self.mod_loader.map(loader_label).unwrap_or("any")
            ));
        }
    }

    fn mods_datapack_world_combo(&mut self, ui: &mut egui::Ui) {
        ui.label(t("content.world"));
        let selected = if self.mod_datapack_world.is_empty() {
            t("common.pick").to_owned()
        } else {
            self.mod_datapack_world.clone()
        };
        let previous_world = self.mod_datapack_world.clone();
        egui::ComboBox::from_id_salt("datapack_world")
            .width(160.0)
            .selected_text(selected)
            .show_ui(ui, |ui| {
                if self.datapack_worlds.is_empty() {
                    ui.label(t("content.world_none"));
                }
                for world in &self.datapack_worlds {
                    ui.selectable_value(&mut self.mod_datapack_world, world.clone(), world);
                }
            });
        if self.mod_datapack_world != previous_world {
            logging::info(&format!(
                "content: selected datapack world {}",
                self.mod_datapack_world
            ));
        }
    }

    /// 来源实例下拉：选中后同步版本与加载器筛选条件。
    fn mods_instance_combo(&mut self, ui: &mut egui::Ui) {
        ui.label(t("content.from_instance"));
        let mut picked: Option<(String, Option<String>, Option<&'static str>)> = None;
        egui::ComboBox::from_id_salt("mod_instance")
            .width(220.0)
            .selected_text(self.mod_instance_id.as_deref().unwrap_or(t("common.pick")))
            .show_ui(ui, |ui| {
                for instance in &self.installed {
                    let label = instance_option_label(instance);
                    if ui
                        .selectable_label(
                            self.mod_instance_id.as_deref() == Some(instance.id.as_str()),
                            label,
                        )
                        .clicked()
                    {
                        picked = Some((
                            instance.id.clone(),
                            instance.game_version.clone(),
                            instance.loader,
                        ));
                    }
                }
            });
        // 先记录选中项再写回 self，避免下拉闭包持有 self 借用期间修改字段
        if let Some((id, version, tag)) = picked {
            logging::info(&format!("content: selected source instance {id}"));
            self.mod_instance_id = Some(id);
            if let Some(version) = version {
                self.mod_minecraft_version = version;
            }
            if let Some(tag) = tag {
                self.mod_loader = loader_kind(tag);
            }
        }
    }

    /// 搜索错误、操作提示与下载进度，固定在筛选区下方展示。
    fn mods_status_lines(&self, ui: &mut egui::Ui) {
        if let Some(error) = &self.mod_error {
            ui.label(tf("error.prefix", &[("message", error.as_str())]));
        }
        if let Some(notice) = &self.mod_notice {
            ui.label(notice);
        }
        if let Some(progress) = &self.mod_progress {
            ui.label(egui::RichText::new(progress).weak());
        }
    }

    /// 非整合包内容区：按需刷新世界列表与已安装清单，并展示当前下载目标目录。
    fn mods_content_area(&mut self, ui: &mut egui::Ui, game_dir: &Path, target_dir: &Path) {
        if self.mod_kind == ProjectType::DataPack
            && self.datapack_worlds_dir != game_dir.display().to_string()
        {
            self.scan_worlds(game_dir);
        }
        if self.installed_mods_dir != target_dir.display().to_string()
            || self.installed_kind != Some(self.mod_kind)
        {
            self.load_installed_mods(target_dir, self.mod_kind);
            self.start_update_check(ui.ctx(), target_dir, self.mod_kind);
        }
        let isolated_suffix = if self.mods_isolate() {
            t("content.isolated_suffix")
        } else {
            ""
        };
        let target = target_dir.display().to_string();
        ui.label(
            egui::RichText::new(tf(
                "content.target",
                &[("dir", target.as_str()), ("suffix", isolated_suffix)],
            ))
            .weak()
            .small(),
        );
    }

    fn mods_empty_hint(&self, ui: &mut egui::Ui) {
        if !self.mod_searching && self.mod_error.is_none() {
            ui.label(t("content.search_hint"));
        }
    }

    /// 结果列表区：头部统计、就绪提示、可滚动卡片列表与分页。
    fn mods_results_area(&mut self, ui: &mut egui::Ui, target_dir: &Path) {
        self.mods_results_header(ui);
        let target_ready = self.mods_target_ready();
        let world_ready = self.mods_world_ready();
        let needs_loader = self.mod_kind == ProjectType::Mod;
        let filters_ready = target_ready
            && world_ready
            && !self.mod_minecraft_version.trim().is_empty()
            && (!needs_loader || self.mod_loader.is_some());
        self.mods_readiness_hint(ui, target_ready, world_ready, needs_loader, filters_ready);
        let mut pending: Option<(ModAction, String, Option<String>)> = None;
        // 给底部分页控件留出空间，避免滚动区占满高度把按钮挤出可视区域
        let pager_height = 40.0;
        let list_height = (ui.available_height() - pager_height).max(80.0);
        let kind = self.mod_kind;
        egui::ScrollArea::vertical()
            .id_salt("mod_results")
            .max_height(list_height)
            .show(ui, |ui| {
                for hit in &self.mod_results {
                    if let Some(row) =
                        self.mods_result_row(ui, hit, kind, target_ready, filters_ready)
                    {
                        pending = Some(row);
                    }
                }
            });
        self.mods_apply_pending(pending, target_dir, ui.ctx());
        self.mods_pager(ui);
    }

    fn mods_results_header(&self, ui: &mut egui::Ui) {
        let total = self.mod_total.to_string();
        let shown = self.mod_results.len().to_string();
        ui.horizontal(|ui| {
            ui.label(tf(
                "content.results_showing",
                &[("total", total.as_str()), ("shown", shown.as_str())],
            ));
            if ui.small_button(t("content.reload_icons")).clicked() {
                logging::info("content: reloading cached icons");
                ui.ctx().forget_all_images();
            }
        });
    }

    /// 下载目标是否已确定：整合包总是新建实例，隔离模式的内容需要已选实例。
    fn mods_target_ready(&self) -> bool {
        self.mod_kind == ProjectType::Modpack
            || !self.mods_isolate()
            || self.mods_target_instance().is_some()
    }

    /// 数据包必须先选定目标世界。
    fn mods_world_ready(&self) -> bool {
        self.mod_kind != ProjectType::DataPack || !self.mod_datapack_world.trim().is_empty()
    }

    /// 按缺失的前置条件给出单条提示，优先级：目标目录 > 世界 > 版本/加载器。
    fn mods_readiness_hint(
        &self,
        ui: &mut egui::Ui,
        target_ready: bool,
        world_ready: bool,
        needs_loader: bool,
        filters_ready: bool,
    ) {
        if !target_ready {
            ui.label(
                egui::RichText::new(t("content.need_instance_for_content"))
                    .weak()
                    .small(),
            );
        } else if !world_ready {
            ui.label(egui::RichText::new(t("content.pick_world")).weak().small());
        } else if !filters_ready {
            let hint = if needs_loader {
                t("content.need_version_loader")
            } else {
                t("content.need_version")
            };
            ui.label(egui::RichText::new(hint).weak().small());
        }
    }

    /// 渲染单条结果卡片，返回用户动作及处理所需的键。
    fn mods_result_row(
        &self,
        ui: &mut egui::Ui,
        hit: &ModSearchHit,
        kind: ProjectType,
        target_ready: bool,
        filters_ready: bool,
    ) -> Option<(ModAction, String, Option<String>)> {
        let project_id = if hit.project_id.trim().is_empty() {
            hit.slug.clone()
        } else {
            hit.project_id.clone()
        };
        // 清单键可能是项目 id 或 slug，两种都要匹配才能正确显示已安装状态
        let installed_key = if self.installed_mods.contains_key(&project_id) {
            Some(project_id.clone())
        } else if self.installed_mods.contains_key(&hit.slug) {
            Some(hit.slug.clone())
        } else {
            None
        };
        let installed_version = installed_key
            .as_ref()
            .and_then(|key| self.installed_mods.get(key))
            .map(|record| record.version_number.as_str());
        let update_number = installed_key
            .as_ref()
            .and_then(|key| self.mod_updates.get(key))
            .map(|(_, number)| number.as_str());
        let args = ModResultArgs {
            kind,
            target_ready,
            filters_ready,
            actions_enabled: self.mod_installing.is_none(),
            installing: self.mod_installing.as_deref() == Some(project_id.as_str()),
            installed_version,
            update_number,
        };
        let action = mod_result(ui, hit, &args)?;
        Some((action, project_id, installed_key))
    }

    /// 在列表渲染结束后统一执行动作，避免遍历 `mod_results` 时可变借用 self。
    fn mods_apply_pending(
        &mut self,
        pending: Option<(ModAction, String, Option<String>)>,
        target_dir: &Path,
        ctx: &egui::Context,
    ) {
        let Some((action, project_id, key)) = pending else {
            return;
        };
        match action {
            ModAction::Uninstall => {
                if let Some(key) = key {
                    logging::info(&format!(
                        "content: uninstall requested for {key} (type={})",
                        self.mod_kind.facet()
                    ));
                    self.uninstall_mod(&key, target_dir, self.mod_kind);
                }
            }
            ModAction::Install => {
                let (game_version, loader) = self.mod_install_params();
                logging::info(&format!(
                    "content: install requested for {project_id} (type={}, game_version={}, loader={})",
                    self.mod_kind.facet(),
                    if game_version.is_empty() {
                        "-"
                    } else {
                        game_version.as_str()
                    },
                    loader.as_deref().unwrap_or("-")
                ));
                self.start_mod_install(project_id, game_version, loader, self.mod_kind, ctx);
            }
            ModAction::Reinstall | ModAction::Update => {
                let Some((game_version, loader)) = self.mod_reinstall_params(key.as_deref()) else {
                    return;
                };
                let label = if action == ModAction::Update {
                    "update"
                } else {
                    "reinstall"
                };
                logging::info(&format!(
                    "content: {label} requested for {project_id} (type={}, game_version={}, loader={})",
                    self.mod_kind.facet(),
                    if game_version.is_empty() {
                        "-"
                    } else {
                        game_version.as_str()
                    },
                    loader.as_deref().unwrap_or("-")
                ));
                self.start_mod_install(project_id, game_version, loader, self.mod_kind, ctx);
            }
        }
    }

    /// 新安装按当前筛选条件提交版本与加载器。
    fn mod_install_params(&self) -> (String, Option<String>) {
        let game_version = self.mod_minecraft_version.trim().to_owned();
        let loader = if self.mod_kind == ProjectType::Mod || self.mod_kind == ProjectType::Modpack {
            self.mod_loader.map(|loader| loader_slug(loader).to_owned())
        } else {
            None
        };
        (game_version, loader)
    }

    /// 重装/更新优先采用清单记录的版本与加载器；旧清单缺字段时回退当前筛选条件。
    fn mod_reinstall_params(&self, key: Option<&str>) -> Option<(String, Option<String>)> {
        let record = key.and_then(|key| self.installed_mods.get(key).cloned())?;
        // 旧清单没有记录版本与加载器，回退到当前筛选条件
        let game_version = if record.game_version.trim().is_empty() {
            self.mod_minecraft_version.trim().to_owned()
        } else {
            record.game_version.clone()
        };
        let loader = if self.mod_kind == ProjectType::Mod {
            let loader = if record.loader.trim().is_empty() {
                self.mod_loader
                    .map(|kind| loader_slug(kind).to_owned())
                    .unwrap_or_default()
            } else {
                record.loader.clone()
            };
            Some(loader)
        } else {
            None
        };
        Some((game_version, loader))
    }

    fn mods_pager(&mut self, ui: &mut egui::Ui) {
        let page_size = u64::from(modrinth::PAGE_SIZE);
        let total_pages = self.mod_total.div_ceil(page_size).max(1) as u32;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    self.mod_page > 1 && !self.mod_searching,
                    egui::Button::new(t("common.previous")),
                )
                .clicked()
            {
                self.goto_mod_page(self.mod_page - 1, ui.ctx());
            }
            let page = self.mod_page.to_string();
            let pages = total_pages.to_string();
            ui.label(tf(
                "content.page",
                &[("page", page.as_str()), ("pages", pages.as_str())],
            ));
            if ui
                .add_enabled(
                    self.mod_page < total_pages && !self.mod_searching,
                    egui::Button::new(t("common.next")),
                )
                .clicked()
            {
                self.goto_mod_page(self.mod_page + 1, ui.ctx());
            }
        });
    }

    /// The instance whose mods directory should receive downloads when isolation is on.
    pub(crate) fn mods_target_instance(&self) -> Option<&str> {
        self.mod_instance_id.as_deref().or_else(|| {
            let launch = self.launch_version.trim();
            (!launch.is_empty()).then_some(launch)
        })
    }

    /// Isolation that applies to the current mods target.
    pub(crate) fn mods_isolate(&self) -> bool {
        self.mods_target_instance()
            .map_or(self.isolate, |instance| self.effective_isolate(instance))
    }

    /// Game directory: `versions/<instance>` when version isolation is on.
    pub(crate) fn game_dir(&self) -> PathBuf {
        if let Some(key) = self.mods_target_instance() {
            if let Some(dir) = self.instance_game_dir(key) {
                return dir;
            }
        }
        self.minecraft_dir()
    }

    /// Directory that receives downloads of `kind`.
    pub(crate) fn content_dir(&self, kind: ProjectType) -> PathBuf {
        match kind {
            ProjectType::Mod => self.game_dir().join("mods"),
            ProjectType::ResourcePack => self.game_dir().join("resourcepacks"),
            ProjectType::ShaderPack => self.game_dir().join("shaderpacks"),
            ProjectType::DataPack => self
                .game_dir()
                .join("saves")
                .join(self.mod_datapack_world.trim())
                .join("datapacks"),
            ProjectType::Modpack => self.game_dir(),
        }
    }

    /// Scan `saves/` for worlds that can receive data packs.
    pub(crate) fn scan_worlds(&mut self, game_dir: &Path) {
        self.datapack_worlds_dir = game_dir.display().to_string();
        let mut worlds = list_worlds(&game_dir.join("saves"));
        worlds.sort();
        self.datapack_worlds = worlds;
        if !self
            .datapack_worlds
            .iter()
            .any(|world| world == &self.mod_datapack_world)
        {
            self.mod_datapack_world = self.datapack_worlds.first().cloned().unwrap_or_default();
        }
    }

    pub(crate) fn manifest_file(kind: ProjectType) -> &'static str {
        match kind {
            ProjectType::Mod => MOD_MANIFEST_FILE,
            _ => ".lyys_content.json",
        }
    }

    /// Read the manifest for `dir`, dropping entries whose file is gone.
    pub(crate) fn load_installed_mods(&mut self, dir: &Path, kind: ProjectType) {
        self.installed_mods_dir = dir.display().to_string();
        self.installed_kind = Some(kind);
        self.installed_mods.clear();
        self.mod_updates.clear();
        let path = dir.join(Self::manifest_file(kind));
        let Some(text) = read_manifest(&path) else {
            return;
        };
        self.parse_manifest(&text, dir, &path, kind);
        logging::info(&format!(
            "content: loaded {} installed {} from {}",
            self.installed_mods.len(),
            kind.facet(),
            dir.display()
        ));
    }

    /// 解析清单文本：先按新格式读取，失败后对 Mod 清单尝试兼容旧格式。
    fn parse_manifest(&mut self, text: &str, dir: &Path, path: &Path, kind: ProjectType) {
        match serde_json::from_str::<HashMap<String, ModRecord>>(text) {
            Ok(manifest) => {
                self.installed_mods.extend(
                    manifest
                        .into_iter()
                        .filter(|(_, record)| dir.join(&record.filename).is_file()),
                );
            }
            // 非 Mod 清单只会以新格式写出，解析失败说明文件已损坏
            Err(error) if kind != ProjectType::Mod => {
                logging::error("content", &format!("{}: {error}", path.display()));
            }
            Err(_) => self.import_legacy_manifest(text, dir, path),
        }
    }

    /// 旧清单只记录了 slug -> 文件名，读进来至少还能显示为已安装。
    fn import_legacy_manifest(&mut self, text: &str, dir: &Path, path: &Path) {
        let Ok(legacy) = serde_json::from_str::<HashMap<String, String>>(text) else {
            // 两种格式都解析失败说明清单损坏，记录下来便于排查
            logging::error(
                "content",
                &format!("failed to parse manifest: {}", path.display()),
            );
            return;
        };
        for (key, filename) in legacy {
            if dir.join(&filename).is_file() {
                self.installed_mods.insert(
                    key,
                    ModRecord {
                        filename,
                        ..Default::default()
                    },
                );
            }
        }
    }

    /// Ask Modrinth whether any installed project has a newer compatible version.
    pub(crate) fn start_update_check(
        &mut self,
        ctx: &egui::Context,
        dir: &Path,
        kind: ProjectType,
    ) {
        self.mod_updates.clear();
        let jobs = self.update_check_jobs(kind);
        if jobs.is_empty() {
            return;
        }
        let dir = dir.to_path_buf();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.handle.spawn(async move {
            let mut updates = HashMap::new();
            for (key, current, game_version, loader) in jobs {
                if let Some(update) =
                    latest_update_for(&key, &current, &game_version, &loader, kind).await
                {
                    updates.insert(key, update);
                }
            }
            if tx.send(Message::ModUpdates { dir, updates }).is_err() {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            ctx.request_repaint();
        });
    }

    /// 筛出需要检查更新的已安装项目，只保留版本与加载器信息齐全的记录。
    fn update_check_jobs(&self, kind: ProjectType) -> Vec<(String, String, String, String)> {
        let needs_loader = kind == ProjectType::Mod;
        self.installed_mods
            .iter()
            .filter(|(_, record)| {
                !record.version_id.is_empty()
                    && !record.game_version.trim().is_empty()
                    && (!needs_loader || !record.loader.trim().is_empty())
            })
            .map(|(key, record)| {
                (
                    key.clone(),
                    record.version_id.clone(),
                    record.game_version.clone(),
                    record.loader.clone(),
                )
            })
            .collect()
    }

    pub(crate) fn uninstall_mod(&mut self, key: &str, dir: &Path, kind: ProjectType) {
        if self.mod_installing.is_some() {
            return;
        }
        self.mod_error = None;
        self.mod_notice = None;
        let Some(record) = self.installed_mods.remove(key) else {
            return;
        };
        self.mod_updates.remove(key);
        let mut removed = 0usize;
        match std::fs::remove_file(dir.join(&record.filename)) {
            Ok(()) => removed += 1,
            Err(error) => {
                logging::error("content", &error.to_string());
                self.mod_error = Some(tf(
                    "error.content_remove",
                    &[
                        ("name", record.filename.as_str()),
                        ("error", error.to_string().as_str()),
                    ],
                ))
            }
        }
        removed += self.remove_unused_dependencies(&record.dependencies, dir);
        self.save_installed_mods(dir, kind);
        if self.mod_error.is_none() {
            let removed = removed.to_string();
            self.mod_notice = Some(tf(
                "content.uninstalled",
                &[
                    ("name", record.filename.as_str()),
                    ("count", removed.as_str()),
                ],
            ));
        }
    }

    /// Remove auto-installed dependencies that are no longer required by another mod.
    pub(crate) fn remove_unused_dependencies(
        &mut self,
        dependencies: &[String],
        dir: &Path,
    ) -> usize {
        let mut removed = 0usize;
        for key in dependencies {
            let Some(record) = self.installed_mods.get(key).cloned() else {
                continue;
            };
            // 手动安装的前置保留
            if !record.auto || self.dependency_in_use(key) {
                continue;
            }
            self.installed_mods.remove(key);
            self.mod_updates.remove(key);
            // 删除失败的前置文件仍在目录里，记录下来便于排查残留
            if let Err(error) = std::fs::remove_file(dir.join(&record.filename)) {
                logging::error("content", &error.to_string());
            } else {
                removed += 1;
            }
            removed += self.remove_unused_dependencies(&record.dependencies, dir);
        }
        removed
    }

    pub(crate) fn dependency_in_use(&self, key: &str) -> bool {
        self.installed_mods.values().any(|record| {
            record
                .dependencies
                .iter()
                .any(|dependency| dependency == key)
        })
    }

    pub(crate) fn save_installed_mods(&mut self, dir: &Path, kind: ProjectType) {
        match serde_json::to_string_pretty(&self.installed_mods) {
            Ok(text) => {
                if let Err(error) = std::fs::write(dir.join(Self::manifest_file(kind)), text) {
                    let error = error.to_string();
                    self.log
                        .push(tf("error.manifest_write", &[("error", error.as_str())]));
                }
            }
            Err(error) => {
                let error = error.to_string();
                self.log
                    .push(tf("error.manifest_encode", &[("error", error.as_str())]));
            }
        }
    }

    /// 计算「安装为新实例」的目标：按名称生成唯一实例 id，
    /// 仅 Instance 布局会给出独立游戏目录。返回 (game_dir, (id, 显示名, 布局))。
    fn new_instance_target(
        &self,
        base_dir: &Path,
        name: &str,
    ) -> (Option<PathBuf>, (String, String, InstanceLayout)) {
        let layout = self.config.active_layout();
        let instance_id = instance::unique_id(base_dir, name);
        let game_dir = (layout == InstanceLayout::Instance).then(|| {
            base_dir
                .join("instances")
                .join(&instance_id)
                .join(instance::DEFAULT_GAME_DIR)
        });
        (game_dir, (instance_id, name.to_owned(), layout))
    }

    pub(crate) fn start_modpack_install(&mut self, ctx: &egui::Context) {
        if self.modpack_installing || self.mod_installing.is_some() {
            return;
        }
        let path = PathBuf::from(self.modpack_file.trim());
        if !path.is_file() {
            logging::error(
                "modpack",
                &format!("modpack file not found: {}", path.display()),
            );
            self.modpack_error = Some(t("modpack.error.file_not_found").to_owned());
            return;
        }
        self.modpack_installing = true;
        self.modpack_notice = None;
        self.modpack_error = None;
        self.modpack_progress = Some(t("modpack.installing").to_owned());
        let dir = self.minecraft_dir();
        let java = if self.java_path.trim().is_empty() {
            PathBuf::from("java")
        } else {
            PathBuf::from(self.java_path.trim())
        };
        let with_optional = self.modpack_with_optional;
        let mirror = self.config.download_mirror.trim().to_owned();
        let name = path
            .file_stem()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| "modpack".to_owned());
        let (game_dir, instance_target) = self.new_instance_target(&dir, &name);
        logging::info(&format!(
            "modpack: submitting install of {} as {} (dir={}, with_optional={with_optional})",
            path.display(),
            instance_target.0,
            dir.display()
        ));
        let tx = self.tx.clone();
        let progress_tx = tx.clone();
        let progress_ctx = ctx.clone();
        let done_ctx = ctx.clone();
        let done_dir = dir.clone();
        self.handle.spawn(async move {
            let options = InstallOptions {
                minecraft_dir: &dir,
                java: &java,
                mirror: &mirror,
                with_optional,
                game_dir: game_dir.as_deref(),
            };
            let reporter = Arc::new(move |progress: PackProgress| {
                if progress_tx
                    .send(Message::ModpackProgress(progress.describe()))
                    .is_err()
                {
                    // 进度回调路径不记日志；界面已退出时忽略发送失败。
                }
                progress_ctx.request_repaint();
            });
            let result = modpack::install_file(&path, &options, reporter)
                .await
                .map_err(|error| error.to_string());
            if tx
                .send(Message::ModpackDone {
                    dir: done_dir,
                    result,
                    instance: Some(instance_target),
                })
                .is_err()
            {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            done_ctx.request_repaint();
        });
    }

    pub(crate) fn start_mod_search(&mut self, ctx: &egui::Context) {
        if self.mod_searching {
            return;
        }
        self.mod_page = 1;
        self.mod_results.clear();
        self.mod_total = 0;
        self.mod_notice = None;
        self.request_mod_page(1, ctx);
    }

    /// 请求指定页的结果，返回后整页替换当前列表。
    pub(crate) fn request_mod_page(&mut self, page: u32, ctx: &egui::Context) {
        if self.mod_searching {
            return;
        }
        self.mod_searching = true;
        self.mod_error = None;
        let query = self.mod_query.trim().to_owned();
        let minecraft_version = self.mod_minecraft_version.trim().to_owned();
        let kind = self.mod_kind;
        let loader = if kind == ProjectType::Mod || kind == ProjectType::Modpack {
            self.mod_loader.map(loader_slug)
        } else {
            None
        };
        let offset = (page - 1) * modrinth::PAGE_SIZE;
        logging::info(&format!(
            "content search: type={} query={:?} game_version={} loader={} page={page} offset={offset}",
            kind.facet(),
            query,
            if minecraft_version.is_empty() {
                "-"
            } else {
                minecraft_version.as_str()
            },
            loader.unwrap_or("-")
        ));
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.handle.spawn(async move {
            let game_version =
                (!minecraft_version.is_empty()).then_some(minecraft_version.as_str());
            let result = modrinth::search(ModSearchRequest {
                query: &query,
                project_type: kind,
                game_version,
                loader,
                offset,
            })
            .await
            .map_err(|error| {
                logging::error("modrinth", &error.to_string());
                error.message()
            });
            if let Ok(found) = &result {
                logging::info(&format!(
                    "content search page {page} returned {} of {} result(s)",
                    found.hits.len(),
                    found.total_hits
                ));
            }
            if tx.send(Message::ModSearch { page, result }).is_err() {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            ctx.request_repaint();
        });
    }

    pub(crate) fn goto_mod_page(&mut self, page: u32, ctx: &egui::Context) {
        if page == 0 || page == self.mod_page {
            return;
        }
        logging::info(&format!("content: requested page {page}"));
        self.request_mod_page(page, ctx);
    }

    /// 把当前搜索结果里的图标下载到本地缓存，已缓存的跳过；每张成功后刷新界面。
    pub(crate) fn cache_result_icons(&mut self, ctx: &egui::Context) {
        let urls = self.uncached_icon_urls();
        if urls.is_empty() {
            return;
        }
        let ctx = ctx.clone();
        self.handle.spawn(async move {
            for url in urls {
                match modrinth::cache_icon(&url).await {
                    Ok(()) => ctx.request_repaint(),
                    // 图标缓存失败不影响列表展示，下次进入页面会重试
                    Err(_) => {}
                }
            }
        });
    }

    /// 收集尚未缓存到本地的图标地址，同一地址只保留一次。
    fn uncached_icon_urls(&self) -> Vec<String> {
        let mut urls: Vec<String> = Vec::new();
        for hit in &self.mod_results {
            let Some(url) = &hit.icon_url else {
                continue;
            };
            if modrinth::icon_cache_path(url).is_some_and(|path| path.is_file()) {
                continue;
            }
            if !urls.iter().any(|cached| cached == url) {
                urls.push(url.clone());
            }
        }
        urls
    }

    pub(crate) fn start_mod_install(
        &mut self,
        project: String,
        game_version: String,
        loader: Option<String>,
        kind: ProjectType,
        ctx: &egui::Context,
    ) {
        if !self.check_mod_install_ready(&game_version, loader.as_deref(), kind) {
            return;
        }
        self.mod_installing = Some(project.clone());
        self.mod_progress = Some(t("content.downloading").to_owned());
        self.mod_error = None;
        self.mod_notice = None;
        if kind == ProjectType::Modpack {
            self.start_modpack_online_install(project, game_version, loader, ctx);
        } else {
            self.start_content_install(project, game_version, loader, kind, ctx);
        }
    }

    /// 校验安装前置条件；不满足时写入 `mod_error` 并返回 false。
    fn check_mod_install_ready(
        &mut self,
        game_version: &str,
        loader: Option<&str>,
        kind: ProjectType,
    ) -> bool {
        if game_version.trim().is_empty() {
            self.mod_error = Some(t("content.need_minecraft_version").to_owned());
            return false;
        }
        if kind == ProjectType::Mod && loader.unwrap_or("").trim().is_empty() {
            self.mod_error = Some(t("content.need_loader").to_owned());
            return false;
        }
        if kind == ProjectType::DataPack && self.mod_datapack_world.trim().is_empty() {
            self.mod_error = Some(t("content.need_world").to_owned());
            return false;
        }
        if kind != ProjectType::Modpack
            && self.mods_isolate()
            && self.mods_target_instance().is_none()
        {
            self.mod_error = Some(t("content.need_instance").to_owned());
            return false;
        }
        true
    }

    /// 从 Modrinth 在线安装整合包：先把 mrpack 下载到缓存目录，再按新实例安装。
    fn start_modpack_online_install(
        &mut self,
        project: String,
        game_version: String,
        loader: Option<String>,
        ctx: &egui::Context,
    ) {
        // 与本地安装共用同一套进度展示
        self.modpack_installing = true;
        self.modpack_progress = Some(t("modpack.installing").to_owned());
        self.modpack_notice = None;
        self.modpack_error = None;
        let minecraft_dir = self.minecraft_dir();
        let java = self
            .effective_java("")
            .or_else(|| {
                self.java_versions
                    .first()
                    .map(|runtime| runtime.executable.clone())
            })
            .unwrap_or_else(|| PathBuf::from("java"));
        let loader = loader.unwrap_or_default();
        let (game_dir, instance_target) = self.new_instance_target(&minecraft_dir, &project);
        let tx = self.tx.clone();
        let progress_tx = self.tx.clone();
        let ctx = ctx.clone();
        let progress_ctx = ctx.clone();
        let archive_tx = self.tx.clone();
        let archive_ctx = ctx.clone();
        let done_dir = minecraft_dir.clone();
        let mirror = self.config.download_mirror.trim().to_owned();
        self.handle.spawn(async move {
            // 在线安装同样用真实进度回调，而不是空回调
            let reporter = Arc::new(move |progress: PackProgress| {
                if progress_tx
                    .send(Message::ModpackProgress(progress.describe()))
                    .is_err()
                {
                    // 进度回调路径不记日志；界面已退出时忽略发送失败。
                }
                progress_ctx.request_repaint();
            });
            let result = install_modpack_from_modrinth(
                &project,
                game_version.trim(),
                &loader,
                &minecraft_dir,
                &java,
                &mirror,
                game_dir.as_deref(),
                &mut move |progress: modrinth::ContentProgress| {
                    if archive_tx
                        .send(Message::ModpackProgress(progress.describe()))
                        .is_err()
                    {
                        // 进度回调路径不记日志；界面已退出时忽略发送失败。
                    }
                    archive_ctx.request_repaint();
                },
                reporter,
            )
            .await;
            if tx
                .send(Message::ModpackDone {
                    dir: done_dir,
                    result: result.map_err(|error| error.to_string()),
                    instance: Some(instance_target),
                })
                .is_err()
            {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            ctx.request_repaint();
        });
    }

    /// 下载单个内容（Mod/资源包/光影包/数据包）到当前目标目录。
    fn start_content_install(
        &mut self,
        project: String,
        game_version: String,
        loader: Option<String>,
        kind: ProjectType,
        ctx: &egui::Context,
    ) {
        let target = self.content_dir(kind);
        let loader = loader.unwrap_or_default();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.handle.spawn(async move {
            let result = match kind {
                ProjectType::Mod => {
                    modrinth::install_with_dependencies(
                        &project,
                        game_version.trim(),
                        &loader,
                        &target,
                        &mut |progress: modrinth::ContentProgress| {
                            if tx.send(Message::ModProgress(progress.describe())).is_err() {
                                // 进度回调路径不记日志；界面已退出时忽略发送失败。
                            }
                            ctx.request_repaint();
                        },
                    )
                    .await
                }
                _ => {
                    modrinth::install_content(
                        &project,
                        game_version.trim(),
                        &target,
                        &mut |progress: modrinth::ContentProgress| {
                            if tx.send(Message::ModProgress(progress.describe())).is_err() {
                                // 进度回调路径不记日志；界面已退出时忽略发送失败。
                            }
                            ctx.request_repaint();
                        },
                    )
                    .await
                }
            }
            .map_err(|error| {
                logging::error("content", &error.to_string());
                error.message()
            });
            if tx
                .send(Message::ModInstalled {
                    dir: target,
                    game_version,
                    loader,
                    kind,
                    result,
                })
                .is_err()
            {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            ctx.request_repaint();
        });
    }
}

/// 查询单个项目的最新可用版本；版本未变化或没有更新时返回 None。
async fn latest_update_for(
    key: &str,
    current: &str,
    game_version: &str,
    loader: &str,
    kind: ProjectType,
) -> Option<(String, String)> {
    let loader = (kind == ProjectType::Mod).then_some(loader);
    match modrinth::latest_version(key, game_version, loader).await {
        Ok(Some((version_id, number))) => {
            if version_id != current {
                Some((version_id, number))
            } else {
                None
            }
        }
        Ok(None) => None,
        // 单个模组查询失败不影响其余模组的检查，记录后继续
        Err(error) => {
            logging::error("content", &error.to_string());
            None
        }
    }
}

/// 来源实例下拉的显示文案；独立实例附带实际版本 id 以便区分同名实例。
fn instance_option_label(instance: &InstalledInstance) -> String {
    let name = if instance.managed {
        format!("{}  ({})", instance.selection_label(), instance.version_id)
    } else {
        instance.selection_label()
    };
    match (instance.loader, &instance.game_version) {
        (Some(tag), Some(version)) => format!("{name}  · {tag} {version}"),
        (Some(tag), None) => format!("{name}  · {tag}"),
        (None, Some(version)) => format!("{name}  · {version}"),
        (None, None) => name,
    }
}

/// 读取清单文本；清单缺失属于首次使用的正常情况，不视为错误。
fn read_manifest(path: &Path) -> Option<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        // 首次使用时清单不存在属于正常情况，其余 IO 失败需要记录
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            logging::error("content", &error.to_string());
            None
        }
    }
}

/// 列出 `saves/` 下含 `level.dat` 的世界目录名。
fn list_worlds(saves_dir: &Path) -> Vec<String> {
    let entries = match std::fs::read_dir(saves_dir) {
        Ok(entries) => entries,
        // 实例没玩过游戏时不存在 saves 目录，属于正常情况；其余失败值得记录
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            logging::error("content", &error.to_string());
            return Vec::new();
        }
    };
    entries.filter_map(world_name_from_entry).collect()
}

/// 从单个目录项取出世界名；读取失败记录下来后跳过，非世界目录返回 None。
fn world_name_from_entry(entry: std::io::Result<std::fs::DirEntry>) -> Option<String> {
    let entry = match entry {
        Ok(entry) => entry,
        Err(error) => {
            logging::error("content", &error.to_string());
            return None;
        }
    };
    let path = entry.path();
    if !path.is_dir() || !path.join("level.dat").is_file() {
        return None;
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
}

/// Download a modpack from Modrinth and install it as a new instance.
async fn install_modpack_from_modrinth(
    project: &str,
    game_version: &str,
    loader: &str,
    minecraft_dir: &Path,
    java: &Path,
    mirror: &str,
    game_dir: Option<&Path>,
    archive_progress: &mut (dyn FnMut(modrinth::ContentProgress) + Send),
    reporter: Arc<dyn Fn(PackProgress) + Send + Sync>,
) -> Result<modpack::InstallReport, String> {
    let cache = match config::cache_dir() {
        Ok(dir) => dir.join("modpacks"),
        Err(error) => {
            logging::error("config", &format!("cannot resolve cache dir: {error}"));
            std::env::temp_dir().join("lyys-modpacks")
        }
    };
    let archive = cache.join(format!("{}.mrpack", safe_file_name(project)));
    let loader = (!loader.trim().is_empty()).then_some(loader);
    modrinth::download_primary_file(project, game_version, loader, &archive, archive_progress)
        .await
        .map_err(|error| error.to_string())?;
    let options = InstallOptions {
        minecraft_dir,
        java,
        mirror,
        with_optional: false,
        game_dir,
    };
    let result = modpack::install_file(&archive, &options, reporter).await;
    // 临时包清理失败会残留缓存文件，记录下来便于排查
    if let Err(error) = std::fs::remove_file(&archive) {
        logging::error("modpack", &error.to_string());
    }
    result.map_err(|error| error.to_string())
}

fn safe_file_name(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn content_label(kind: ProjectType) -> &'static str {
    match kind {
        ProjectType::Mod => t("content.type.mods"),
        ProjectType::ResourcePack => t("content.type.resourcepacks"),
        ProjectType::ShaderPack => t("content.type.shaders"),
        ProjectType::DataPack => t("content.type.datapacks"),
        ProjectType::Modpack => t("content.type.modpacks"),
    }
}

fn loader_label(kind: LoaderKind) -> &'static str {
    match kind {
        LoaderKind::Fabric => "Fabric",
        LoaderKind::Quilt => "Quilt",
        LoaderKind::Forge => "Forge",
        LoaderKind::NeoForge => "NeoForge",
    }
}

fn loader_slug(kind: LoaderKind) -> &'static str {
    match kind {
        LoaderKind::Fabric => "fabric",
        LoaderKind::Quilt => "quilt",
        LoaderKind::Forge => "forge",
        LoaderKind::NeoForge => "neoforge",
    }
}

fn loader_kind(tag: &str) -> Option<LoaderKind> {
    match tag {
        "Fabric" => Some(LoaderKind::Fabric),
        "Quilt" => Some(LoaderKind::Quilt),
        "Forge" => Some(LoaderKind::Forge),
        "NeoForge" => Some(LoaderKind::NeoForge),
        _ => None,
    }
}
