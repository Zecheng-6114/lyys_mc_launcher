//! 安装页的「服务端」安装入口，以及启动页的服务端管理区。

use std::path::PathBuf;

use eframe::egui;

use crate::core::i18n::{t, tf};
use crate::core::logging;
use crate::core::server::{self, ServerDef, ServerLoader};
use crate::gui::app::{App, DirPickTarget, LoaderChoice, Message};

impl App {
    /// 安装页：只负责安装服务端。
    pub(crate) fn server_install_section(&mut self, ui: &mut egui::Ui) {
        let (install_clicked, browse_clicked) = egui::ScrollArea::vertical()
            .id_salt("server_install_page")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.label(t("server.install_title"));
                self.server_version_row(ui);
                self.server_name_row(ui);
                let browse_clicked = self.server_dir_row(ui);
                self.server_loader_row(ui);
                self.server_memory_port_row(ui);
                if ui
                    .checkbox(&mut self.server_eula, t("server.eula"))
                    .changed()
                {
                    logging::info(&format!(
                        "server: eula accepted toggled to {}",
                        self.server_eula
                    ));
                }
                let install_clicked = self.server_install_actions(ui);
                self.server_feedback(ui);
                (install_clicked, browse_clicked)
            })
            .inner;

        if browse_clicked {
            logging::info("server: browsing for install directory");
            self.request_dir_pick(DirPickTarget::ServerDir, ui.ctx());
        }
        if install_clicked {
            self.server_install(ui.ctx());
        }
    }

    fn server_version_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(t("install.version"));
            ui.add(egui::TextEdit::singleline(&mut self.server_version).id_salt("server_version"));
        });
    }

    fn server_name_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(t("install.name"));
            ui.add(
                egui::TextEdit::singleline(&mut self.server_name)
                    .id_salt("server_name")
                    .hint_text(t("server.name_hint")),
            );
        });
    }

    /// 目录输入行；返回是否点击了浏览。
    fn server_dir_row(&mut self, ui: &mut egui::Ui) -> bool {
        let mut browse_clicked = false;
        ui.horizontal(|ui| {
            ui.label(t("server.dir"));
            ui.add(
                egui::TextEdit::singleline(&mut self.server_dir)
                    .id_salt("server_dir")
                    .hint_text(t("server.dir_hint")),
            );
            if ui
                .add_enabled(!self.dir_picking, egui::Button::new(t("settings.browse")))
                .clicked()
            {
                browse_clicked = true;
            }
        });
        browse_clicked
    }

    fn server_loader_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(t("install.loader"));
            let previous_loader = self.server_loader;
            egui::ComboBox::from_id_salt("server_loader")
                .selected_text(self.server_loader.label())
                .show_ui(ui, |ui| {
                    for choice in LoaderChoice::ALL {
                        ui.selectable_value(&mut self.server_loader, choice, choice.label());
                    }
                });
            if self.server_loader != previous_loader {
                logging::info(&format!(
                    "server: selected loader {}",
                    self.server_loader.label()
                ));
            }
            if self.server_loader != LoaderChoice::Vanilla {
                ui.label(t("install.loader_version"));
                ui.add(
                    egui::TextEdit::singleline(&mut self.server_loader_version)
                        .id_salt("server_loader_version")
                        .hint_text(t("common.latest")),
                );
            }
        });
    }

    fn server_memory_port_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(t("server.memory"));
            let memory_response = ui.add(
                egui::DragValue::new(&mut self.server_memory)
                    .range(0..=65536)
                    .speed(64.0),
            );
            if memory_response.drag_stopped() {
                logging::info(&format!(
                    "server: memory set to {} MB",
                    self.server_memory
                ));
            }
            ui.label(t("server.port"));
            let port_response = ui.add(
                egui::DragValue::new(&mut self.server_port)
                    .range(1..=65535)
                    .speed(1.0),
            );
            if port_response.drag_stopped() {
                logging::info(&format!("server: port set to {}", self.server_port));
            }
        });
    }

    /// 安装按钮与安装进度；返回是否点击了安装。
    fn server_install_actions(&mut self, ui: &mut egui::Ui) -> bool {
        let mut install_clicked = false;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !self.server_installing,
                    egui::Button::new(t("server.install")),
                )
                .clicked()
            {
                install_clicked = true;
            }
            if self.server_installing {
                ui.add(egui::widgets::Spinner::new().size(14.0));
                if let Some(progress) = &self.server_progress {
                    ui.label(progress.as_str());
                }
            }
        });
        install_clicked
    }

    /// 安装页与启动页共用的提示/错误行。
    fn server_feedback(&self, ui: &mut egui::Ui) {
        if let Some(notice) = &self.server_notice {
            ui.label(notice.as_str());
        }
        if let Some(error) = &self.server_error {
            ui.colored_label(ui.visuals().error_fg_color, error.as_str());
        }
    }

    /// 启动页：服务端列表、启停与控制台。
    pub(crate) fn launch_server_section(&mut self, ui: &mut egui::Ui) {
        ui.label(t("server.list"));
        if self.servers.is_empty() {
            ui.label(t("server.list_empty"));
        } else {
            self.server_list(ui);
        }

        let selected = self
            .server_selected
            .and_then(|index| self.servers.get(index))
            .cloned();
        let Some(server) = selected else {
            ui.label(t("server.select"));
            return;
        };
        let running = self
            .server_runtime
            .as_ref()
            .is_some_and(|runtime| runtime.dir() == &server.dir);
        server_summary(ui, &server);
        let (start_clicked, stop_clicked) = server_control_buttons(ui, &server, running);
        ui.label(t("server.console"));
        self.server_console_area(ui);
        let send_clicked = self.server_command_row(ui, running);
        self.server_feedback(ui);

        if start_clicked {
            self.server_start(ui.ctx());
        }
        if stop_clicked {
            self.server_stop();
        }
        if send_clicked {
            self.server_send();
        }
    }

    fn server_list(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("server_list")
            .max_height(110.0)
            .show(ui, |ui| {
                for (index, server) in self.servers.iter().enumerate() {
                    let running = self
                        .server_runtime
                        .as_ref()
                        .is_some_and(|runtime| runtime.dir() == &server.dir);
                    let text = format!(
                        "{}{}  {}  {}",
                        if running { "● " } else { "" },
                        server.name,
                        server.minecraft_version,
                        server.loader.label()
                    );
                    if ui
                        .selectable_label(self.server_selected == Some(index), text)
                        .clicked()
                    {
                        self.server_selected = Some(index);
                        logging::info(&format!(
                            "server: selected {} ({})",
                            server.name,
                            server.dir.display()
                        ));
                    }
                }
            });
    }

    fn server_console_area(&self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("server_console")
            .max_height(220.0)
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.server_console.is_empty() {
                    ui.label(t("server.console_empty"));
                }
                for line in &self.server_console {
                    ui.monospace(line);
                }
            });
    }

    /// 命令输入行；回车与发送按钮都算提交，返回是否需要发送。
    fn server_command_row(&mut self, ui: &mut egui::Ui, running: bool) -> bool {
        let mut send_clicked = false;
        ui.horizontal(|ui| {
            let response = ui.add_enabled(
                running,
                egui::TextEdit::singleline(&mut self.server_input)
                    .id_salt("server_command")
                    .hint_text(t("server.command_hint"))
                    .desired_width(f32::INFINITY),
            );
            let submitted =
                response.lost_focus() && ui.input(|state| state.key_pressed(egui::Key::Enter));
            if submitted
                || ui
                    .add_enabled(running, egui::Button::new(t("server.send")))
                    .clicked()
            {
                send_clicked = true;
            }
        });
        send_clicked
    }

    /// 名称未填时按版本与加载器生成默认名。
    fn server_install_name(&self, version: &str, loader: ServerLoader) -> String {
        let name = self.server_name.trim();
        if !name.is_empty() {
            return name.to_owned();
        }
        if loader == ServerLoader::Vanilla {
            format!("server-{version}")
        } else {
            format!("server-{version}-{}", loader.label().to_ascii_lowercase())
        }
    }

    /// 目录未填时使用默认目录；路径生成失败直接返回错误文案。
    fn server_install_dir(&self, name: &str) -> Result<PathBuf, String> {
        if self.server_dir.trim().is_empty() {
            server::default_dir(name).map_err(|error| error.to_string())
        } else {
            Ok(PathBuf::from(self.server_dir.trim()))
        }
    }

    fn server_install(&mut self, ctx: &egui::Context) {
        let Some((def, mirror, eula)) = self.server_install_request() else {
            return;
        };
        self.server_installing = true;
        self.server_error = None;
        self.server_notice = None;
        self.server_progress = Some(t("server.stage.metadata").to_owned());
        let tx = self.tx.clone();
        let repaint = ctx.clone();
        self.handle.spawn(async move {
            let progress_tx = tx.clone();
            let progress_ctx = repaint.clone();
            let result = tokio::task::spawn_blocking(move || {
                let mut reporter = |stage: String| {
                    if progress_tx.send(Message::ServerProgress(stage)).is_err() {
                        // 进度回调路径不记日志；界面已退出时忽略发送失败。
                    }
                    progress_ctx.request_repaint();
                };
                server::install::install(&def, &mirror, eula, &mut reporter)
            })
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result.map_err(|error| error.to_string()));
            if tx.send(Message::ServerInstalled(result)).is_err() {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            repaint.request_repaint();
        });
    }

    /// 校验并整理安装参数，返回服务端定义、下载镜像与 EULA 状态；
    /// 校验失败时写入 `server_error` 并返回 None。
    fn server_install_request(&mut self) -> Option<(ServerDef, String, bool)> {
        let version = self.server_version.trim().to_owned();
        if version.is_empty() {
            logging::error("server", "server install rejected: minecraft version is empty");
            self.server_error = Some(t("install.need_version").to_owned());
            return None;
        }
        let loader = to_server_loader(self.server_loader);
        let name = self.server_install_name(&version, loader);
        let dir = match self.server_install_dir(&name) {
            Ok(dir) => dir,
            Err(error) => {
                logging::error("server", &format!("server install rejected: {error}"));
                self.server_error = Some(error);
                return None;
            }
        };
        let def = ServerDef {
            name,
            dir,
            minecraft_version: version,
            loader,
            loader_version: self.server_loader_version.trim().to_owned(),
            java: self.java_path.trim().to_owned(),
            memory_mb: self.server_memory,
            port: self.server_port,
        };
        let mirror = self.config.download_mirror.trim().to_owned();
        let eula = self.server_eula;
        logging::info(&format!(
            "server: submitting install version={} loader={} loader_version={} name={} dir={} memory_mb={} port={} eula={eula}",
            def.minecraft_version,
            def.loader.label(),
            def.loader_version,
            def.name,
            def.dir.display(),
            def.memory_mb,
            def.port
        ));
        Some((def, mirror, eula))
    }

    fn server_start(&mut self, ctx: &egui::Context) {
        if self.server_runtime.is_some() {
            self.server_error = Some(t("server.already_running").to_owned());
            return;
        }
        let Some(def) = self
            .server_selected
            .and_then(|index| self.servers.get(index))
            .cloned()
        else {
            return;
        };
        let tx = self.tx.clone();
        let repaint = ctx.clone();
        match server::process::ServerHandle::start(&def, move |line| {
            if tx.send(Message::ServerLine(line)).is_err() {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            repaint.request_repaint();
        }) {
            Ok(handle) => {
                logging::info(&format!(
                    "server: started {} ({})",
                    def.name,
                    def.dir.display()
                ));
                self.server_console.clear();
                self.server_stop_at = None;
                self.server_error = None;
                self.server_runtime = Some(handle);
            }
            Err(error) => {
                logging::error("server", &error.to_string());
                let error = error.to_string();
                self.server_error =
                    Some(tf("server.start_failed", &[("error", error.as_str())]));
            }
        }
    }

    fn server_stop(&mut self) {
        let Some(runtime) = self.server_runtime.as_mut() else {
            return;
        };
        logging::info(&format!(
            "server: stop requested for {}",
            runtime.dir().display()
        ));
        if let Err(error) = runtime.stop() {
            logging::error("server", &error.to_string());
            self.server_error = Some(error.to_string());
        }
        self.server_stop_at = Some(std::time::Instant::now());
    }

    fn server_send(&mut self) {
        let line = self.server_input.trim().to_owned();
        if line.is_empty() {
            return;
        }
        let Some(runtime) = self.server_runtime.as_mut() else {
            return;
        };
        match runtime.send(&line) {
            Ok(()) => {
                self.server_input.clear();
                self.server_console.push(format!("> {line}"));
                let command = line.split_whitespace().next().unwrap_or("");
                logging::info(&format!("server: sent command {command}"));
            }
            Err(error) => self.server_error = Some(error.to_string()),
        }
    }

    /// 每帧检查服务端进程是否退出，停止超时后强制结束。
    pub(crate) fn poll_server_runtime(&mut self, ctx: &egui::Context) {
        let mut exit_status = None;
        let Some(runtime) = self.server_runtime.as_mut() else {
            return;
        };
        ctx.request_repaint_after(std::time::Duration::from_millis(400));
        match runtime.try_wait() {
            Ok(Some(status)) => exit_status = Some(status),
            Ok(None) => {
                let timed_out = self
                    .server_stop_at
                    .is_some_and(|at| at.elapsed() > std::time::Duration::from_secs(15));
                if timed_out && runtime.kill().is_err() {
                    // 每帧轮询路径不记日志；下次轮询仍会重试结束进程。
                }
            }
            Err(error) => self.server_error = Some(error.to_string()),
        }
        if let Some(status) = exit_status {
            self.finish_server_exit(status);
        }
    }

    /// 进程退出后清理运行时状态，并把退出信息写入控制台与日志。
    fn finish_server_exit(&mut self, status: std::process::ExitStatus) {
        self.server_runtime = None;
        self.server_stop_at = None;
        let status = status.to_string();
        let line = tf("server.exited", &[("status", status.as_str())]);
        self.server_console.push(line.clone());
        self.log.push(line);
    }
}

