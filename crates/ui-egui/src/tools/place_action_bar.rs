//! The Place Quick Actions contextual task bar: after a file is dropped / placed on the canvas
//! or whenever a placed/raster layer is active, a floating bar appears below the canvas with quick
//! action buttons matching Photoshop's Contextual Task Bar:
//!
//! 1. Remove background (text button);
//! 2. Select Subject (quick selection icon);
//! 3. Free Transform (vector-shape / quad with handles icon);
//! 4. Add image (image icon menu with "Add from device");
//! 5. the ••• menu (MoreMenu with "More Properties", separator, and Hide/Reset/Pin).
//!
//! Variants:
//! - For an empty pixel layer, "Add from device" shows as a text button.
//! - In Indexed Color, Remove background, Select Subject and Free Transform are greyed.
//! - With two or more layers or a group selected, no bar is shown.
//! - On the Background layer, Free Transform is greyed.
//! - On a smart object or a locked layer, Remove background is greyed: it takes unlocked pixel layers.

use craft::behavior::IconId;
use craft::behavior::kurbo::Point;
use craft::keymap::CommandRef;
use craft::ui::buttons::{Button, IconButton};
use craft::ui::canvas_controls::{TaskBar, TaskBarCx};
use craft::ui::contract::{Bind, Entry, PopupKind, Props as _, Show as _, Trigger};
use craft::ui::menu::{Menu, PanelRow};
use craft::ui::primitives::IconSpec;
use serde_json::json;

use crate::PhotocraftApp;

// ── guards ──────────────────────────────────────────────────────────────────

/// Whether `layer_id` is an image layer that should show the image Quick Actions contextual task bar.
///
/// Returns true for:
/// - Smart Objects (placed/embedded/linked image assets);
/// - Pixel/raster layers (including the Background layer and empty pixel layers).
pub fn is_image_layer(st: &photocraft_engine::DocState, layer_id: photocraft_doc::LayerId) -> bool {
    let Some(layer) = st.doc.layer(layer_id) else { return false };
    matches!(layer.content, photocraft_doc::LayerContent::Smart(_) | photocraft_doc::LayerContent::Raster(_))
}

/// All conditions for the bar to show: the toggle is on, no dialog, no transform box open,
/// no modal tool (Crop or Type) task bar active, exactly one active image layer is selected,
/// and it is not a group.
fn wanted(app: &PhotocraftApp) -> bool {
    app.ui.panels.context_task_bar && wanted_without_flag(app)
}

/// `wanted`에서 표시 토글만 뺀 조건. 바를 숨긴 상태에서도 다시 열기 버튼을
/// 보여줄지 판단할 때 쓴다.
fn wanted_without_flag(app: &PhotocraftApp) -> bool {
    if app.dialog_open() {
        return false;
    }
    if app.ui.transform.is_some() {
        return false;
    }
    if app.ui.tool == crate::state::Tool::Crop && app.canvas_tools.crop.tool.frame().is_some() {
        return false;
    }
    if app.ui.tool.is_type() && app.ui.text_edit.is_some() {
        return false;
    }
    let Some(st) = app.session.active() else { return false };

    // With two or more layers or a group selected, there should be no bar.
    if st.selected_layers().len() != 1 {
        return false;
    }

    let Some(active_id) = st.active_layer else { return false };
    let Some(layer) = st.doc.layer(active_id) else { return false };
    if matches!(layer.content, photocraft_doc::LayerContent::Group(_)) {
        return false;
    }

    is_image_layer(st, active_id)
}

/// Whether the bar can show now — called from `ui.inspect` so a bar hidden by `ui.set` before
/// the next draw no longer reports last frame's rect.
pub fn eligible(_app: &PhotocraftApp) -> bool {
    false
}

/// Whether Remove background can run: not in Indexed Color, nor on a layer the command refuses (a smart
/// object, a locked layer).
fn can_remove_background(app: &PhotocraftApp) -> bool {
    app.session.active().is_some_and(|st| st.doc.mode != photocraft_doc::ColorMode::Indexed) && crate::menus::is_enabled(app, "layer.removeBackground")
}

// ── anchor ──────────────────────────────────────────────────────────────────

fn bounds(doc: &photocraft_doc::Document, l: &photocraft_doc::Layer) -> photocraft_geom::Rect {
    if let Some(a) = l.artboard() {
        return a.rect;
    }
    match &l.content {
        photocraft_doc::LayerContent::Group(_) | photocraft_doc::LayerContent::Adjustment(_) => photocraft_geom::Rect::EMPTY,
        photocraft_doc::LayerContent::Fill(_) => l.mask.as_ref().filter(|m| m.enabled).map_or(doc.bounds(), |m| m.surface.content_bounds()),
        _ => l.surface().map_or(photocraft_geom::Rect::EMPTY, |s| s.content_bounds()),
    }
}

// ── place recovery ──────────────────────────────────────────────────────────

