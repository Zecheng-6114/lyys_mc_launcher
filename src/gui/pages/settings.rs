use std::path::Path;

use eframe::egui;

use crate::core::config::{self, InstanceConfig};
use crate::core::i18n::{self, Language, t, tf};
use crate::core::instance;
use crate::core::instance::InstanceLayout;
use crate::core::logging;
#[cfg(feature = "self-update")]
use crate::gui::app::UpdateState;
use crate::gui::app::{App, DirPickTarget};

/// 自更新区块中按钮触发的动作，先收集再执行以避免借用冲突。
#[cfg(feature = "self-update")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum UpdateAction {
    Check,
    Apply,
    Restart,
}

/// 目录区块渲染期间收集的操作意图，渲染结束后统一提交。
/// 渲染循环对 self.config.minecraft_dirs 持有可变借用，
/// 若中途直接调用 use_dir / remove_dir 等方法会与借用冲突，因此先收集后操作。
#[derive(Default)]
struct DirPendingEdits {
    activate: Option<usize>,
    remove: Option<usize>,
    browse: Option<usize>,
    browse_new: bool,
    add: Option<(String, InstanceLayout)>,
    layout_changed: bool,
}

impl App {
    pub(crate) fn settings_page(&mut self, ui: &mut egui::Ui) {
        let path = match config::path() {
            Ok(path) => path.display().to_string(),
            // 每帧渲染路径不重复记录；路径不可用时界面显示占位文案。
            Err(_) => t("common.unavailable").to_owned(),
        };
        ui.label(
            egui::RichText::new(tf("settings.stored_in", &[("path", path.as_str())]))
                .weak()
                .small(),
        );
        egui::ScrollArea::vertical()
            .id_salt("settings")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.settings_language_row(ui);
                ui.add_space(10.0);
                self.settings_global_group(ui);
                ui.add_space(10.0);
                self.settings_dirs_group(ui);
                ui.add_space(10.0);
                self.settings_instances_group(ui);
                #[cfg(feature = "self-update")]
                {
                    ui.add_space(10.0);
                    self.settings_update_group(ui);
                }
                ui.add_space(10.0);
                if ui.button(t("settings.save")).clicked() {
                    logging::info(&format!(
                        "settings: saving configuration (memory={} MB, mirror={}, dir={})",
                        self.memory_mb,
                        self.config.download_mirror.trim(),
                        self.minecraft_dir().display()
                    ));
                    self.save_config();
                }
                if let Some(status) = &self.config_status {
                    ui.label(egui::RichText::new(status).weak().small());
                }
            });
    }

    /// 语言选择行；切换后立即写回配置。
    fn settings_language_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(t("settings.language"));
            let mut language = i18n::current();
            egui::ComboBox::from_id_salt("settings_language")
                .selected_text(language.label())
                .show_ui(ui, |ui| {
                    for choice in Language::ALL {
                        ui.selectable_value(&mut language, choice, choice.label());
                    }
                });
            if language != i18n::current() {
                i18n::set_language(language);
                logging::info(&format!(
                    "settings: language changed to {}",
                    language.code()
                ));
                self.save_config();
            }
        });
    }

    /// 全局 Java、内存与版本隔离设置。
    fn settings_global_group(&mut self, ui: &mut egui::Ui) {
        ui.group(|ui| {
            ui.label(egui::RichText::new(t("settings.global")).strong());
            self.java_scan_row(ui);
            self.java_runtime_radios(ui);
            // 开关类改动和目录操作一样立即保存，文本输入交给“保存配置”
            let isolate_changed = ui
                .checkbox(&mut self.isolate, t("settings.isolate"))
                .changed();
            if isolate_changed {
                logging::info(&format!(
                    "settings: version isolation toggled to {}",
                    self.isolate
                ));
                self.save_config();
            }
            self.memory_row(ui);
            self.download_mirror_row(ui);
        });
    }

    /// Java 本机扫描入口与扫描状态。
    fn java_scan_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(t("settings.java.installed"));
            if ui
                .add_enabled(!self.java_scanning, egui::Button::new(t("common.scan")))
                .clicked()
            {
                logging::info("settings: java scan requested");
                self.scan_java(ui.ctx().clone());
            }
            if self.java_scanning {
                ui.spinner();
            }
        });
    }

    /// Java 运行时单选列表；空路径表示自动匹配。
    fn java_runtime_radios(&mut self, ui: &mut egui::Ui) {
        let selected = self.java_path.trim().to_owned();
        let mut chosen: Option<String> = None;
        if ui
            .radio(selected.is_empty(), t("settings.java.auto"))
            .clicked()
        {
            chosen = Some(String::new());
        }
        for runtime in &self.java_versions {
            let path = runtime.executable.display().to_string();
            let label = format!("Java {}  {}", runtime.version, path);
            if ui.radio(selected == path, label).clicked() {
                chosen = Some(path);
            }
        }
        if let Some(path) = chosen {
            self.java_path = path;
            logging::info(&format!(
                "settings: java runtime selected: {}",
                if self.java_path.trim().is_empty() {
                    "auto"
                } else {
                    self.java_path.as_str()
                }
            ));
            self.persist_java();
        }
    }

    /// 全局内存分配调整。
    fn memory_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(t("settings.memory"));
            let response = ui.add(
                egui::DragValue::new(&mut self.memory_mb)
                    .range(0..=config::MAX_MEMORY_MB)
                    .speed(64)
                    .suffix(" MB"),
            );
            let changed = response.changed();
            // 内存分配立即应用到内存中的配置，未点“保存配置”前也能按新值启动
            if changed {
                self.config.memory_mb = self.memory_mb;
            }
            if response.drag_stopped() {
                logging::info(&format!("settings: memory set to {} MB", self.memory_mb));
            }
            if self.memory_mb == 0 {
                ui.label(
                    egui::RichText::new(t("settings.memory_auto"))
                        .weak()
                        .small(),
                );
            }
        });
    }

    /// 下载镜像输入与提示。
    fn download_mirror_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(t("settings.download_mirror"));
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.config.download_mirror)
                    .id_salt("settings_download_mirror")
                    .hint_text("https://bmclapi2.bangbang93.com")
                    .desired_width(320.0),
            );
            if response.lost_focus() {
                logging::info(&format!(
                    "settings: download mirror set to {}",
                    self.config.download_mirror.trim()
                ));
            }
        });
        ui.label(
            egui::RichText::new(t("settings.download_mirror_hint"))
                .weak()
                .small(),
        );
    }

    /// Minecraft 目录列表：添加、命名、切换与移除。
    fn settings_dirs_group(&mut self, ui: &mut egui::Ui) {
        let active_index = self.config.active_index();
        let count = self.config.minecraft_dirs.len();
        let picking = self.dir_picking;
        let mut edits = DirPendingEdits::default();
        ui.group(|ui| {
            ui.label(egui::RichText::new(t("settings.minecraft_dirs")).strong());
            ui.label(
                egui::RichText::new(t("settings.minecraft_dirs_hint"))
                    .weak()
                    .small(),
            );
            if count == 0 {
                ui.label(egui::RichText::new(t("settings.dir_empty")).weak().small());
            }
            // 选择框打开期间锁住列表，避免结果回来时对不上号
            ui.add_enabled_ui(!picking, |ui| {
                self.render_existing_dirs(ui, active_index, count, &mut edits);
                self.render_new_dir_input(ui, &mut edits);
            });
        });
        self.apply_dir_edits(ui.ctx(), active_index, edits);
    }

    /// 渲染已有目录列表：活动标记、名称、路径、目录结构与移除。
    fn render_existing_dirs(
        &mut self,
        ui: &mut egui::Ui,
        active_index: Option<usize>,
        count: usize,
        edits: &mut DirPendingEdits,
    ) {
        for (index, dir) in self.config.minecraft_dirs.iter_mut().enumerate() {
            // 用分隔线区分每一项，避免外层分组里再套分组
            if index > 0 {
                ui.separator();
            }
            ui.horizontal_wrapped(|ui| {
                if ui
                    .radio(Some(index) == active_index, t("settings.dir_active"))
                    .clicked()
                {
                    edits.activate = Some(index);
                }
                let name_response = ui.add(
                    egui::TextEdit::singleline(&mut dir.name)
                        .id_salt(("dir_name", index))
                        .hint_text(t("settings.dir_name_hint"))
                        .desired_width(110.0),
                );
                if name_response.lost_focus() {
                    logging::info(&format!(
                        "settings: minecraft dir renamed to {:?}",
                        dir.name.trim()
                    ));
                }
                if ui.button(t("settings.browse")).clicked() {
                    edits.browse = Some(index);
                }
                if ui
                    .add_enabled(count > 1, egui::Button::new(t("common.remove")))
                    .clicked()
                {
                    edits.remove = Some(index);
                }
            });
            ui.add(
                egui::TextEdit::singleline(&mut dir.path)
                    .id_salt(("dir_path", index))
                    .hint_text(t("settings.dir_path_hint"))
                    .desired_width(f32::INFINITY),
            );
            ui.horizontal(|ui| {
                ui.label(t("settings.layout"));
                edits.layout_changed |= ui
                    .radio_value(
                        &mut dir.layout,
                        InstanceLayout::Version,
                        t("settings.layout.version"),
                    )
                    .changed();
                edits.layout_changed |= ui
                    .radio_value(
                        &mut dir.layout,
                        InstanceLayout::Instance,
                        t("settings.layout.instance"),
                    )
                    .changed();
            });
        }
    }

    /// 渲染新目录输入区：默认结构、路径输入与添加按钮。
    fn render_new_dir_input(&mut self, ui: &mut egui::Ui, edits: &mut DirPendingEdits) {
        ui.horizontal(|ui| {
            ui.label(t("settings.layout"));
            if ui
                .radio_value(
                    &mut self.new_dir_layout,
                    InstanceLayout::Version,
                    t("settings.layout.version"),
                )
                .changed()
            {
                logging::info(&format!(
                    "settings: new minecraft dir layout set to {:?}",
                    self.new_dir_layout
                ));
            }
            if ui
                .radio_value(
                    &mut self.new_dir_layout,
                    InstanceLayout::Instance,
                    t("settings.layout.instance"),
                )
                .changed()
            {
                logging::info(&format!(
                    "settings: new minecraft dir layout set to {:?}",
                    self.new_dir_layout
                ));
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.new_dir_path)
                    .id_salt("new_minecraft_dir")
                    .hint_text(t("settings.dir_path_hint"))
                    .desired_width(240.0),
            );
            if ui.button(t("settings.browse")).clicked() {
                edits.browse_new = true;
            }
            if ui
                .add_enabled(
                    !self.new_dir_path.trim().is_empty(),
                    egui::Button::new(t("settings.dir_add")),
                )
                .clicked()
            {
                edits.add = Some((self.new_dir_path.trim().to_owned(), self.new_dir_layout));
            }
        });
    }

    /// 提交渲染期间收集的目录操作意图；顺序与原实现一致，
    /// 路径同步必须先于增删，否则活动目录会跟着旧路径走。
    fn apply_dir_edits(
        &mut self,
        ctx: &egui::Context,
        active_index: Option<usize>,
        edits: DirPendingEdits,
    ) {
        let DirPendingEdits {
            activate,
            remove,
            browse,
            browse_new,
            add,
            layout_changed,
        } = edits;
        // 直接编辑当前目录的路径时，让“当前目录”跟着这一行走，
        // 否则路径一改就匹配不上，活动目录会意外跳到第一个
        if activate.is_none() && remove.is_none() && add.is_none() {
            self.sync_active_dir_path(active_index);
        }
        if let Some(index) = browse {
            logging::info(&format!(
                "settings: browsing for minecraft dir at index {index}"
            ));
            self.request_dir_pick(DirPickTarget::Existing(index), ctx);
        }
        if browse_new {
            logging::info("settings: browsing for a new minecraft dir");
            self.request_dir_pick(DirPickTarget::NewDir, ctx);
        }
        if let Some(index) = activate {
            self.activate_dir_path(index);
        }
        if let Some(index) = remove {
            if let Some(path) = self.trimmed_dir_path(index) {
                logging::info(&format!("settings: removing minecraft dir {path}"));
            }
            self.remove_dir(index);
        }
        if let Some((path, layout)) = add {
            logging::info(&format!(
                "settings: adding minecraft dir {path} (layout={layout:?})"
            ));
            self.use_dir_with_layout(&path, layout);
            self.new_dir_path.clear();
        }
        if layout_changed {
            logging::info(&format!(
                "settings: layout changed to {:?}",
                self.config.active_layout()
            ));
            self.save_config();
        }
    }

    /// 未切换或增删目录时，把活动目录的路径同步为当前行的最新值。
    fn sync_active_dir_path(&mut self, active_index: Option<usize>) {
        if let Some(index) = active_index {
            if let Some(path) = self.trimmed_dir_path(index) {
                self.config.active_minecraft_dir = path;
            }
        }
    }

    /// 切换当前目录；路径为空或越界时保持原状。
    fn activate_dir_path(&mut self, index: usize) {
        if let Some(path) = self.trimmed_dir_path(index) {
            logging::info(&format!("settings: switching minecraft dir to {path}"));
            self.use_dir(&path);
        }
    }

    /// 指定索引目录去除首尾空白后的路径；越界或为空返回 None。
    fn trimmed_dir_path(&self, index: usize) -> Option<String> {
        self.config
            .minecraft_dirs
            .get(index)
            .map(|dir| dir.path.trim().to_owned())
            .filter(|path| !path.is_empty())
    }

    /// 当前目录下的实例设置：独立实例写 instance.json，旧实例写 config.json 覆盖。
    fn settings_instances_group(&mut self, ui: &mut egui::Ui) {
        let active_label = self
            .config
            .active_dir()
            .map(|dir| {
                let name = dir.name.trim();
                if name.is_empty() {
                    dir.path.trim().to_owned()
                } else {
                    name.to_owned()
                }
            })
            .unwrap_or_default();
        ui.label(
            egui::RichText::new(tf(
                "settings.instances_for",
                &[("dir", active_label.as_str())],
            ))
            .strong(),
        );
        ui.label(
            egui::RichText::new(t("settings.instances_hint"))
                .weak()
                .small(),
        );
        if self.installed.is_empty() {
            ui.label(
                egui::RichText::new(t("settings.instances_none"))
                    .weak()
                    .small(),
            );
            return;
        }
        self.managed_instances_section(ui);
        self.legacy_instances_section(ui);
    }

    /// 独立实例（managed）设置区：编辑磁盘记录并立即保存。
    fn managed_instances_section(&mut self, ui: &mut egui::Ui) {
        let base = self.minecraft_dir();
        for (id, mut installed) in self.managed_instance_snapshots() {
            if managed_instance_group(ui, &id, &mut installed) {
                self.save_managed_instance(&base, &id, installed);
            }
        }
    }

    /// 循环中要改 self.installed，先收集带磁盘记录的实例快照，
    /// 避免渲染时与列表的可变借用冲突。
    fn managed_instance_snapshots(&self) -> Vec<(String, instance::Instance)> {
        self.installed
            .iter()
            .filter_map(|entry| {
                entry
                    .record
                    .clone()
                    .map(|record| (entry.id.clone(), record))
            })
            .collect()
    }

    /// 写回单个独立实例；写盘失败只提示，不中断其余实例的渲染。
    fn save_managed_instance(&mut self, base: &Path, id: &str, installed: instance::Instance) {
        match instance::save(base, &installed.record) {
            Ok(saved) => {
                if let Some(entry) = self
                    .installed
                    .iter_mut()
                    .find(|entry| entry.id.as_str() == id)
                {
                    entry.name = saved.record.name.trim().to_owned();
                    entry.record = Some(saved);
                }
            }
            Err(error) => {
                logging::error("instance", &error.to_string());
                self.config_status = Some(tf(
                    "error.save_failed",
                    &[("error", error.to_string().as_str())],
                ));
            }
        }
    }

    /// 旧实例覆盖设置区：把单独配置写进当前目录的 instances 映射。
    fn legacy_instances_section(&mut self, ui: &mut egui::Ui) {
        let global_isolate = self.isolate;
        let legacy_ids = self.legacy_instance_ids();
        let Some(dir) = self.config.active_dir_mut() else {
            return;
        };
        let mut changed = false;
        for id in legacy_ids {
            let (toggled, use_global) = legacy_instance_group(ui, dir, &id, global_isolate);
            if toggled {
                logging::info(&format!(
                    "settings: instance {id} use_global set to {use_global}"
                ));
            }
            changed |= apply_legacy_toggle(dir, id, toggled, use_global, global_isolate);
        }
        // 勾选是离散操作，和目录的切换/增删一样立即保存
        if changed {
            self.save_config();
        }
    }

    fn legacy_instance_ids(&self) -> Vec<String> {
        self.installed
            .iter()
            .filter(|entry| !entry.managed)
            .map(|entry| entry.id.clone())
            .collect()
    }

    /// 自更新区块：检查新版本、下载安装与重启。
    #[cfg(feature = "self-update")]
    fn settings_update_group(&mut self, ui: &mut egui::Ui) {
        let mut action: Option<UpdateAction> = None;
        ui.group(|ui| {
            ui.label(egui::RichText::new(t("settings.update")).strong());
            let current = env!("CARGO_PKG_VERSION").to_owned();
            ui.label(tf(
                "settings.update.current",
                &[("version", current.as_str())],
            ));
            let busy = self.update_busy();
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!busy, egui::Button::new(t("settings.update.check")))
                    .clicked()
                {
                    action = Some(UpdateAction::Check);
                }
                if let Some(clicked) = self.update_state_line(ui) {
                    action = Some(clicked);
                }
            });
        });
        self.apply_update_action(action, ui.ctx());
    }

    /// 更新检查或安装进行中，检查按钮需要禁用。
    #[cfg(feature = "self-update")]
    fn update_busy(&self) -> bool {
        matches!(
            self.update_state,
            UpdateState::Checking | UpdateState::Installing
        )
    }

    /// 执行更新区块按钮触发的动作。
    #[cfg(feature = "self-update")]
    fn apply_update_action(&mut self, action: Option<UpdateAction>, ctx: &egui::Context) {
        match action {
            Some(UpdateAction::Check) => {
                logging::info("settings: launcher update check requested");
                self.check_update(ctx);
            }
            Some(UpdateAction::Apply) => {
                if let UpdateState::Available(release) = &self.update_state {
                    logging::info(&format!(
                        "settings: launcher update install requested for {}",
                        release.version
                    ));
                }
                self.install_update(ctx);
            }
            Some(UpdateAction::Restart) => {
                logging::info("settings: launcher restart requested after update");
                self.restart_for_update(ctx);
            }
            None => {}
        }
    }

    /// 渲染更新状态行，返回状态区按钮触发的动作。
    #[cfg(feature = "self-update")]
    fn update_state_line(&self, ui: &mut egui::Ui) -> Option<UpdateAction> {
        match &self.update_state {
            UpdateState::Idle => None,
            UpdateState::Checking => {
                ui.spinner();
                ui.label(t("settings.update.checking"));
                None
            }
            UpdateState::UpToDate => {
                ui.label(t("settings.update.uptodate"));
                None
            }
            UpdateState::Available(release) => {
                ui.label(tf(
                    "settings.update.available",
                    &[("version", release.version.as_str())],
                ));
                if ui.button(t("settings.update.apply")).clicked() {
                    Some(UpdateAction::Apply)
                } else {
                    None
                }
            }
            UpdateState::Installing => {
                ui.spinner();
                ui.label(t("settings.update.installing"));
                None
            }
            UpdateState::Installed(version) => {
                ui.label(tf(
                    "settings.update.installed",
                    &[("version", version.as_str())],
                ));
                if ui.button(t("settings.update.restart")).clicked() {
                    Some(UpdateAction::Restart)
                } else {
                    None
                }
            }
            UpdateState::Failed(error) => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    tf("settings.update.failed", &[("error", error.as_str())]),
                );
                None
            }
        }
    }
}

