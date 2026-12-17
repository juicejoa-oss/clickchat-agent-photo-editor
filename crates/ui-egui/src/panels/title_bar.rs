use craft::ui::contract::Show as _;
use craft::ui::shell::{Title, TitleBar};

use super::{PhotocraftApp, brand};

// ----------------------------------------------------------------------------- title bar

/// The app's top bar, in the shell's title slot: brand mark, menus and the document title. Nothing else sits at its
/// far end, as in the reference application: the workspace switcher, command search and appearance mode live in
/// Window › Workspace, Edit › Search and Window › Appearance (#13577).
/// The framework `TitleBar` follows the window's frame: with the app's own frame (Windows and Linux) it is also the
/// window's title bar and the caption buttons take its ends; with the system's frame it shows the content and no title.
pub fn title_bar(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let title = title_text(app);
    let has_doc = app.session.active().is_some();
    let mark_clicked = std::cell::Cell::new(false);
    let import_clicked = std::cell::Cell::new(false);
    // 툴팁은 버튼 왼쪽 아래에 직접 그린다. 기본 툴팁은 오른쪽 웹뷰
    // 스트립 아래로 들어가 가려진다 (WEBVIEW_SPEC 3장: 위치 제한 우선).
    let hover_tip: std::cell::RefCell<Option<(egui::Rect, &'static str)>> = std::cell::RefCell::new(None);
    let out = TitleBar::new().show_titled(
        ui,
        Title::new(title),
        |ui, _| {
            brand::mark().show(ui);
            // With the macOS menu bar the menus are at the top of the screen instead.
            if app.services.native_menu.is_none() {
                crate::menus::menu_bar(app, ui);
            }
            // 지목 체크는 메뉴 바로 옆 왼쪽에 둔다. 오른쪽 끝에 있으면
            // 웹뷰 스트립과 겹쳐 보여 찾기 어렵다 (실기 지적).
            let mark = ui.add_enabled(has_doc, egui::Button::new("✓ Mark for Muse"));
            if mark.hovered() {
                *hover_tip.borrow_mut() = Some((mark.rect, "Mark the selected area for Muse. Give the instruction in the chat."));
            }
            if mark.clicked() {
                mark_clicked.set(true);
            }
        },
        |ui, _| {
            // 편집기는 지목만 한다. 지시는 오른쪽 Muse 패널(채팅)로 넣고,
            // 결과는 가져오기 버튼으로 레이어로 받는다. 입력창은 없다.
            let import = ui.add_enabled(has_doc, egui::Button::new("Import result").small());
            if import.hovered() {
                *hover_tip.borrow_mut() = Some((import.rect, "Bring Muse's result in as a new layer. It usually applies automatically."));
            }
            if import.clicked() {
                import_clicked.set(true);
            }
            let mini = ui.small_button("🗔 Mini");
            if mini.hovered() {
                *hover_tip.borrow_mut() = Some((mini.rect, "Shrink to the small progress window."));
            }
            if mini.clicked() {
                crate::mini_panel::toggle(ui.ctx());
            }
            let muse_open = crate::muse_panel::is_open(ui.ctx());
            let muse = ui.selectable_label(muse_open, "Muse");
            if muse.hovered() {
                *hover_tip.borrow_mut() = Some((muse.rect, "Show or hide the Muse chat panel on the right."));
            }
            if muse.clicked() {
                crate::muse_panel::toggle(ui.ctx());
            }
        },
    );
    if let Some((rect, text)) = hover_tip.borrow().as_ref() {
        // 버튼 오른쪽 끝을 기준으로 왼쪽 아래에 펼친다 (웹뷰 영역 회피).
        let width = 240.0_f32;
        let pos = egui::pos2((rect.right() - width).max(4.0), rect.bottom() + 4.0);
        egui::Area::new(egui::Id::unique("photojanmang-title-tip"))
            .fixed_pos(pos)
            .order(egui::Order::Tooltip)
            .interactable(false)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_max_width(width - 16.0);
                    ui.label(*text);
                });
            });
    }
    if mark_clicked.get() {
        match crate::menus::invoke(app, ui.ctx(), "edit.markForAgent", serde_json::json!({"agentName": "뮤망이", "panelLanguage": crate::i18n::current().code()})) {
            Ok(_) => {
                app.ui.status = crate::i18n::t2("Marked. Tell Muse what to do in the chat.", "지목했어요. 뮤즈에게 채팅으로 지시를 넣어 주세요.").into();
                app.ui.status_error = false;
            }
            Err(e) => crate::notices::error(app, e),
        }
    }
    if import_clicked.get() {
        match crate::menus::invoke(app, ui.ctx(), "edit.importAgentResult", serde_json::json!({})) {
            Ok(_) => {
                app.ui.status = crate::i18n::t2("Muse result added as a layer.", "뮤즈 결과를 레이어로 가져왔어요.").into();
                app.ui.status_error = false;
            }
            Err(e) => crate::notices::error(app, e),
        }
    }
    // The bar never closes the window: File › Exit asks about unsaved work first.
    if out.close_requested {
        let _ = crate::menus::invoke(app, ui.ctx(), "file.exit", serde_json::json!({}));
    }
}

/// The title the bar shows: the active document's name with a dot when it has unsaved changes, or the app name with
/// no document open. With Preferences › Interface › Show File Name In Title off, the file name drops out and the app
/// name (and the dot) remains, since the tabs already name the file (#5037). A Copyrighted document's title starts
/// with the tab's "© ", whether the name shows or not (#13993).
pub(crate) fn title_text(app: &PhotocraftApp) -> String {
    title_text_for(app, crate::os_window::identity())
}

fn title_text_for(app: &PhotocraftApp, identity: crate::os_window::LaunchIdentity) -> String {
    let active = app.session.active();
    let document = active.map(|d| (d.doc.name.as_str(), d.is_dirty()));
    let mark = active.map(|d| crate::canvas::tabs::copyright_prefix(app, d)).unwrap_or_default();
    crate::channel_titles::drawn_title(
        crate::os_window::name_for(identity),
        document,
        app.session.prefs().interface.show_file_name_in_title,
        identity == crate::os_window::LaunchIdentity::NightlyV1,
        mark,
    )
}

/// The OS window title retains its channel through document/dirty/preference changes.
/// Stable formatting is unchanged; Nightly never falls back to the stable brand name. A Copyrighted
/// document's name, or the app name standing in for it, carries the tab's "© " prefix (#13993).
pub fn window_title(app: &PhotocraftApp) -> String {
    window_title_for(app, crate::os_window::identity())
}

fn window_title_for(app: &PhotocraftApp, identity: crate::os_window::LaunchIdentity) -> String {
    let active = app.session.active();
    let document = active.map(|d| (d.doc.name.as_str(), d.is_dirty()));
    let mark = active.map(|d| crate::canvas::tabs::copyright_prefix(app, d)).unwrap_or_default();
    crate::channel_titles::os_title(crate::os_window::name_for(identity), document, app.session.prefs().interface.show_file_name_in_title, mark)
}

#[cfg(test)]
mod tests;
