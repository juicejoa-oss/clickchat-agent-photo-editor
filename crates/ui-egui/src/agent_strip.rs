//! 오른쪽 고정 스트립: Mark for AI / Reference / Next file.
//!
//! 본문 오른쪽에 항상 같은 자리로 예약된다 (웹뷰가 열리면 웹뷰 왼쪽).
//! Mark는 평소 흰 바탕 검은 글씨, 지목하면 파란 바탕 "Marked"로 바뀌고,
//! 다음 파일을 열면 흰색으로 돌아온다. Reference 버튼 아래 패널에 참조이미지
//! 1개를 끌어다 넣으면 경로를 보관했다가 지목할 때 job에 포함시킨다
//! (`agent_status::attach_reference`). Next file은 같은 폴더의 다음 이미지를
//! 열고, 앞 파일 작업은 에이전트가 뒤에서 계속한다.
//!
//! 위쪽 작은 아이콘들의 툴팁도 여기서 그린다: 버튼 rect를 등록해 두면
//! 매 프레임 포인터 위치로 직접 그려서, 프레임워크 툴팁이 오른쪽 웹뷰
//! (네이티브 자식 창) 아래로 들어가 가려지는 일을 피한다. 툴팁은 버튼
//! 왼쪽 아래로 펼치고, 웹뷰 스트립이 열려 있으면 그 왼쪽에서 끝난다.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::PhotocraftApp;

/// 스트립 너비. "Mark / for AI" 두 줄이 들어가는 최소 너비다.
pub const STRIP_WIDTH: f32 = 76.0;

#[derive(Default)]
struct StripState {
    /// 지목한 문서 (id, 경로). 활성 문서가 이것과 달라지면 Marked 표시를 끈다.
    marked_doc: Option<(u64, Option<String>)>,
    /// 끌어다 넣은 참조이미지 경로. 지목할 때 job에 포함된다.
    reference: Option<PathBuf>,
    reference_open: bool,
    /// 참조 패널의 드롭 영역 (프레임 시작 시 드롭 가로채기가 쓴다).
    reference_rect: Option<egui::Rect>,
    /// 등록된 호버 툴팁 (버튼 rect, 문구). 매 프레임 다시 등록된다.
    tips: Vec<(egui::Rect, String)>,
}

fn state(ctx: &egui::Context) -> Arc<Mutex<StripState>> {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<StripState>>>(egui::Id::unique("photojanmang-agent-strip")).clone())
}

/// 위쪽 작은 아이콘의 툴팁을 등록한다. 프레임워크 툴팁 대신 쓴다.
/// 타이틀바·옵션바는 메모이즈돼 호버 프레임에 다시 안 그려질 수 있어,
/// 등록은 지우지 않고 같은 문구의 rect만 갱신한다. 표시는 매 프레임
/// 포인터 위치로 판단한다.
pub fn register_tip(ctx: &egui::Context, rect: egui::Rect, text: &str) {
    if let Ok(mut st) = state(ctx).lock() {
        if let Some(entry) = st.tips.iter_mut().find(|(_, t)| t == text) {
            entry.0 = rect;
        } else {
            st.tips.push((rect, text.to_owned()));
        }
    }
}

/// 등록된 툴팁 중 포인터 아래 있는 것을 버튼 왼쪽 아래에 그린다.
/// 셸(타이틀바·옵션바)이 그려진 뒤 매 프레임 호출한다.
pub fn show_tips(ctx: &egui::Context) {
    let tips = match state(ctx).lock() {
        Ok(st) => st.tips.clone(),
        Err(_) => return,
    };
    let Some(pos) = ctx.pointer_latest_pos() else { return };
    let Some((rect, text)) = tips.iter().find(|(rect, _)| rect.contains(pos)) else { return };
    let width = 240.0_f32;
    // 오른쪽 끝은 버튼 오른쪽과 웹뷰 스트립 왼쪽 중 더 왼쪽에서 끝난다.
    let mut right = rect.right();
    if let Some(strip_left) = crate::muse_panel::strip_left(ctx) {
        right = right.min(strip_left - 4.0);
    }
    let x = (right - width).max(4.0);
    let y = rect.bottom() + 4.0;
    egui::Area::new(egui::Id::unique("photojanmang-hover-tip")).fixed_pos(egui::pos2(x, y)).order(egui::Order::Tooltip).interactable(false).show(ctx, |ui| {
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            ui.set_max_width(width - 16.0);
            ui.label(text.as_str());
        });
    });
}

