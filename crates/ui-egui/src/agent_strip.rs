//! 왼쪽 고정 스트립: Mark for AI / Text area / Reference / Next file.
//!
//! 본문 왼쪽에 항상 같은 자리로 예약된다. 팝업 패널은 스트립 오른쪽
//! (캔버스 쪽, 커서가 있는 쪽)으로 열린다.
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
    /// 참조이미지 슬롯 4개 (image1..image4): (파일 이름, 바이트).
    references: [Option<(String, Vec<u8>)>; 4],
    reference_open: bool,
    /// 참조 패널 슬롯들의 드롭 영역 (프레임 시작 시 드롭 가로채기가 쓴다).
    reference_rects: [Option<egui::Rect>; 4],
    reference_panel_rect: Option<egui::Rect>,
    /// 텍스트 위치 모드: 선택 영역이 글자를 넣을 자리·크기다.
    /// 진짜 만화 말풍선을 그리는 도구가 아니다.
    speech_armed: bool,
    last_job_id: Option<String>,
    last_job_bounds: Option<[i32; 4]>,
    comfy_open: bool,
    comfy_model: String,
    comfy_dmd: bool,
    comfy_skin: bool,
    comfy_sampler: String,
    comfy_steps: u32,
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
    // 왼쪽 스트립 버튼은 오른쪽 아래로, 위쪽 오른쪽 아이콘은 왼쪽 아래로
    // 펼친다 (웹뷰 스트립이 열려 있으면 그 왼쪽에서 끝난다).
    let x = if rect.left() < 200.0 {
        rect.right() + 4.0
    } else {
        let mut right = rect.right();
        if let Some(strip_left) = crate::muse_panel::strip_left(ctx) {
            right = right.min(strip_left - 4.0);
        }
        (right - width).max(4.0)
    };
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
    if paths.is_empty() {
        return false;
    }
    // 드롭 프레임에는 포인터 위치가 비어 있거나 마지막 호버 위치와
    // 어긋날 수 있다. 칸 위면 그 칸부터, 패널 위거나 위치를 모르면
    // 첫 빈 칸부터 순서대로 채운다. 패널이 열려 있는 동안의 드롭은
    // 문서로 열지 않는다.
    let on_panel = pos.is_none_or(|pos| {
        st.reference_panel_rect.is_some_and(|r| r.contains(pos)) || st.reference_rects.iter().any(|r| r.is_some_and(|r| r.contains(pos)))
    });
    if !on_panel {
        return false;
    }
    let start = pos
        .and_then(|pos| st.reference_rects.iter().position(|r| r.is_some_and(|r| r.contains(pos))))
        .or_else(|| st.references.iter().position(|r| r.is_none()))
        .unwrap_or(0);
    let mut filled = false;
    for (offset, path) in paths.iter().take(4).enumerate() {
        let slot = (start + offset) % 4;
        let Ok(bytes) = std::fs::read(path) else { continue };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "reference.png".into());
        st.references[slot] = Some((name, bytes));
        filled = true;
    }
    if filled && let Some(job_id) = st.last_job_id.clone() {
        let refs = st.references.clone();
        let _ = crate::agent_status::attach_references(&job_id, &refs);
    }
    filled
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

fn selection_bounds(app: &PhotocraftApp) -> Option<[i32; 4]> {
    let st = app.session.active()?;
    let b = st.doc.selection.as_ref()?.content_bounds().intersect(&st.doc.bounds());
    (!b.is_empty()).then_some([b.x0, b.y0, b.x1, b.y1])
}