/// 单个独立实例的编辑区块，返回是否有字段被修改。
/// 不接收 &mut self：保存要等渲染结束后调用，
/// 避免与渲染期间对实例记录的借用冲突。
fn managed_instance_group(ui: &mut egui::Ui, id: &str, installed: &mut instance::Instance) -> bool {
    let mut changed = false;
    ui.group(|ui| {
        ui.label(
            egui::RichText::new(tf(
                "settings.instance_managed",
                &[("instance", installed.display_name())],
            ))
            .strong(),
        );
        changed |= managed_instance_name_row(ui, id, installed);
        changed |= managed_instance_java_row(ui, id, installed);
        changed |= managed_instance_memory_row(ui, id, installed);
        managed_instance_java_warning(ui, installed);
    });
    changed
}

/// 独立实例名称输入；失焦时记录改动。
fn managed_instance_name_row(
    ui: &mut egui::Ui,
    id: &str,
    installed: &mut instance::Instance,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(t("install.name"));
        let name_response = ui.add(
            egui::TextEdit::singleline(&mut installed.record.name)
                .id_salt(("instance_name", id))
                .desired_width(180.0),
        );
        changed |= name_response.changed();
        if name_response.lost_focus() {
            logging::info(&format!(
                "settings: instance {id} name changed to {:?}",
                installed.record.name.trim()
            ));
        }
    });
    changed
}