/// 참조 패널이 열려 있고 드롭 위치가 패널 안이면 파일을 참조이미지로 받는다.
/// Windows 드롭은 문서 열기로 먼저 가로채지므로 프레임 시작에서 부른다.
/// 받았으면 true (문서로 열지 않는다).
pub fn take_reference_drop(ctx: &egui::Context, pos: Option<egui::Pos2>, paths: &[PathBuf]) -> bool {
    let shared = state(ctx);
    let Ok(mut st) = shared.lock() else { return false };
    if !st.reference_open {
        return false;
    }
    let (Some(rect), Some(pos), Some(path)) = (st.reference_rect, pos, paths.first()) else { return false };
    if !rect.contains(pos) {
        return false;
    }
    st.reference = Some(path.clone());
    true
}

const IMAGE_EXTS: [&str; 14] = ["png", "jpg", "jpeg", "webp", "bmp", "gif", "tif", "tiff", "psd", "psb", "ora", "kra", "avif", "heic"];

fn is_image(path: &std::path::Path) -> bool {
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).is_some_and(|e| IMAGE_EXTS.contains(&e.as_str()))
}

/// 같은 폴더 이미지 목록에서 현재 파일 다음 것. 순수 함수라 테스트한다.
pub fn next_sibling(current: &std::path::Path, siblings: &[PathBuf]) -> Option<PathBuf> {
    let mut images: Vec<PathBuf> = siblings.iter().filter(|p| is_image(p)).cloned().collect();
    images.sort_by(|a, b| crate::file_open::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    let pos = images.iter().position(|p| p == current)?;
    images.get(pos + 1).cloned()
}

fn open_next_file(app: &mut PhotocraftApp) {
    let Some(current) = app.session.active().and_then(|st| st.path.clone()) else {
        app.ui.status = "Open a file first. Next file looks in the same folder.".into();
        app.ui.status_error = true;
        return;
    };
    let current = PathBuf::from(&current);
    let Some(folder) = current.parent().map(PathBuf::from) else { return };
    let siblings: Vec<PathBuf> =
        std::fs::read_dir(&folder).map(|entries| entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect()).unwrap_or_default();
    match next_sibling(&current, &siblings) {
        Some(next) => {
            let name = next.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            match app.open_path(&next.to_string_lossy()) {
                Ok(_) => {
                    app.ui.status = format!("Next file: {name}. The previous job keeps running in the background.");
                    app.ui.status_error = false;
                }
                Err(e) => crate::notices::error(app, e),
            }
        }
        None => {
            app.ui.status = "No next image in this folder.".into();
            app.ui.status_error = false;
        }
    }
}

fn mark(app: &mut PhotocraftApp, ctx: &egui::Context) {
    let doc = app.session.active().map(|st| (st.doc.id.0, st.path.clone()));
    match crate::menus::invoke(app, ctx, "edit.markForAgent", serde_json::json!({"agentName": "뮤망이", "panelLanguage": crate::i18n::current().code()})) {
        Ok(out) => {
            let shared = state(ctx);
            let reference = shared.lock().ok().and_then(|st| st.reference.clone());
            let mut note = String::new();
            if let (Some(reference), Some(job_id)) = (reference, out.get("jobId").and_then(serde_json::Value::as_str)) {
                match crate::agent_status::attach_reference(job_id, &reference) {
                    Ok(()) => note = " Reference image attached.".into(),
                    Err(e) => note = format!(" Reference image could not be attached: {e}"),
                }
            }
            if let Ok(mut st) = shared.lock() {
                st.marked_doc = doc;
            }
            app.ui.status = format!("Marked. Tell Muse what to do in the chat.{note}");
            app.ui.status_error = false;
        }
        Err(e) => crate::notices::error(app, e),
    }
}

/// 본문 오른쪽에 스트립을 예약하고 나머지를 `run`에 넘긴다.
pub fn with_strip<R>(app: &mut PhotocraftApp, ui: &mut egui::Ui, run: impl FnOnce(&mut PhotocraftApp, &mut egui::Ui) -> R) -> R {
    let full = ui.max_rect();
    if full.width() < STRIP_WIDTH + 200.0 {
        return run(app, ui);
    }
    let strip = egui::Rect::from_min_max(egui::pos2(full.right() - STRIP_WIDTH, full.top()), full.max);
    let body = egui::Rect::from_min_max(full.min, egui::pos2(full.right() - STRIP_WIDTH, full.bottom()));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(*ui.layout()));
    child.set_clip_rect(body);
    let out = run(app, &mut child);
    let mut strip_ui = ui.new_child(egui::UiBuilder::new().max_rect(strip).layout(egui::Layout::top_down(egui::Align::Center)));
    strip_ui.set_clip_rect(strip);
    show(app, &mut strip_ui, strip);
    out
}

