use std::path::PathBuf;

use eframe::egui;

use crate::core::i18n::{t, tf};
use crate::core::install;
use crate::core::logging;
use crate::core::tasks::{InstallRequest, InstallTask, InstallTaskStatus};
use crate::gui::app::{App, InstallSection, LoaderChoice, Message};

impl App {
    /// 安装页入口：在「安装实例」「安装内容」与「服务端」三个区之间切换。
    pub(crate) fn install_page(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui
                .selectable_value(
                    &mut self.install_section,
                    InstallSection::Instance,
                    t("nav.install"),
                )
                .changed()
            {
                logging::info("install: switched section to instance");
            }
            if ui
                .selectable_value(
                    &mut self.install_section,
                    InstallSection::Content,
                    t("install.section.content"),
                )
                .changed()
            {
                logging::info("install: switched section to content");
            }
            if ui
                .selectable_value(
                    &mut self.install_section,
                    InstallSection::Server,
                    t("install.section.server"),
                )
                .changed()
            {
                logging::info("install: switched section to server");
            }
        });
        ui.separator();
        match self.install_section {
            InstallSection::Instance => self.instance_install_page(ui),
            InstallSection::Content => self.mods_page(ui),
            InstallSection::Server => self.server_install_section(ui),
        }
    }

    pub(crate) fn instance_install_page(&mut self, ui: &mut egui::Ui) {
        self.ensure_loader_versions_loaded(ui);
        // 页面整体可滚动，窗口不高时安装按钮也不会被裁掉
        egui::ScrollArea::vertical()
            .id_salt("install_page")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.install_version_section(ui);
                self.install_loader_section(ui);
                ui.horizontal(|ui| {
                    ui.label(t("settings.minecraft_dir"));
                    self.dir_picker(ui);
                });

                ui.add_space(8.0);
                self.install_submit_row(ui);
                self.install_tasks_panel(ui);
            });
    }

    /// 加载器或游戏版本变化后触发一次加载器版本请求。
    fn ensure_loader_versions_loaded(&mut self, ui: &mut egui::Ui) {
        let loader_key = (self.install_loader, self.install_version.trim().to_owned());
        if self.install_loader != LoaderChoice::Vanilla
            && self.loader_versions_key.as_ref() != Some(&loader_key)
            && !self.loader_versions_loading
        {
            self.loader_versions_key = Some(loader_key);
            self.load_loader_versions(ui.ctx());
        }
    }

    /// 版本选择区：版本与名称输入、发布版过滤、加载状态与版本列表。
    fn install_version_section(&mut self, ui: &mut egui::Ui) {
        self.install_version_row(ui);
        self.install_name_row(ui);
        self.install_version_options_row(ui);
        self.install_version_list(ui);
    }

    /// 版本输入与版本列表刷新按钮。
    fn install_version_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(t("install.version"));
            ui.add(
                egui::TextEdit::singleline(&mut self.install_version)
                    .id_salt("install_version"),
            );
            if ui
                .add_enabled(
                    !self.versions_loading,
                    egui::Button::new(t("common.refresh_list")),
                )
                .clicked()
            {
                logging::info("install: refreshing minecraft version list");
                self.reload_versions(ui.ctx());
            }
        });
    }

    /// 新实例名称输入。
    fn install_name_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(t("install.name"));
            ui.add(
                egui::TextEdit::singleline(&mut self.install_name)
                    .id_salt("install_name")
                    .hint_text(t("install.name_hint")),
            );
        });
    }

    /// 发布版过滤开关与版本列表的加载状态/错误提示。
    fn install_version_options_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui
                .checkbox(&mut self.show_all_versions, t("install.show_all"))
                .changed()
            {
                logging::info(&format!(
                    "install: show all versions toggled to {}",
                    self.show_all_versions
                ));
            }
            if self.versions_loading {
                ui.add(egui::widgets::Spinner::new().size(14.0));
                ui.label(t("install.versions_loading"));
            } else if let Some(error) = &self.versions_error {
                ui.label(tf("error.versions_load", &[("error", error.as_str())]));
            }
        });
    }

    /// 可选游戏版本列表；未打开显示全部时只列出发布版。
    fn install_version_list(&mut self, ui: &mut egui::Ui) {
        if self.versions.is_empty() {
            return;
        }
        egui::ScrollArea::vertical()
            .id_salt("install_mc_versions")
            .max_height(140.0)
            .show(ui, |ui| {
                for version in &self.versions {
                    if !self.show_all_versions && version.kind != "release" {
                        continue;
                    }
                    let selected = self.install_version == version.id;
                    if ui
                        .selectable_label(
                            selected,
                            format!(
                                "{}  ({})",
                                version.id,
                                version_kind_label(&version.kind)
                            ),
                        )
                        .clicked()
                    {
                        self.install_version = version.id.clone();
                        logging::info(&format!(
                            "install: selected minecraft version {} ({})",
                            version.id, version.kind
                        ));
                    }
                }
            });
    }

    /// 加载器选择区：加载器下拉、加载器版本输入与刷新。
    fn install_loader_section(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(t("install.loader"));
            self.install_loader_combo(ui);
            if self.install_loader != LoaderChoice::Vanilla {
                self.install_loader_version_fields(ui);
            }
        });
        if self.install_loader != LoaderChoice::Vanilla {
            self.install_loader_versions_list(ui);
        }
    }

    /// 加载器下拉框。
    fn install_loader_combo(&mut self, ui: &mut egui::Ui) {
        egui::ComboBox::from_id_salt("install_loader")
            .selected_text(self.install_loader.label())
            .show_ui(ui, |ui| {
                for choice in LoaderChoice::ALL {
                    if ui
                        .selectable_value(&mut self.install_loader, choice, choice.label())
                        .changed()
                    {
                        logging::info(&format!(
                            "install: selected loader {}",
                            choice.label()
                        ));
                    }
                }
            });
    }

    /// 加载器版本输入、刷新按钮与加载指示，仅原版以外的加载器需要。
    fn install_loader_version_fields(&mut self, ui: &mut egui::Ui) {
        ui.label(t("install.loader_version"));
        ui.add(
            egui::TextEdit::singleline(&mut self.install_loader_version)
                .id_salt("install_loader_version")
                .hint_text(t("common.latest")),
        );
        if ui
            .add_enabled(
                !self.loader_versions_loading,
                egui::Button::new(t("common.refresh")),
            )
            .clicked()
        {
            logging::info(&format!(
                "install: refreshing loader versions for {} {}",
                self.install_loader.label(),
                self.install_version.trim()
            ));
            self.loader_versions_key = Some((
                self.install_loader,
                self.install_version.trim().to_owned(),
            ));
            self.reload_loader_versions(ui.ctx());
        }
        if self.loader_versions_loading {
            ui.add(egui::widgets::Spinner::new().size(14.0));
        }
    }

    /// 加载器版本列表区：错误提示、空列表提示与可选版本。
    fn install_loader_versions_list(&mut self, ui: &mut egui::Ui) {
        if let Some(error) = &self.loader_versions_error {
            ui.label(tf("error.loaders_load", &[("error", error.as_str())]));
        }
        if self.loader_versions.is_empty() {
            if !self.loader_versions_loading && self.loader_versions_error.is_none() {
                ui.label(t("install.loader_none"));
            }
        } else {
            egui::ScrollArea::vertical()
                .id_salt("install_loader_versions")
                .max_height(120.0)
                .show(ui, |ui| {
                    for version in &self.loader_versions {
                        if ui
                            .selectable_label(
                                self.install_loader_version == version.as_str(),
                                version.as_str(),
                            )
                            .clicked()
                        {
                            self.install_loader_version = version.clone();
                            logging::info(&format!(
                                "install: selected loader version {version}"
                            ));
                        }
                    }
                });
        }
    }

    /// 提交按钮区；安装请求的构造与投递在 start_install 中完成。
    fn install_submit_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button(t("common.install")).clicked() {
                self.start_install();
            }
        });
    }

    pub(crate) fn reload_versions(&mut self, ctx: &egui::Context) {
        self.versions_loading = true;
        self.versions_error = None;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let mirror = self.config.download_mirror.trim().to_owned();
        self.handle.spawn(async move {
            let result = install::available_versions(&mirror)
                .await
                .map_err(|error| error.to_string());
            match &result {
                Ok(versions) => logging::info(&format!(
                    "install: loaded {} minecraft version(s)",
                    versions.len()
                )),
                Err(error) => logging::error(
                    "install",
                    &format!("failed to load minecraft versions: {error}"),
                ),
            }
            if tx.send(Message::Versions(result)).is_err() {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            ctx.request_repaint();
        });
    }

    pub(crate) fn reload_loader_versions(&mut self, ctx: &egui::Context) {
        let Some(kind) = self.install_loader.kind() else {
            return;
        };
        self.loader_versions_loading = true;
        self.loader_versions_error = None;
        self.loader_versions.clear();
        let minecraft_version = self.install_version.trim().to_owned();
        let key = (self.install_loader, minecraft_version.clone());
        self.loader_versions_key = Some(key.clone());
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let mirror = self.config.download_mirror.trim().to_owned();
        self.handle.spawn_blocking(move || {
            let result = install::loader_versions(kind, &minecraft_version, &mirror)
                .map_err(|error| error.to_string());
            match &result {
                Ok(versions) => logging::info(&format!(
                    "install: loaded {} loader version(s) for {} {}",
                    versions.len(),
                    key.0.label(),
                    minecraft_version
                )),
                Err(error) => logging::error(
                    "install",
                    &format!(
                        "failed to load loader versions for {} {}: {error}",
                        key.0.label(),
                        minecraft_version
                    ),
                ),
            }
            if tx.send(Message::LoaderVersions { key, result }).is_err() {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            ctx.request_repaint();
        });
    }

    /// 优先使用本地缓存的加载器版本，没有缓存时才请求网络。
    pub(crate) fn load_loader_versions(&mut self, ctx: &egui::Context) {
        let Some(kind) = self.install_loader.kind() else {
            return;
        };
        let minecraft_version = self.install_version.trim().to_owned();
        if let Some(cached) = install::cached_loader_versions(kind, &minecraft_version) {
            self.loader_versions = cached;
            self.loader_versions_error = None;
            self.loader_versions_loading = false;
            return;
        }
        self.reload_loader_versions(ctx);
    }

    pub(crate) fn start_install(&mut self) {
        let version = self.install_version.trim().to_owned();
        if version.is_empty() {
            logging::error("install", "install rejected: minecraft version is empty");
            self.log.push(t("install.need_version").to_owned());
            return;
        }
        let loader_version = self.install_loader_version.trim().to_owned();
        let java = if self.java_path.trim().is_empty() {
            PathBuf::from("java")
        } else {
            PathBuf::from(self.java_path.trim())
        };
        let request = InstallRequest {
            loader: self.install_loader.to_spec(&loader_version),
            loader_label: self.install_loader.label(),
            version,
            name: self.install_name.trim().to_owned(),
            loader_version,
            dir: self.minecraft_dir(),
            java,
            mirror: self.config.download_mirror.trim().to_owned(),
            layout: self.config.active_layout(),
        };
        if self.tasks.submit(request) {
            logging::info(&format!(
                "install: submitted version={} loader={} loader_version={} dir={} layout={:?} name={}",
                self.install_version.trim(),
                self.install_loader.label(),
                self.install_loader_version.trim(),
                self.minecraft_dir().display(),
                self.config.active_layout(),
                self.install_name.trim()
            ));
            self.tasks.dispatch();
        } else {
            logging::error("install", "install rejected: duplicate task");
            self.log.push(t("install.task.duplicate").to_owned());
        }
    }

    pub(crate) fn install_tasks_panel(&mut self, ui: &mut egui::Ui) {
        if self.tasks.tasks().is_empty() {
            return;
        }
        ui.add_space(6.0);
        ui.label(egui::RichText::new(t("install.tasks.title")).strong());
        let mut removed = None;
        for task in self.tasks.tasks() {
            if let Some(id) = install_task_row(ui, task) {
                removed = Some(id);
            }
            ui.add_space(2.0);
        }
        if let Some(id) = removed {
            logging::info(&format!("install: removed task {id}"));
            self.tasks.remove(id);
        }
    }
}

/// 单个安装任务行：标题、状态、进度摘要、移除按钮与消息。
/// 返回请求移除的任务 id。不接收 &mut self：任务列表在渲染期间
/// 由 self.tasks 以不可变借用遍历，移除操作要等遍历结束后再执行。
fn install_task_row(ui: &mut egui::Ui, task: &InstallTask) -> Option<u64> {
    let mut removed = None;
    ui.group(|ui| {
        ui.horizontal(|ui| {
            if task.status == InstallTaskStatus::Running {
                ui.add(egui::widgets::Spinner::new().size(14.0));
            }
            ui.label(egui::RichText::new(install_task_title(task)).strong());
            ui.label(egui::RichText::new(install_task_status_label(task.status)).weak());
            install_task_progress(ui, task);
            if matches!(
                task.status,
                InstallTaskStatus::Done | InstallTaskStatus::Failed
            ) && ui.small_button(t("common.remove")).clicked()
            {
                removed = Some(task.id);
            }
        });
        if let Some(message) = &task.message {
            ui.label(egui::RichText::new(message).small());
        }
    });
    removed
}

/// 任务标题：填了名称时附在版本与加载器之后。
fn install_task_title(task: &InstallTask) -> String {
    let base = if task.request.loader.is_none() {
        task.request.version.clone()
    } else {
        format!("{} {}", task.request.version, task.request.loader_label)
    };
    let name = task.request.name.trim();
    if name.is_empty() {
        base
    } else {
        format!("{name}  ({base})")
    }
}

/// 任务进度摘要：文件统计与当前下载项。
fn install_task_progress(ui: &mut egui::Ui, task: &InstallTask) {
    let Some(progress) = &task.progress else {
        return;
    };
    let downloaded = progress.downloaded.to_string();
    let skipped = progress.skipped.to_string();
    ui.monospace(tf(
        "install.files_summary",
        &[
            ("downloaded", downloaded.as_str()),
            ("skipped", skipped.as_str()),
        ],
    ));
    if let Some(current) = &progress.current {
        ui.monospace(tf("install.current", &[("name", current.as_str())]));
    }
}

/// 版本类型显示名，避免中文界面里直接出现 release / snapshot。
fn version_kind_label(kind: &str) -> &'static str {
    match kind {
        "release" => t("install.kind.release"),
        "snapshot" => t("install.kind.snapshot"),
        "old_beta" => t("install.kind.old_beta"),
        "old_alpha" => t("install.kind.old_alpha"),
        _ => t("install.kind.other"),
    }
}

fn install_task_status_label(status: InstallTaskStatus) -> &'static str {
    match status {
        InstallTaskStatus::Queued => t("install.task.queued"),
        InstallTaskStatus::Running => t("install.task.running"),
        InstallTaskStatus::Done => t("install.task.done"),
        InstallTaskStatus::Failed => t("install.task.failed"),
    }
}