/// 저장된 바 위치(`at`, 캔버스 영역 왼쪽 위 기준)가 영역 밖에 있으면 자동 배치로 되돌린다.
///
/// 고정(pinned)된 바는 craft 오버레이의 `placed_at` 경로로 그려지는데, 이 경로는 영역
/// 클램프를 하지 않는다(앵커+오프셋 경로는 클램프한다). 그래서 캔버스가 좁아지거나
/// (창 축소 등) 다른 레이아웃에서 저장된 위치를 복원하면 바가 영역 밖에
/// 그려져 메뉴 체크는 켜져 있는데 바만 안 보이는 상태가 되고, 스스로 돌아오지 않는다.
/// 드래그로 놓은 위치는 항상 영역 안이므로, 영역 밖 `at`는 복원이 필요한 경우뿐이다.
/// 고정 여부(`pinned`)는 유지한다: 자동 배치로 그려진 뒤 그 자리에 다시 고정된다.
pub(crate) fn recover_off_area_place(place: &mut crate::state::TaskBarPlace, area: egui::Rect) {
    let Some(at) = place.at else { return };
    // 왼쪽 위 모서리만 영역에 걸친 바도 버튼 대부분이 잘려 쓸 수 없으므로,
    // 최소한 이만큼은 영역 안에 들어와야 제자리로 인정한다.
    const MIN_VISIBLE: egui::Vec2 = egui::vec2(96.0, 32.0);
    let inside = at.iter().all(|v| v.is_finite())
        && at[0] >= 0.0
        && at[1] >= 0.0
        && at[0] <= (area.width() - MIN_VISIBLE.x).max(0.0)
        && at[1] <= (area.height() - MIN_VISIBLE.y).max(0.0);
    if !inside {
        place.at = None;
    }
}

// ── show ─────────────────────────────────────────────────────────────────────

