use craft::ui::contract::Show as _;
use craft::ui::shell::{Title, TitleBar};

use super::{PhotocraftApp, brand};

// ----------------------------------------------------------------------------- title bar

/// The app's top bar, in the shell's title slot: brand mark, menus and the document title. Nothing else sits at its
/// far end, as in the reference application: the workspace switcher, command search and appearance mode live in
/// Window › Workspace, Edit › Search and Window › Appearance (#13577).
/// The framework `TitleBar` follows the window's frame: with the app's own frame (Windows and Linux) it is also the
/// window's title bar and the caption buttons take its ends; with the system's frame it shows the content and no title.
///
/// PhotoJanMang: Mark for AI lives in the fixed right strip (`agent_strip`) and
/// Import Muse Result in the Edit menu, so the title bar only keeps the Mini
/// and Muse toggles. Their tooltips are registered with `agent_strip`, which
/// draws them left-below the button so the webview strip cannot cover them.
pub fn title_bar(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let title = shorten_title(&title_text(app));
    let out = TitleBar::new().show_titled(
        ui,
        Title::new(title),
        |ui, _| {
            brand::mark().show(ui);
            // With the macOS menu bar the menus are at the top of the screen instead.
            if app.services.native_menu.is_none() {
                crate::menus::menu_bar(app, ui);
            }
        },
        |ui, _| {
            let mini = ui.small_button("🗔 Mini");
            crate::agent_strip::register_tip(ui.ctx(), mini.rect, "Shrink to the small progress window.");

            if mini.clicked() {
                crate::mini_panel::toggle(ui.ctx());
            }
            let muse_open = crate::muse_panel::is_open(ui.ctx());
            let muse = ui.selectable_label(muse_open, "Muse");
            crate::agent_strip::register_tip(ui.ctx(), muse.rect, "Show or hide the Muse chat panel on the right.");

            if muse.clicked() {
                crate::muse_panel::toggle(ui.ctx());
            }
        },
    );
    // The bar never closes the window: File › Exit asks about unsaved work first.
    if out.close_requested {
        let _ = crate::menus::invoke(app, ui.ctx(), "file.exit", serde_json::json!({}));
    }
}

/// The drawn filename title stays short: a long name is cut in the middle
/// (head + "…" + tail, keeping the extension) so the title takes little room.
/// The OS window title keeps the full name.
fn shorten_title(title: &str) -> String {
    const MAX: usize = 36;
    let chars: Vec<char> = title.chars().collect();
    if chars.len() <= MAX {
        return title.to_owned();
    }
    let head: String = chars[..MAX / 2 - 1].iter().collect();
    let tail: String = chars[chars.len() - (MAX / 2 - 1)..].iter().collect();
    format!("{head}…{tail}")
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