fn mark(app: &mut PhotocraftApp, ctx: &egui::Context) {
    let doc = app.session.active().map(|st| (st.doc.id.0, st.path.clone()));
    let shared = state(ctx);
    let (speech, last_job_id, last_bounds, already_marked) = shared
        .lock()
        .map(|st| (st.speech_armed, st.last_job_id.clone(), st.last_job_bounds, st.marked_doc.is_some() && st.marked_doc == doc))
        .unwrap_or_default();
    // Marked 상태에서 다시 누르면 해제한다. 아직 안 집어간 지목은
    // 취소해 에이전트가 옛 지목을 처리하지 않게 한다.
    if already_marked && !speech {
        if let Some(job_id) = &last_job_id
            && matches!(crate::agent_status::job_state(job_id).as_deref(), Some("marked" | "queued"))
        {
            let _ = crate::agent_status::request_cancel(job_id);
        }
        if let Ok(mut st) = shared.lock() {
            st.marked_doc = None;
            st.last_job_id = None;
            st.last_job_bounds = None;
        }
        app.ui.status = "Mark cleared.".into();
        app.ui.status_error = false;
        return;
    }
    // 텍스트 위치를 따로 지정하는 경우: 편집 지목 뒤 텍스트 자리를
    // 선택하고 Text area를 켠 채 Mark를 다시 누르면 새 지목을 만들지
    // 않고 그 위치를 기존 지목에 붙인다 (한 번에 처리, 합성은 합집합).
    // 텍스트만 따로 할 때는 앞 작업이 끝난 뒤라 아래 새 지목으로 간다.
    if speech
        && let Some(job_id) = &last_job_id
        && matches!(crate::agent_status::job_state(job_id).as_deref(), Some("marked" | "queued"))
        && let Some(text_bounds) = selection_bounds(app)
        && Some(text_bounds) != last_bounds
    {
        match crate::agent_status::attach_text(job_id, Some(text_bounds)) {
            Ok(()) => {
                app.ui.status = "Text area attached to the mark. Give the edit and the text together in the chat.".into();
                app.ui.status_error = false;
            }
            Err(e) => crate::notices::error(app, e),
        }
        return;
    }
    match crate::menus::invoke(app, ctx, "edit.markForAgent", serde_json::json!({"agentName": "뮤망이", "panelLanguage": crate::i18n::current().code()})) {
        Ok(out) => {
            let references = shared.lock().map(|st| st.references.clone()).unwrap_or_default();
            let mut note = String::new();
            if let Some(job_id) = out.get("jobId").and_then(serde_json::Value::as_str) {
                match crate::agent_status::attach_references(job_id, &references) {
                    Ok(n) if n > 0 => note += &format!(" {n} reference image(s) attached."),
                    Ok(_) => {}
                    Err(e) => note += &format!(" Reference images could not be attached: {e}"),
                }
                if speech {
                    // 이 지목의 선택 영역 자체가 텍스트 자리다.
                    match crate::agent_status::attach_text(job_id, selection_bounds(app)) {
                        Ok(()) => note += " Text area marked: give the text in the chat. Text over a changed image: mark the edit and the text area together.",
                        Err(e) => note += &format!(" Text area could not be marked: {e}"),
                    }
                }
                if let Ok(mut st) = shared.lock() {
                    st.last_job_id = Some(job_id.to_owned());
                    st.last_job_bounds = selection_bounds(app);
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

/// 본문 왼쪽에 스트립을 예약하고 나머지를 `run`에 넘긴다.
pub fn with_strip<R>(app: &mut PhotocraftApp, ui: &mut egui::Ui, run: impl FnOnce(&mut PhotocraftApp, &mut egui::Ui) -> R) -> R {
    let full = ui.max_rect();
    if full.width() < STRIP_WIDTH + 200.0 {
        return run(app, ui);
    }
    let strip = egui::Rect::from_min_max(full.min, egui::pos2(full.left() + STRIP_WIDTH, full.bottom()));
    let body = egui::Rect::from_min_max(egui::pos2(full.left() + STRIP_WIDTH, full.top()), full.max);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(*ui.layout()));
    child.set_clip_rect(body);
    let out = run(app, &mut child);
    let mut strip_ui = ui.new_child(egui::UiBuilder::new().max_rect(strip).layout(egui::Layout::top_down(egui::Align::Center)));
    strip_ui.set_clip_rect(strip);
    show(app, &mut strip_ui, strip);
    out
}

/// 팝업 패널 배경: 바탕과 구분되는 회색.
fn popup_frame(style: &egui::Style) -> egui::Frame {
    egui::Frame::popup(style)
        .fill(egui::Color32::from_rgb(0x4A, 0x4A, 0x52))
        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(0x8A, 0x8A, 0x94)))
}

fn white_button(label: &str, height: f32) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(label).color(egui::Color32::BLACK).strong())
        .fill(egui::Color32::WHITE)
        .min_size(egui::vec2(STRIP_WIDTH - 24.0, height))
}