fn show(app: &mut PhotocraftApp, ui: &mut egui::Ui, strip: egui::Rect) {
    let ctx = ui.ctx().clone();
    ui.painter().rect_filled(strip, 0.0, ui.visuals().panel_fill);
    ui.painter().vline(strip.left(), strip.y_range(), ui.visuals().widgets.noninteractive.bg_stroke);
    ui.add_space(8.0);

    let active = app.session.active().map(|st| (st.doc.id.0, st.path.clone()));
    let shared = state(&ctx);
    // 다음 파일을 열면(활성 문서가 지목한 문서와 달라지면) 흰색으로 복귀.
    let marked = {
        let Ok(mut st) = shared.lock() else { return };
        if st.marked_doc.is_some() && st.marked_doc != active {
            st.marked_doc = None;
        }
        st.marked_doc.is_some()
    };
    let has_doc = active.is_some();

    // Mark 버튼: 평소 흰 바탕 검은 글씨, 지목되면 파란 바탕 흰 글씨 "Marked".
    let (label, fill, ink) = if marked {
        ("Marked\nfor AI", egui::Color32::from_rgb(0x1E, 0x6F, 0xD9), egui::Color32::WHITE)
    } else {
        ("Mark\nfor AI", egui::Color32::WHITE, egui::Color32::BLACK)
    };
    let mark_button = egui::Button::new(egui::RichText::new(label).color(ink).strong()).fill(fill).min_size(egui::vec2(STRIP_WIDTH - 24.0, 44.0));
    let mark_resp = ui.add_enabled(has_doc, mark_button);
    register_tip(&ctx, mark_resp.rect, "Mark the selected area for Muse. Give the instruction in the chat.");

    if mark_resp.clicked() {
        mark(app, &ctx);
    }
    ui.add_space(6.0);

    // 참조이미지 버튼 + 끌어다 넣는 칸.
    let (reference, reference_open) = shared.lock().map(|st| (st.reference.clone(), st.reference_open)).unwrap_or_default();
    let ref_label = if reference.is_some() { "Ref ✓\nimage" } else { "Ref\nimage" };
    let ref_resp = ui.add(egui::Button::new(ref_label).selected(reference_open).min_size(egui::vec2(STRIP_WIDTH - 24.0, 40.0)));
    register_tip(&ctx, ref_resp.rect, "Attach one reference image to the next mark.");

    if ref_resp.clicked()
        && let Ok(mut st) = shared.lock()
    {
        st.reference_open = !st.reference_open;
    }
    if reference_open {
        ui.add_space(6.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(STRIP_WIDTH - 12.0, 64.0), egui::Sense::hover());
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let stroke = if hovering { egui::Stroke::new(2.0, egui::Color32::from_rgb(0x1E, 0x6F, 0xD9)) } else { ui.visuals().widgets.noninteractive.bg_stroke };
        ui.painter().rect_stroke(rect, 4.0, stroke, egui::StrokeKind::Inside);
        let text = match &reference {
            Some(path) => path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            None => "Drop\nimage\nhere".into(),
        };
        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(10.0), ui.visuals().text_color());
        if let Ok(mut st) = shared.lock() {
            st.reference_rect = Some(rect);
        }
        // Windows가 아닌 곳의 드롭도 여기서 받는다 (Windows는 프레임 시작에서 가로챈다).
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if !dropped.is_empty()
            && ctx.pointer_latest_pos().is_some_and(|pos| rect.contains(pos))
            && let Some(path) = dropped.into_iter().next()
            && let Ok(mut st) = shared.lock()
        {
            st.reference = Some(path);
        }
        if reference.is_some() && ui.small_button("Clear").clicked() {
            if let Ok(mut st) = shared.lock() {
                st.reference = None;
            }
        }
    } else if let Ok(mut st) = shared.lock() {
        st.reference_rect = None;
    }
    ui.add_space(6.0);

    // 다음 파일: 앞 파일 작업은 뒤에서 계속된다.
    let next_resp = ui.add_enabled(has_doc, egui::Button::new("Next\nfile ▸").min_size(egui::vec2(STRIP_WIDTH - 24.0, 40.0)));
    register_tip(&ctx, next_resp.rect, "Open the next image in this folder (Alt+N). The previous job keeps running.");

    let shortcut = !ctx.egui_wants_keyboard_input() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::ALT, egui::Key::N));
    if next_resp.clicked() || shortcut {
        open_next_file(app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_sibling_skips_non_images_and_uses_natural_order() {
        let siblings: Vec<PathBuf> = ["a1.jpg", "a10.jpg", "a2.jpg", "notes.txt", "a3.png"].iter().map(|n| PathBuf::from("/photos").join(n)).collect();
        assert_eq!(next_sibling(&PathBuf::from("/photos/a1.jpg"), &siblings), Some(PathBuf::from("/photos/a2.jpg")));
        assert_eq!(next_sibling(&PathBuf::from("/photos/a3.png"), &siblings), Some(PathBuf::from("/photos/a10.jpg")));
        assert_eq!(next_sibling(&PathBuf::from("/photos/a10.jpg"), &siblings), None);
    }
}
