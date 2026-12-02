use std::path::Path;
use std::sync::Arc;

use eframe::egui;

use crate::core::auth::{Auth, SessionState};
use crate::core::i18n::{t, tf};
use crate::core::launch::{self, LaunchAccount, LaunchRequest};
use crate::core::logging;
use crate::gui::app::{App, Message, Task};

impl App {
    pub(crate) fn launch_page(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("launch_page")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(t("settings.minecraft_dir"));
                    self.dir_picker(ui);
                    if ui.button(t("launch.scan")).clicked() {
                        self.scan_installed();
                    }
                });
                if let Some(error) = &self.installed_error {
                    ui.label(tf("error.scan_failed", &[("error", error.as_str())]));
                }
                if self.installed.is_empty() {
                    ui.label(t("launch.none"));
                } else {
                    ui.label(t("launch.instances"));
                    egui::ScrollArea::vertical()
                        .id_salt("launch_instances")
                        .max_height(160.0)
                        .show(ui, |ui| {
                            for instance in &self.installed {
                                let display = if instance.managed {
                                    format!("{}  ({})", instance.selection_label(), instance.version_id)
                                } else {
                                    instance.selection_label()
                                };
                                let label = match instance.loader {
                                    Some(tag) => format!("{display}  · {tag}"),
                                    None => display,
                                };
                                if ui
                                    .selectable_label(self.launch_version == instance.id, label)
                                    .clicked()
                                {
                                    self.launch_version = instance.id.clone();
                                }
                            }
                        });
                }
                let selected = self.launch_version.trim().to_owned();
                if !selected.is_empty() {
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
                ui.add_space(8.0);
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
                ui.add_space(8.0);
                ui.separator();
                self.launch_server_section(ui);
                self.launch_map_section(ui);
            });
    }

    pub(crate) fn start_launch(&mut self, ctx: &egui::Context) {
        let key = self.launch_version.trim().to_owned();
        let Some(entry) = self.instance_entry(&key).cloned() else {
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
        let auth = Arc::clone(&self.auth);
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.handle.spawn(async move {
            let result = launch_task(
                &auth,
                &dir,
                &version,
                game_dir.as_deref(),
                java.as_deref(),
                &java_candidates,
                isolate,
                memory_mb,
            )
            .await;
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
            let _ = tx.send(Message::Log(line));
            let _ = tx.send(Message::TaskDone(Task::Launch));
            ctx.request_repaint();
        });
    }
}

async fn launch_task(
    auth: &Auth,
    minecraft_dir: &Path,
    version: &str,
    game_dir: Option<&Path>,
    java: Option<&Path>,
    java_candidates: &[String],
    isolate: bool,
    memory_mb: u32,
) -> Result<u32, String> {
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
        spawn_game(
            minecraft_dir,
            version,
            game_dir,
            LaunchAccount::Offline(&session.profile),
            java,
            java_candidates,
            isolate,
            memory_mb,
        )
    } else {
        let token = auth
            .current_game_token()
            .await
            .map_err(|error| {
                logging::error("auth", &error.to_string());
                error.message()
            })?;
        spawn_game(
            minecraft_dir,
            version,
            game_dir,
            LaunchAccount::Microsoft(&token),
            java,
            java_candidates,
            isolate,
            memory_mb,
        )
    }
}

fn spawn_game(
    minecraft_dir: &Path,
    version: &str,
    game_dir: Option<&Path>,
    account: LaunchAccount<'_>,
    java: Option<&Path>,
    java_candidates: &[String],
    isolate: bool,
    memory_mb: u32,
) -> Result<u32, String> {
    let child = launch::launch(LaunchRequest {
        minecraft_dir,
        version_id: version,
        account,
        java,
        java_candidates,
        game_dir,
        isolated: isolate,
        memory_mb,
    })
    .map_err(|error| {
        logging::error("launch", &error.to_string());
        error.message()
    })?;
    Ok(child.id())
}