/// 우리 아이콘: 코랄 C + 흰 커서 (스트립 위쪽 빈 자리).
fn draw_icon(ui: &egui::Ui, center: egui::Pos2) {
    let painter = ui.painter();
    let coral = egui::Color32::from_rgb(0xFF, 0x6B, 0x57);
    let r = 16.0;
    // C 모양: 오른쪽이 열린 굵은 호.
    let points: Vec<egui::Pos2> = (0..=40)
        .map(|i| {
            let a = std::f32::consts::FRAC_PI_4 + (i as f32 / 40.0) * std::f32::consts::TAU * 0.75;
            center + egui::vec2(r * a.cos(), r * a.sin())
        })
        .collect();
    painter.add(egui::Shape::line(points, egui::Stroke::new(7.0, coral)));
    // 커서 화살표.
    let tip = center + egui::vec2(6.0, 4.0);
    let cursor = vec![
        tip,
        tip + egui::vec2(0.0, 14.0),
        tip + egui::vec2(4.0, 10.0),
        tip + egui::vec2(7.0, 15.0),
        tip + egui::vec2(9.5, 13.5),
        tip + egui::vec2(6.5, 8.5),
        tip + egui::vec2(11.0, 8.5),
    ];
    painter.add(egui::Shape::convex_polygon(cursor, egui::Color32::WHITE, egui::Stroke::new(1.0, egui::Color32::BLACK)));
}

fn show(app: &mut PhotocraftApp, ui: &mut egui::Ui, strip: egui::Rect) {
    let ctx = ui.ctx().clone();
    ui.painter().rect_filled(strip, 0.0, ui.visuals().panel_fill);
    ui.painter().vline(strip.right(), strip.y_range(), ui.visuals().widgets.noninteractive.bg_stroke);

    let active = app.session.active().map(|st| (st.doc.id.0, st.path.clone()));
    let shared = state(&ctx);
    let marked = {
        let Ok(mut st) = shared.lock() else { return };
        if st.marked_doc.is_some() && st.marked_doc != active {
            st.marked_doc = None;
        }
        st.marked_doc.is_some()
    };
    let has_doc = active.is_some();
    let (ref_count, reference_open, speech_armed) =
        shared.lock().map(|st| (st.references.iter().filter(|r| r.is_some()).count(), st.reference_open, st.speech_armed)).unwrap_or_default();

    // 아이콘 + 버튼 묶음을 스트립 세로 가운데에 둔다.
    let group_height = 56.0 + 44.0 + 6.0 + 40.0 + 6.0 + 40.0 + 6.0 + 40.0 + 6.0 + 40.0;
    ui.add_space(((strip.height() - group_height) / 2.0).max(8.0));
    let (icon_rect, _) = ui.allocate_exact_size(egui::vec2(STRIP_WIDTH - 12.0, 48.0), egui::Sense::hover());
    draw_icon(ui, icon_rect.center());
    ui.add_space(8.0);

    // Mark: 평소 흰색, 지목되면 파란색 "Marked".
    let (label, fill, ink) = if marked {
        ("Marked\nfor AI", egui::Color32::from_rgb(0x1E, 0x6F, 0xD9), egui::Color32::WHITE)
    } else {
        ("Mark\nfor AI", egui::Color32::WHITE, egui::Color32::BLACK)
    };
    let mark_resp =
        ui.add_enabled(has_doc, egui::Button::new(egui::RichText::new(label).color(ink).strong()).fill(fill).min_size(egui::vec2(STRIP_WIDTH - 24.0, 44.0)));
    register_tip(&ctx, mark_resp.rect, "Mark the selected area for Muse. Give the instruction in the chat. Click again while Marked to clear.");
    if mark_resp.clicked() {
        mark(app, &ctx);
    }
    ui.add_space(6.0);

    // 텍스트 위치: 글자를 넣을 자리·크기 지정이다. 말풍선 그림이 아니다.
    let (speech_label, speech_fill, speech_ink) = if speech_armed {
        ("Text\narea ✓", egui::Color32::from_rgb(0x1E, 0x6F, 0xD9), egui::Color32::WHITE)
    } else {
        ("Text\narea", egui::Color32::WHITE, egui::Color32::BLACK)
    };
    let speech_resp = ui.add_enabled(
        has_doc,
        egui::Button::new(egui::RichText::new(speech_label).color(speech_ink).strong()).fill(speech_fill).min_size(egui::vec2(STRIP_WIDTH - 24.0, 40.0)),
    );
    register_tip(
        &ctx,
        speech_resp.rect,
        "Text area: select where the text goes (place and size), turn this on, press Mark, then give the text in the chat. It only marks the place; no speech bubble is drawn unless you ask for one.",
    );
    if speech_resp.clicked() {
        let armed = shared.lock().map(|mut st| {
            st.speech_armed = !st.speech_armed;
            st.speech_armed
        }).unwrap_or(false);
        // 텍스트 자리를 먼저 선택해 둔 채 켜면, 아직 안 집어간 편집
        // 지목에 그 위치를 바로 붙인다 (순서 독립).
        let attached = if armed {
            let (job_id, last_bounds) = shared.lock().map(|st| (st.last_job_id.clone(), st.last_job_bounds)).unwrap_or_default();
            match (job_id, selection_bounds(app)) {
                (Some(job_id), Some(text_bounds))
                    if Some(text_bounds) != last_bounds
                        && matches!(crate::agent_status::job_state(&job_id).as_deref(), Some("marked" | "queued")) =>
                {
                    crate::agent_status::attach_text(&job_id, Some(text_bounds)).is_ok()
                }
                _ => false,
            }
        } else {
            false
        };
        app.ui.status = if attached {
            "Text area attached to the mark. Give the edit and the text together in the chat.".into()
        } else if armed {
            "Text area on. Select where the text goes, press Mark, then give the text in the chat.".into()
        } else {
            "Text area off.".into()
        };
        app.ui.status_error = false;
    }
    ui.add_space(6.0);

    // 참조이미지: 누르면 오른쪽으로 image1..image4 네 칸 패널이 열린다.
    let ref_label = if ref_count > 0 { format!("Ref ✓{ref_count}\nimage") } else { "Ref\nimage".into() };
    let ref_resp = ui.add(white_button(&ref_label, 40.0));
    register_tip(&ctx, ref_resp.rect, "Reference images image1 to image4. Click to open the panel, then load or drop an image into each slot.");
    if ref_resp.clicked()
        && let Ok(mut st) = shared.lock()
    {
        st.reference_open = !st.reference_open;
    }
    ui.add_space(6.0);

    let next_resp = ui.add_enabled(has_doc, white_button("Next\nfile ▸", 40.0));
    register_tip(&ctx, next_resp.rect, "Open the next image in this folder (Alt+N). The previous job keeps running.");
    let shortcut = !ctx.egui_wants_keyboard_input() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::ALT, egui::Key::N));
    if next_resp.clicked() || shortcut {
        open_next_file(app);
    }

    ui.add_space(6.0);
    let comfy_resp = ui.add(white_button("Comfy\nsettings", 40.0));
    register_tip(&ctx, comfy_resp.rect, "ComfyUI settings: model, LoRA and sampler.");
    if comfy_resp.clicked()
        && let Ok(mut st) = shared.lock()
    {
        st.comfy_open = !st.comfy_open;
        if st.comfy_model.is_empty() { st.comfy_model = "ideogram".into(); }
        if st.comfy_sampler.is_empty() { st.comfy_sampler = "euler".into(); }
        if st.comfy_steps == 0 { st.comfy_steps = 12; }
    }
    if shared.lock().map(|st| st.comfy_open).unwrap_or(false) {
        show_comfy_panel(&ctx, strip);
    }
    if reference_open {
        show_reference_panel(app, &ctx, strip);
    } else if let Ok(mut st) = shared.lock() {
        st.reference_rects = [None; 4];
        st.reference_panel_rect = None;
    }
}