/// 服务端摘要：名称、版本与加载器、Java/内存/端口以及目录。
fn server_summary(ui: &mut egui::Ui, server: &ServerDef) {
    ui.horizontal_wrapped(|ui| {
        ui.strong(server.name.as_str());
        ui.label(format!(
            "{}  {}{}",
            server.minecraft_version,
            server.loader.label(),
            if server.loader_version.trim().is_empty() {
                String::new()
            } else {
                format!(" {}", server.loader_version)
            }
        ));
    });
    ui.horizontal_wrapped(|ui| {
        let java = if server.java.trim().is_empty() {
            t("server.java_system")
        } else {
            server.java.as_str()
        };
        ui.label(format!("Java: {java}"));
        ui.label(format!("{}: {} MiB", t("server.memory"), server.memory_mb));
        ui.label(format!("{}: {}", t("server.port"), server.port));
    });
    ui.label(egui::RichText::new(server.dir.display().to_string()).monospace());
}

/// 启停按钮行；返回 (是否点击启动, 是否点击停止)。
fn server_control_buttons(ui: &mut egui::Ui, server: &ServerDef, running: bool) -> (bool, bool) {
    let mut start_clicked = false;
    let mut stop_clicked = false;
    ui.horizontal(|ui| {
        let can_start = !running && server.installed();
        if ui
            .add_enabled(can_start, egui::Button::new(t("server.start")))
            .clicked()
        {
            start_clicked = true;
        }
        if ui
            .add_enabled(running, egui::Button::new(t("server.stop")))
            .clicked()
        {
            stop_clicked = true;
        }
        if !server.installed() {
            ui.label(t("server.not_installed"));
        }
    });
    (start_clicked, stop_clicked)
}

fn to_server_loader(choice: LoaderChoice) -> ServerLoader {
    match choice {
        LoaderChoice::Vanilla => ServerLoader::Vanilla,
        LoaderChoice::Fabric => ServerLoader::Fabric,
        LoaderChoice::Quilt => ServerLoader::Quilt,
        LoaderChoice::Forge => ServerLoader::Forge,
        LoaderChoice::NeoForge => ServerLoader::NeoForge,
    }
}