/// 独立实例 Java 路径输入；失焦时记录改动。
fn managed_instance_java_row(
    ui: &mut egui::Ui,
    id: &str,
    installed: &mut instance::Instance,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(t("settings.java_path"));
        let java_response = ui.add(
            egui::TextEdit::singleline(&mut installed.record.java_path)
                .id_salt(("instance_java", id))
                .hint_text(t("settings.inherit_global")),
        );
        changed |= java_response.changed();
        if java_response.lost_focus() {
            logging::info(&format!(
                "settings: instance {id} java path changed to {:?}",
                installed.record.java_path.trim()
            ));
        }
    });
    changed
}

/// 独立实例内存档位；拖动结束时记录改动。
fn managed_instance_memory_row(
    ui: &mut egui::Ui,
    id: &str,
    installed: &mut instance::Instance,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(t("settings.memory"));
        let memory_response = ui.add(
            egui::DragValue::new(&mut installed.record.memory_mb)
                .range(0..=config::MAX_MEMORY_MB)
                .speed(64)
                .suffix(" MB"),
        );
        changed |= memory_response.changed();
        if memory_response.drag_stopped() {
            logging::info(&format!(
                "settings: instance {id} memory changed to {} MB",
                installed.record.memory_mb
            ));
        }
        if installed.record.memory_mb == 0 {
            ui.label(
                egui::RichText::new(t("settings.inherit_global"))
                    .weak()
                    .small(),
            );
        }
    });
    changed
}