/// Draws the image Quick Actions contextual task bar below the canvas bottom edge.
/// Called from the active-document canvas overlay (`canvas::document_display`).
/// 아래 막대바는 없다. 지목은 위쪽 지목 체크 버튼으로만 하고, 지시는
/// 오른쪽 뮤즈 웹뷰 채팅으로 넣는다.
pub fn draw(_app: &mut PhotocraftApp, _ui: &mut egui::Ui, _area: egui::Rect) {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn app_with_doc() -> Box<PhotocraftApp> {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.session.execute("file.new", json!({"width": 400, "height": 200})).unwrap();
        app.sync_views();
        app
    }

    fn app_with_image() -> Box<PhotocraftApp> {
        let mut app = app_with_doc();
        app.session.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
        app.sync_views();
        app
    }

    #[test]
    fn eligible_false_when_context_task_bar_off() {
        let mut app = app_with_image();
        app.ui.panels.context_task_bar = false;
        assert!(!eligible(&app));
    }

    #[test]
    fn eligible_true_on_new_sheet_background() {
        let mut app = app_with_doc();
        app.ui.panels.context_task_bar = true;
        assert!(eligible(&app), "new sheet with Background layer shows contextual task bar");
    }

    #[test]
    fn eligible_true_with_image_layer() {
        let mut app = app_with_image();
        app.ui.panels.context_task_bar = true;
        assert!(eligible(&app));
    }

    #[test]
    fn eligible_false_while_transforming() {
        let mut app = app_with_image();
        app.ui.panels.context_task_bar = true;
        let ctx = egui::Context::default();
        crate::menus::invoke(&mut app, &ctx, "edit.freeTransform", json!({})).unwrap();
        assert!(app.ui.transform.is_some());
        assert!(!eligible(&app));
    }

    #[test]
    fn free_transform_transitions_to_transform_task_bar() {
        let mut app = app_with_image();
        app.ui.panels.context_task_bar = true;
        assert!(eligible(&app));
        assert!(!crate::tools::transform_task_bar::eligible(&app));

        // Invoke Free Transform as the button does
        let ctx = egui::Context::default();
        crate::menus::invoke(&mut app, &ctx, "edit.freeTransform", json!({})).unwrap();
        assert!(app.ui.transform.is_some());
        assert!(!eligible(&app));
        assert!(crate::tools::transform_task_bar::eligible(&app));

        // Commit Free Transform returns to place action bar
        crate::transform_tool::commit(&mut app);
        assert!(app.ui.transform.is_none());
        assert!(eligible(&app));
        assert!(!crate::tools::transform_task_bar::eligible(&app));
    }

    #[test]
    fn eligible_false_with_multiple_layers_selected() {
        let mut app = app_with_doc();
        let bg = app.session.active().unwrap().active_layer.unwrap().0;
        let l1 = app.session.execute("layer.new.layer", json!({})).unwrap()["layer"].as_u64().unwrap();
        app.session.execute("layer.select", json!({"layer": bg})).unwrap();
        app.session.execute("layer.select", json!({"layer": l1, "mode": "add"})).unwrap();
        app.sync_views();
        assert_eq!(app.session.active().unwrap().selected_layers().len(), 2);
        assert!(!eligible(&app), "two or more selected layers must not show image quick actions");
    }

    #[test]
    fn eligible_false_with_group_selected() {
        let mut app = app_with_doc();
        app.session.execute("layer.new.group", json!({})).unwrap();
        app.sync_views();
        let group_id = app.session.active().unwrap().active_layer.unwrap();
        assert!(matches!(app.session.active().unwrap().doc.layer(group_id).unwrap().content, photocraft_doc::LayerContent::Group(_)));
        assert!(!eligible(&app), "group selection must not show image quick actions");
    }

    #[test]
    fn eligible_true_on_empty_pixel_layer() {
        let mut app = app_with_doc();
        app.session.execute("layer.new.layer", json!({})).unwrap();
        app.sync_views();
        assert!(eligible(&app), "empty pixel layer is eligible for task bar");
    }

    #[test]
    fn eligible_true_on_indexed_color() {
        let mut app = app_with_image();
        let d = app.session.active_mut().unwrap();
        let doc = std::sync::Arc::make_mut(d.doc_mut());
        doc.mode = photocraft_doc::ColorMode::Indexed;
        assert!(eligible(&app), "indexed color image layer is eligible for task bar");
    }

    /// Remove background is enabled only where the command runs: not on a smart object or a locked layer.
    #[test]
    fn remove_background_is_enabled_only_where_the_command_takes_the_layer() {
        let mut app = app_with_doc();
        assert!(can_remove_background(&app), "a pixel layer");
        let layer = app.session.execute("layer.new.layer", json!({})).unwrap()["layer"].as_u64().unwrap();
        app.session.execute("layer.setProps", json!({"layer": layer, "locks": {"all": true}})).unwrap();
        assert!(!can_remove_background(&app), "a locked layer");

        let mut smart = app_with_image();
        assert!(!can_remove_background(&smart), "a smart object");
        assert!(smart.run("layer.removeBackground", json!({})).is_err(), "the command refuses it as well");
    }

    fn pinned_at(at: [f32; 2]) -> crate::state::TaskBarPlace {
        let mut place = crate::state::TaskBarPlace::default();
        place.pinned = true;
        place.at = Some(at);
        place
    }

    /// 영역 밖(오른쪽·아래·음수·비유한)에 저장된 고정 위치는 자동 배치로 되돌아가고,
    /// 고정 여부는 유지된다. 영역 안 위치는 그대로 둔다.
    #[test]
    fn recover_off_area_place_resets_only_outside_places() {
        let area = egui::Rect::from_min_size(egui::pos2(40.0, 80.0), egui::vec2(800.0, 600.0));
        for at in [[5_000.0, 40.0], [60.0, 5_000.0], [-200.0, 40.0], [60.0, -200.0], [f32::NAN, 40.0], [799.0, 40.0]] {
            let mut place = pinned_at(at);
            recover_off_area_place(&mut place, area);
            assert_eq!(place.at, None, "at {at:?} outside the area goes back to automatic placement");
            assert!(place.pinned, "the pin itself is kept");
        }
        let mut inside = pinned_at([60.0, 40.0]);
        recover_off_area_place(&mut inside, area);
        assert_eq!(inside.at, Some([60.0, 40.0]), "a place inside the area is untouched");
    }

    /// 캔버스가 좁아져 고정 위치가 영역 밖이 된 바도 화면 안에 다시 나타난다
    /// (메뉴 체크는 켜져 있는데 바만 안 보이던 버그의 회귀 테스트).
    #[test]
    fn bar_pinned_outside_the_canvas_comes_back_inside() {
        use crate::app::framework::BuildApp as _;
        let mut app = app_with_doc();
        app.ui.panels.context_task_bar = true;
        app.ui.extras.rulers = false;
        app.ui.panels.task_bar = pinned_at([5_000.0, 5_000.0]);
        let mut h = egui_kittest::Harness::builder().with_context(app.ctx().clone()).with_size(egui::vec2(1000.0, 700.0)).build_app(
            |ui, app: &mut PhotocraftApp| {
                egui::CentralPanel::default().show(ui, |ui| crate::canvas::testing::document_area(app, ui));
            },
            app,
        );
        h.run_steps(10);
        let [x0, y0, x1, y1] = h.state().ui.task_bar_shown.expect("the task bar shows");
        assert!(x0 >= 0.0 && y0 >= 0.0 && x1 <= 1000.0 && y1 <= 700.0, "bar rect [{x0}, {y0}, {x1}, {y1}] is inside the window");
    }

    #[test]
    fn more_properties_shows_properties_panel() {
        let mut app = app_with_doc();
        let ctx = egui::Context::default();
        crate::panel_docking::show_panel(&mut app, "properties", Some(true)).unwrap();
        assert!(crate::panel_docking::is_front(&app, "properties"));

        // Running window.panel.properties with show: true keeps it open and front
        crate::menus::invoke(&mut app, &ctx, "window.panel.properties", json!({"show": true})).unwrap();
        assert!(crate::panel_docking::is_front(&app, "properties"));
    }
}
