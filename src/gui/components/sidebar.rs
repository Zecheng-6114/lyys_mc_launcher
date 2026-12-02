use std::sync::Arc;

use eframe::egui;

use crate::core::auth::{AccountSession, SessionState};
use crate::core::i18n::{t, tf};
use crate::core::logging;
use crate::core::region::Region;
use crate::gui::app::{App, Message, Page};

impl App {
    pub(crate) fn accounts_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("accounts").show(ui, |ui| {
            ui.add_space(6.0);
            ui.heading(t("accounts.title"));
            // 行渲染需要 &mut self（切换活动账号、移除账号），
            // 直接遍历 self.accounts 会与其可变借用冲突，这里先克隆解除借用。
            let accounts = self.accounts.clone();
            let has_valid_microsoft = accounts
                .iter()
                .any(|account| account.state == SessionState::Valid);
            let offline_blocked =
                self.region == Some(Region::Other) && !has_valid_microsoft;
            for account in &accounts {
                self.account_entry_row(ui, account);
            }
            ui.add_space(4.0);
            self.accounts_add_row(ui, offline_blocked);
            if offline_blocked {
                ui.label(
                    egui::RichText::new(t("accounts.offline_requires_login"))
                        .weak()
                        .small(),
                );
            }
            ui.add_space(6.0);
        });
    }

    /// 单个账号行：切换活动账号、状态显示与移除。
    fn account_entry_row(&mut self, ui: &mut egui::Ui, account: &AccountSession) {
        let uuid = account.profile.id.clone();
        let name = account.profile.name.clone();
        let is_active = self.active.as_deref() == Some(uuid.as_str());
        ui.horizontal(|ui| {
            if ui.selectable_label(is_active, name.as_str()).clicked() {
                match self.auth.set_active(&uuid) {
                    Ok(()) => {
                        logging::info(&format!("account activated: {name}"));
                        self.active = Some(uuid.clone());
                    }
                    Err(error) => {
                        logging::error("auth", &error.to_string());
                        let detail = error.message();
                        self.log.push(tf(
                            "error.account_active",
                            &[("error", detail.as_str())],
                        ));
                    }
                }
            }
            ui.label(account_state_label(account.state));
            if ui.small_button(t("common.remove")).clicked() {
                match self.auth.remove(&uuid) {
                    Ok(()) => {
                        logging::info(&format!("account removed: {name}"));
                        self.reload_accounts();
                    }
                    Err(error) => {
                        logging::error("auth", &error.to_string());
                        let detail = error.message();
                        self.log.push(tf(
                            "error.account_remove",
                            &[("error", detail.as_str())],
                        ))
                    }
                }
            }
        });
    }

    /// 账号操作按钮组：离线账号添加与微软登录。
    fn accounts_add_row(&mut self, ui: &mut egui::Ui, offline_blocked: bool) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            ui.label(t("accounts.offline_name"));
            ui.text_edit_singleline(&mut self.offline_name);
            let enabled =
                !self.logging_in && !self.offline_adding && !offline_blocked;
            let response = ui.add_enabled(
                enabled,
                egui::Button::new(t("accounts.add_offline")),
            );
            let response = if offline_blocked {
                response.on_disabled_hover_text(t("accounts.offline_requires_login"))
            } else {
                response
            };
            if response.clicked() {
                let name = self.offline_name.trim().to_owned();
                logging::info(&format!("offline account add requested: {name}"));
                self.offline_adding = true;
                let auth = Arc::clone(&self.auth);
                let tx = self.tx.clone();
                let ctx = ui.ctx().clone();
                self.handle.spawn(async move {
                    let result = auth.add_offline(&name).await.map(|_| ());
                    if tx.send(Message::OfflineAdded { name, result }).is_err() {
                        // 界面已退出，接收通道关闭属于预期情况。
                    }
                    ctx.request_repaint();
                });
            }
            if ui
                .add_enabled(
                    !self.logging_in && !self.offline_adding,
                    egui::Button::new(t("accounts.login_microsoft")),
                )
                .clicked()
            {
                logging::info("microsoft login requested");
                self.start_login(&ctx);
            }
            if self.offline_adding {
                ui.spinner();
            }
        });
    }

    pub(crate) fn page_tabs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui
                .selectable_value(&mut self.page, Page::Launch, t("nav.launch"))
                .changed()
            {
                logging::info("navigation: switched to launch page");
            }
            if ui
                .selectable_value(&mut self.page, Page::Install, t("nav.content"))
                .changed()
            {
                logging::info("navigation: switched to install page");
            }
            if ui
                .selectable_value(&mut self.page, Page::Settings, t("nav.settings"))
                .changed()
            {
                logging::info("navigation: switched to settings page");
            }
        });
    }
}

/// 账号状态的界面文案。
fn account_state_label(state: SessionState) -> &'static str {
    match state {
        SessionState::Valid => t("account.state.valid"),
        SessionState::NeedsRelogin => t("account.state.relogin"),
        SessionState::Offline => t("account.state.offline"),
    }
}