fn show_comfy_panel(ctx: &egui::Context, strip: egui::Rect) {
    let shared = state(ctx);
    let width = 280.0;
    let pos = egui::pos2(strip.right() + 8.0, strip.center().y - 160.0);
    egui::Area::new(egui::Id::unique("photojanmang-comfy-panel")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx, |ui| {
        popup_frame(ui.style()).show(ui, |ui| {
            ui.set_width(width - 16.0);
            ui.label(egui::RichText::new("ComfyUI settings").strong());
            if let Ok(mut st) = shared.lock() {
                ui.label("Model");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut st.comfy_model, "ideogram".to_owned(), "Ideogram 4.6");
                    ui.selectable_value(&mut st.comfy_model, "minimax".to_owned(), "MiniMax");
                });
                ui.checkbox(&mut st.comfy_dmd, "DMD LoRA (2 steps, faster)");
                ui.checkbox(&mut st.comfy_skin, "Skin texture LoRA");
                ui.label("Sampler");
                ui.horizontal(|ui| {
                    for name in ["euler", "dpmpp_2m", "uni_pc"] {
                        ui.selectable_value(&mut st.comfy_sampler, name.to_owned(), name);
                    }
                });
                ui.add(egui::Slider::new(&mut st.comfy_steps, 2..=30).text("Steps"));
                if ui.button("Save").clicked() {
                    let value = serde_json::json!({"backend": st.comfy_model, "dmdLora": st.comfy_dmd, "skinLora": st.comfy_skin, "sampler": st.comfy_sampler, "steps": st.comfy_steps});
                    let _ = crate::agent_status::save_comfy_settings(&value);
                    st.comfy_open = false;
                }
            }
        });
    });
}

