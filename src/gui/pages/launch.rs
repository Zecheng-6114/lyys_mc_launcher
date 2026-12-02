use std::path::Path;
use std::sync::Arc;

use eframe::egui;

use crate::core::auth::{Auth, SessionState};
use crate::core::i18n::{t, tf};
use crate::core::launch::{self, LaunchAccount, LaunchRequest};
use crate::core::logging;
use crate::gui::app::{App, InstalledInstance, Message, Task};

impl App {
    pub(crate) fn launch_page(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("launch_page")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.launch_dir_row(ui);
                if let Some(error) = &self.installed_error {
                    ui.label(tf("error.scan_failed", &[("error", error.as_str())]));
                }
                self.launch_instances_list(ui);
                self.launch_summary_label(ui);
                ui.add_space(8.0);
                self.launch_action_row(ui);
                ui.add_space(8.0);
                ui.separator();
                self.launch_server_section(ui);
                self.launch_map_section(ui);
            });
    }

    /// 目录选择与实例扫描行。
    fn launch_dir_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(t("settings.minecraft_dir"));
            self.dir_picker(ui);
            if ui.button(t("launch.scan")).clicked() {
                self.scan_installed();
            }
        });
    }

    /// 实例选择列表；为空时给出提示。
    fn launch_instances_list(&mut self, ui: &mut egui::Ui) {
        if self.installed.is_empty() {
            ui.label(t("launch.none"));
            return;
        }
        ui.label(t("launch.instances"));
        egui::ScrollArea::vertical()
            .id_salt("launch_instances")
            .max_height(160.0)
            .show(ui, |ui| {
                for instance in &self.installed {
                    if ui
                        .selectable_label(
                            self.launch_version == instance.id,
                            instance_display_label(instance),
                        )
                        .clicked()
                    {
                        self.launch_version = instance.id.clone();
                        logging::info(&format!(
                            "launch: selected instance {}",
                            instance.id
                        ));
                    }
                }
            });
    }

    /// 当前选中实例生效的 Java、内存、隔离与配置来源摘要。
    fn launch_summary_label(&self, ui: &mut egui::Ui) {
        let selected = self.launch_version.trim().to_owned();
        if selected.is_empty() {
            return;
        }
        let isolate = self.effective_isolate(&selected);
        let source = if self.instance_uses_global(&selected) {
            t("common.global")
        } else {
            t("common.instance")
        };
        let java = self
            .effective_java(&selected)
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| t("settings.java.auto").to_owned());
        let isolation = if isolate { t("common.on") } else { t("common.off") };
        let memory_mb = self.effective_memory(&selected);
        let memory = if memory_mb == 0 {
            t("settings.memory_auto").to_owned()
        } else {
            format!("{memory_mb} MB")
        };
        ui.label(
            egui::RichText::new(tf(
                "launch.java_summary",
                &[
                    ("java", java.as_str()),
                    ("memory", memory.as_str()),
                    ("isolation", isolation),
                    ("source", source),
                ],
            ))
            .weak()
            .small(),
        );
    }

    /// 启动按钮与进行中状态。
    fn launch_action_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !self.launching && !self.launch_version.trim().is_empty(),
                    egui::Button::new(t("common.launch")),
                )
                .clicked()
            {
                self.start_launch(ui.ctx());
            }
            if self.launching {
                ui.add(egui::widgets::Spinner::new().size(14.0));
            }
        });
    }

    pub(crate) fn start_launch(&mut self, ctx: &egui::Context) {
        let key = self.launch_version.trim().to_owned();
        let Some(entry) = self.instance_entry(&key).cloned() else {
            logging::error(
                "launch",
                &format!("launch rejected: instance '{key}' not found"),
            );
            self.log.push(t("launch.select_first").to_owned());
            return;
        };
        self.launching = true;
        let dir = self.minecraft_dir();
        let version = entry.version_id.clone();
        let game_dir = entry.record.as_ref().map(|record| record.game_dir.clone());
        let java = self.effective_java(&key);
        let java_candidates = self.java_candidates();
        let isolate = if entry.managed { false } else { self.effective_isolate(&key) };
        let memory_mb = self.effective_memory(&key);
        logging::info(&format!(
            "launch requested: version={version}, dir={}, isolate={isolate}, memory_mb={memory_mb}",
            game_dir.as_deref().unwrap_or(&dir).display()
        ));
        let auth = Arc::clone(&self.auth);
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.handle.spawn(async move {
            let params = LaunchParams {
                minecraft_dir: &dir,
                version: &version,
                game_dir: game_dir.as_deref(),
                java: java.as_deref(),
                java_candidates: &java_candidates,
                isolate,
                memory_mb,
            };
            let result = launch_task(&auth, params).await;
            let line = match result {
                Ok(pid) => {
                    logging::info(&format!("launched version {version}, pid {pid}"));
                    tf(
                        "cli.launch.launched",
                        &[("name", version.as_str()), ("pid", pid.to_string().as_str())],
                    )
                }
                Err(error) => error,
            };
            if tx.send(Message::Log(line)).is_err() {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            if tx.send(Message::TaskDone(Task::Launch)).is_err() {
                // 界面已退出，接收通道关闭属于预期情况。
            }
            ctx.request_repaint();
        });
    }
}

/// 实例在选择列表中的显示文本。
fn instance_display_label(instance: &InstalledInstance) -> String {
    let display = if instance.managed {
        format!("{}  ({})", instance.selection_label(), instance.version_id)
    } else {
        instance.selection_label()
    };
    match instance.loader {
        Some(tag) => format!("{display}  · {tag}"),
        None => display,
    }
}

/// 启动任务参数。原来按位置传 8 个参数容易错位，收敛成结构体；
/// 字段与 LaunchRequest 一一对应，仅 account 在任务内部按会话类型构造。
struct LaunchParams<'a> {
    minecraft_dir: &'a Path,
    version: &'a str,
    game_dir: Option<&'a Path>,
    java: Option<&'a Path>,
    java_candidates: &'a [String],
    isolate: bool,
    memory_mb: u32,
}

async fn launch_task(auth: &Auth, params: LaunchParams<'_>) -> Result<u32, String> {
    let session = auth
        .refresh_current()
        .await
        .map_err(|error| {
            logging::error("auth", &error.to_string());
            error.message()
        })?;
    if session.state == SessionState::Offline {
        auth.ensure_offline_allowed()
            .await
            .map_err(|error| {
                logging::error("auth", &error.to_string());
                error.message()
            })?;
        spawn_game(&params, LaunchAccount::Offline(&session.profile))
    } else {
        let token = auth
            .current_game_token()
            .await
            .map_err(|error| {
                logging::error("auth", &error.to_string());
                error.message()
            })?;
        spawn_game(&params, LaunchAccount::Microsoft(&token))
    }
}

fn spawn_game(params: &LaunchParams<'_>, account: LaunchAccount<'_>) -> Result<u32, String> {
    let child = launch::launch(LaunchRequest {
        minecraft_dir: params.minecraft_dir,
        version_id: params.version,
        account,
        java: params.java,
        java_candidates: params.java_candidates,
        game_dir: params.game_dir,
        isolated: params.isolate,
        memory_mb: params.memory_mb,
    })
    .map_err(|error| {
        logging::error("launch", &error.to_string());
        error.message()
    })?;
    Ok(child.id())
}
