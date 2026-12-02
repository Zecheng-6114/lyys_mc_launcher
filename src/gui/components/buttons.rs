use eframe::egui;

use crate::core::i18n::{t, tf};
use crate::core::logging;
use crate::core::modrinth::{self, ModSearchHit, ProjectType};
use crate::gui::app::ModAction;

/// 单条搜索结果卡片的渲染参数：收敛调用方传入的启用状态与已安装信息。
pub(crate) struct ModResultArgs<'a> {
    pub(crate) kind: ProjectType,
    pub(crate) target_ready: bool,
    pub(crate) filters_ready: bool,
    pub(crate) actions_enabled: bool,
    pub(crate) installing: bool,
    pub(crate) installed_version: Option<&'a str>,
    pub(crate) update_number: Option<&'a str>,
}

pub(crate) fn mod_result(
    ui: &mut egui::Ui,
    hit: &ModSearchHit,
    args: &ModResultArgs<'_>,
) -> Option<ModAction> {
    let action = ui.group(|ui| {
        ui.horizontal_top(|ui| {
            mod_result_icon(ui, hit);
            ui.vertical(|ui| {
                mod_result_header(ui, hit);
                mod_result_meta(ui, hit, args.installed_version);
                mod_result_actions(ui, hit, args)
            })
        })
    });
    ui.add_space(4.0);
    // group -> horizontal_top -> vertical 共三层 InnerResponse，最后才是 Action。
    action.inner.inner.inner
}

fn mod_result_icon(ui: &mut egui::Ui, hit: &ModSearchHit) {
    let Some(icon_url) = &hit.icon_url else {
        return;
    };
    let image = match modrinth::icon_cache_path(icon_url).filter(|path| path.is_file()) {
        Some(path) => egui::Image::from_uri(file_uri(&path)),
        None => egui::Image::new(icon_url.as_str()),
    };
    ui.add(image.fit_to_exact_size(egui::vec2(48.0, 48.0)));
}

fn mod_result_header(ui: &mut egui::Ui, hit: &ModSearchHit) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(&hit.title).strong());
        let downloads = hit.downloads.to_string();
        ui.label(
            egui::RichText::new(tf("search.downloads", &[("count", downloads.as_str())])).weak(),
        );
    });
    if !hit.description.is_empty() {
        ui.label(&hit.description);
    }
}

fn mod_result_meta(ui: &mut egui::Ui, hit: &ModSearchHit, installed_version: Option<&str>) {
    let mut meta = hit.categories.join(", ");
    if !hit.versions.is_empty() {
        if !meta.is_empty() {
            meta.push_str(" · ");
        }
        meta.push_str(
            &hit.versions
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    if !meta.is_empty() {
        ui.label(egui::RichText::new(meta).weak().small());
    }
    let Some(version) = installed_version else {
        return;
    };
    let label = if version.is_empty() {
        t("content.state.installed").to_owned()
    } else {
        tf("content.state.installed_version", &[("version", version)])
    };
    ui.label(egui::RichText::new(label).weak().small());
}

fn mod_result_actions(
    ui: &mut egui::Ui,
    hit: &ModSearchHit,
    args: &ModResultArgs<'_>,
) -> Option<ModAction> {
    ui.horizontal(|ui| {
        if args.installing {
            ui.add(egui::widgets::Spinner::new().size(12.0));
        }
        let action = if args.installed_version.is_some() {
            mod_result_installed_actions(ui, args)
        } else if ui
            .add_enabled(
                args.actions_enabled && args.target_ready && args.filters_ready,
                egui::Button::new(t("common.install")),
            )
            .clicked()
        {
            Some(ModAction::Install)
        } else {
            None
        };
        let link = ui.hyperlink_to(
            t("content.open_modrinth"),
            format!(
                "https://modrinth.com/{}/{}",
                args.kind.url_segment(),
                hit.slug
            ),
        );
        if link.clicked() {
            logging::info(&format!(
                "content: opened modrinth page for {}",
                hit.slug
            ));
        }
        action
    })
    .inner
}

fn mod_result_installed_actions(ui: &mut egui::Ui, args: &ModResultArgs<'_>) -> Option<ModAction> {
    let mut action = None;
    let enabled = args.actions_enabled && args.target_ready;
    if ui
        .add_enabled(enabled, egui::Button::new(t("common.uninstall")))
        .clicked()
    {
        action = Some(ModAction::Uninstall);
    }
    if ui
        .add_enabled(enabled, egui::Button::new(t("common.reinstall")))
        .clicked()
    {
        action = Some(ModAction::Reinstall);
    }
    if let Some(number) = args.update_number {
        if ui
            .add_enabled(
                enabled,
                egui::Button::new(tf("content.update_to", &[("version", number)])),
            )
            .clicked()
        {
            action = Some(ModAction::Update);
        }
    }
    action
}

/// 把本地缓存路径转成 egui 文件加载器支持的 `file://` URI。
fn file_uri(path: &std::path::Path) -> String {
    let raw = path.display().to_string();
    if raw.starts_with('/') {
        format!("file://{raw}")
    } else {
        // Windows 绝对路径需要 `file:///C:/...` 形式
        format!("file:///{}", raw.replace('\\', "/"))
    }
}