/// 참조 패널: 스트립 오른쪽으로 열리는 image1..image4 네 칸.
/// 칸을 누르면 파일 선택, 끌어다 놓아도 된다. ✕로 비운다.
fn show_reference_panel(app: &mut PhotocraftApp, ctx: &egui::Context, strip: egui::Rect) {
    let shared = state(ctx);
    let names: Vec<Option<String>> = shared.lock().map(|st| st.references.iter().map(|r| r.as_ref().map(|(n, _)| n.clone())).collect()).unwrap_or_default();
    let width = 320.0;
    let pos = egui::pos2(strip.right() + 8.0, (strip.center().y - 320.0).max(4.0));
    let mut load_slot: Option<usize> = None;
    let mut clear_slot: Option<usize> = None;
    egui::Area::new(egui::Id::unique("photojanmang-ref-panel")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx, |ui| {
        popup_frame(ui.style()).show(ui, |ui| {
            ui.set_width(width - 16.0);
            ui.label(egui::RichText::new("Reference images").strong());
            ui.label(egui::RichText::new("Load or drop into a slot.").weak().small());
            if let Ok(mut st) = shared.lock() {
                st.reference_panel_rect = Some(egui::Rect::from_min_size(pos, egui::vec2(width, 640.0)));
            }
            for slot in 0..4 {
                ui.add_space(4.0);
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(width - 16.0, 120.0), egui::Sense::click());
                let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty()) && ctx.pointer_latest_pos().is_some_and(|p| rect.contains(p));
                let stroke =
                    if hovering { egui::Stroke::new(2.0, egui::Color32::from_rgb(0x1E, 0x6F, 0xD9)) } else { ui.visuals().widgets.noninteractive.bg_stroke };
                ui.painter().rect_stroke(rect, 4.0, stroke, egui::StrokeKind::Inside);
                let text = match names.get(slot).and_then(|n| n.as_deref()) {
                    Some(name) => format!("image{}\n{}", slot + 1, std::path::Path::new(name).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| name.to_owned())),
                    None => format!("image{}\nDrop image here\nor click to load", slot + 1),
                };
                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(11.0), ui.visuals().text_color());
                if let Ok(mut st) = shared.lock() {
                    st.reference_rects[slot] = Some(rect);
                }
                if resp.clicked() {
                    load_slot = Some(slot);
                }
                // Windows가 아닌 곳의 드롭도 여기서 받는다.
                let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
                if !dropped.is_empty()
                    && ctx.pointer_latest_pos().is_some_and(|p| rect.contains(p))
                    && let Some(path) = dropped.into_iter().next()
                    && let Ok(bytes) = std::fs::read(&path)
                    && let Ok(mut st) = shared.lock()
                {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "reference.png".into());
                    st.references[slot] = Some((name, bytes));
                    if let Some(job_id) = st.last_job_id.clone() {
                        let refs = st.references.clone();
                        let _ = crate::agent_status::attach_references(&job_id, &refs);
                    }
                }
                if names.get(slot).is_some_and(|n| n.is_some()) && ui.small_button(format!("Clear image{}", slot + 1)).clicked() {
                    clear_slot = Some(slot);
                }
            }
        });
    });
    if let Some(slot) = clear_slot
        && let Ok(mut st) = shared.lock()
    {
        st.references[slot] = None;
    }
    if let Some(slot) = load_slot {
        let shared = shared.clone();
        let _ = app.pick_file_bytes_filtered(&["png", "jpg", "jpeg", "webp", "bmp", "gif"], move |_app, name, bytes| {
            if let Ok(mut st) = shared.lock() {
                st.references[slot] = Some((name, bytes));
                if let Some(job_id) = st.last_job_id.clone() {
                    let refs = st.references.clone();
                    let _ = crate::agent_status::attach_references(&job_id, &refs);
                }
            }
            Ok(serde_json::Value::Null)
        });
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