/// Java 路径非空且文件不存在时提示。
fn managed_instance_java_warning(ui: &mut egui::Ui, installed: &instance::Instance) {
    let java_path = installed.record.java_path.trim();
    if !java_path.is_empty() && !std::path::Path::new(java_path).is_file() {
        ui.colored_label(ui.visuals().error_fg_color, t("settings.java_invalid"));
    }
}

/// 单个旧实例的覆盖设置区块，返回（继承开关是否被点击，当前是否使用全局配置）。
/// 不接收 &mut self：dir 借自 self.config，渲染期间若同时可变借用 self 会冲突。
fn legacy_instance_group(
    ui: &mut egui::Ui,
    dir: &mut config::MinecraftDirConfig,
    id: &str,
    global_isolate: bool,
) -> (bool, bool) {
    let mut use_global = dir
        .instances
        .get(id)
        .map(|config| config.use_global)
        .unwrap_or(true);
    let mut toggled = false;
    ui.group(|ui| {
        if ui
            .checkbox(
                &mut use_global,
                tf("settings.instance_use_global", &[("instance", id)]),
            )
            .changed()
        {
            toggled = true;
        }
        if !use_global {
            legacy_instance_fields(ui, legacy_instance_entry(dir, id, global_isolate), id);
        }
    });
    (toggled, use_global)
}

/// 取旧实例的覆盖配置，缺失时按“不继承全局”初始化。
fn legacy_instance_entry<'a>(
    dir: &'a mut config::MinecraftDirConfig,
    id: &str,
    global_isolate: bool,
) -> &'a mut InstanceConfig {
    dir.instances
        .entry(id.to_owned())
        .or_insert_with(|| InstanceConfig {
            use_global: false,
            // 取消继承后从全局值起步，方便在此基础上修改
            isolate: global_isolate,
            java_path: String::new(),
            memory_mb: 0,
            name: String::new(),
        })
}

/// 旧实例单独配置的输入控件。
fn legacy_instance_fields(ui: &mut egui::Ui, entry: &mut InstanceConfig, id: &str) {
    if ui
        .checkbox(&mut entry.isolate, t("settings.isolate"))
        .changed()
    {
        logging::info(&format!(
            "settings: instance {id} isolation toggled to {}",
            entry.isolate
        ));
    }
    ui.horizontal(|ui| {
        ui.label(t("settings.java_path"));
        let previous = entry.java_path.clone();
        let response = ui.add(
            egui::TextEdit::singleline(&mut entry.java_path)
                .id_salt(("instance_java", id))
                .hint_text(t("settings.inherit_global")),
        );
        if response.lost_focus() && entry.java_path != previous {
            logging::info(&format!(
                "settings: instance {id} java path changed to {:?}",
                entry.java_path.trim()
            ));
        }
    });
    ui.horizontal(|ui| {
        ui.label(t("settings.memory"));
        let response = ui.add(
            egui::DragValue::new(&mut entry.memory_mb)
                .range(0..=config::MAX_MEMORY_MB)
                .speed(64)
                .suffix(" MB"),
        );
        if response.drag_stopped() {
            logging::info(&format!(
                "settings: instance {id} memory changed to {} MB",
                entry.memory_mb
            ));
        }
        if entry.memory_mb == 0 {
            ui.label(
                egui::RichText::new(t("settings.inherit_global"))
                    .weak()
                    .small(),
            );
        }
    });
    let java_path = entry.java_path.trim();
    if !java_path.is_empty() && !std::path::Path::new(java_path).is_file() {
        ui.colored_label(ui.visuals().error_fg_color, t("settings.java_invalid"));
    }
}

/// 应用继承开关的切换结果，返回配置是否发生变化。
fn apply_legacy_toggle(
    dir: &mut config::MinecraftDirConfig,
    id: String,
    toggled: bool,
    use_global: bool,
    global_isolate: bool,
) -> bool {
    if !toggled {
        return false;
    }
    let entry = dir
        .instances
        .entry(id)
        .or_insert_with(InstanceConfig::default);
    if use_global {
        entry.use_global = true;
    } else if entry.use_global {
        // 从全局配置切到单独配置时，以全局值作为起点
        entry.use_global = false;
        entry.isolate = global_isolate;
        entry.java_path.clear();
    }
    true
}
