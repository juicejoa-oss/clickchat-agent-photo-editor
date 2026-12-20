//! 오른쪽 아이콘 열 안의 에이전트 버튼: Mark for AI / Text area / Ref image /
//! Next file / Comfy settings.
//!
//! 별도 바나 열을 만들지 않는다. 도크가 배치한 기존 아이콘 열(Color 패널
//! 왼쪽, Navigator·History·Brushes 아이콘 열)의 rect를 받아 그 열 안,
//! 기존 아이콘 아래 빈 공간에 같은 폭으로 세로로 쌓는다
//! (`panel_docking::show`가 열 rect와 아이콘 높이를 넘긴다). 열이 움직이거나
//! 숨으면 버튼도 같이 움직이고 숨는다. 좁은 열이라 글자 버튼 대신 아이콘
//! 버튼 + 영어 툴팁이고, Mark/Text area의 켜짐은 파란 바탕으로 보인다.
//! Ref image와 Comfy settings 팝업은 열의 왼쪽으로 열린다.
//! Mark는 지목하면 파란 바탕이 되고 다시 누르면 해제되며, 다음 파일을
//! 열면 꺼진다. Ref image 패널에 참조이미지를 끌어다 넣으면 지목할 때
//! job에 포함시킨다 (`agent_status::attach_reference`). Next file은 같은
//! 폴더의 다음 이미지를 열고, 앞 파일 작업은 에이전트가 뒤에서 계속한다.
//!
//! 위쪽 작은 아이콘들의 툴팁도 여기서 그린다: 버튼 rect를 등록해 두면
//! 매 프레임 포인터 위치로 직접 그려서, 프레임워크 툴팁이 오른쪽 웹뷰
//! (네이티브 자식 창) 아래로 들어가 가려지는 일을 피한다. 툴팁은 버튼
//! 왼쪽 아래로 펼치고, 웹뷰 스트립이 열려 있으면 그 왼쪽에서 끝난다.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::PhotocraftApp;

/// Sampler 드롭다운 항목. ComfyUI KSamplerSelect가 받는 값 중
/// 이 편집기에서 쓰던 것만 남긴다.
const SAMPLERS: [&str; 3] = ["euler", "dpmpp_2m", "uni_pc"];

/// Scheduler 드롭다운 항목. "default"는 워크플로 기본 스케줄
/// (Ideogram4Scheduler / MiniMax ManualSigmas)이고, 나머지는
/// ComfyUI BasicScheduler의 scheduler 값 전부다.
// "simple"은 기본값과 같은 이름이라 따로 두지 않는다. 저장된 "simple"은
// 읽을 때 "default"로 접는다.
const SCHEDULERS: [&str; 9] = ["default", "sgm_uniform", "karras", "exponential", "ddim_uniform", "beta", "normal", "linear_quadratic", "kl_optimal"];

fn scheduler_label(name: &str) -> &str {
    if name == "default" { "simple (default)" } else { name }
}

/// Sampler 표시 이름. 기본값 euler에도 (default)를 붙여, 목록에서
/// 무엇으로 돌아가는지 보이게 한다 (저장값은 "euler" 그대로다).
fn sampler_label(name: &str) -> &str {
    if name == "euler" { "euler (default)" } else { name }
}

/// 모델별 기본 Steps. Ideogram 12, MiniMax 6.
fn model_default_steps(model: &str) -> u32 {
    if model == "minimax" { 6 } else { 12 }
}

/// 2스텝 LoRA를 켜면 Steps를 2로 옮기고 켜기 전 값을 보관한다.
/// 끄면 보관한 값으로 돌아간다. 켠 채 Steps를 직접 바꾸면 그 값을 존중한다.
fn apply_two_step(steps: &mut u32, before: &mut Option<u32>, active: bool) {
    if active {
        if *steps != 2 {
            *before = Some(*steps);
            *steps = 2;
        }
    } else {
        if *steps == 2
            && let Some(previous) = before.take()
        {
            *steps = previous;
        } else {
            *before = None;
        }
    }
}

/// 문서별 지목 상태. 문서를 넘나들며 연속 지목해도 마지막 지목이
/// 앞 문서를 덮지 않고, Text area·참조이미지가 다음 문서로 새지 않는다.
#[derive(Default, Clone)]
struct DocStripState {
    marked_doc: Option<(u64, Option<String>)>,
    references: [Option<(String, Vec<u8>)>; 4],
    speech_armed: bool,
    speech_job_id: Option<String>,
    /// Text area를 켠 뒤 선택이 확정되길 기다리는 중인지.
    /// 선택이 잠시 안정되면 그 자리로 바로 지목한다.
    speech_pending_bounds: Option<[i32; 4]>,
    speech_pending_since: Option<std::time::Instant>,
    last_job_id: Option<String>,
    last_job_bounds: Option<[i32; 4]>,
    character_marked_doc: Option<(u64, Option<String>)>,
    character_job_id: Option<String>,
}

#[derive(Default)]
struct StripState {
    /// 문서 id별 지목·텍스트·참조 상태.
    docs: HashMap<u64, DocStripState>,
    /// 지금 보고 있는 문서 id (show_in_column이 매 프레임 갱신).
    active_doc_id: u64,
    /// 슬롯별 작은 미리보기 텍스처 캐시 (내용 키, 텍스처).
    reference_thumbs: [Option<(u64, Option<egui::TextureHandle>)>; 4],
    last_reference_drop: Option<(Vec<PathBuf>, std::time::Instant)>,
    reference_open: bool,
    reference_rects: [Option<egui::Rect>; 4],
    reference_panel_rect: Option<egui::Rect>,
    mark_checked_at: Option<std::time::Instant>,
    character_open: bool,
    character_size: u32,
    character_body: String,
    character_head_to_toe: bool,
    character_close_ups: bool,
    character_expressions: bool,
    character_panel_height: f32,
    comfy_open: bool,
    bridge_open: bool,
    image_backend: String,
    image_backend_loaded: bool,
    bridge_panel_height: f32,
    comfy_loaded: bool,
    comfy_model: String,
    comfy_dmd: bool,
    comfy_skin: bool,
    comfy_minimax_fast: bool,
    comfy_sampler: String,
    comfy_text_encoder: String,
    encoder_list_open: bool,
    comfy_scheduler: String,
    comfy_steps: u32,
    comfy_steps_before: Option<u32>,
    lora_list_open: bool,
    sampler_list_open: bool,
    scheduler_list_open: bool,
    panel_rect: Option<egui::Rect>,
    comfy_panel_height: f32,
    reference_panel_height: f32,
    tips: Vec<(egui::Rect, String)>,
}

impl StripState {
    fn doc(&mut self) -> &mut DocStripState {
        let id = self.active_doc_id;
        self.docs.entry(id).or_default()
    }
    fn doc_for(&mut self, id: u64) -> &mut DocStripState {
        self.docs.entry(id).or_default()
    }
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
    let y = (rect.bottom() + 4.0).min((ctx.content_rect().bottom() - 72.0).max(4.0));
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
    if paths.is_empty() {
        return false;
    }
    // 같은 드롭의 두 번째 배달(런타임 OsFiles 타깃이 다음 프레임에
    // 다시 준다)은 이미 참조로 받았으니 문서로 열지 않는다. 포인터가
    // 그 사이 패널 밖으로 움직였어도 마찬가지다.
    if st.last_reference_drop.as_ref().is_some_and(|(last, at)| last.as_slice() == paths && at.elapsed() < std::time::Duration::from_millis(750)) {
        return true;
    }
    if !st.reference_open {
        return false;
    }
    // 드롭 프레임에는 포인터 위치가 비어 있거나 마지막 호버 위치와
    // 어긋날 수 있다. 칸 위면 그 칸부터, 패널 위거나 위치를 모르면
    // 첫 빈 칸부터 순서대로 채운다. 패널이 열려 있는 동안의 드롭은
    // 문서로 열지 않는다.
    let on_panel =
        pos.is_none_or(|pos| st.reference_panel_rect.is_some_and(|r| r.contains(pos)) || st.reference_rects.iter().any(|r| r.is_some_and(|r| r.contains(pos))));
    if !on_panel {
        return false;
    }
    let start = pos
        .and_then(|pos| st.reference_rects.iter().position(|r| r.is_some_and(|r| r.contains(pos))))
        .or_else(|| st.doc().references.iter().position(|r| r.is_none()))
        .unwrap_or(0);
    let mut filled = false;
    for (offset, path) in paths.iter().take(4).enumerate() {
        let slot = (start + offset) % 4;
        let Ok(bytes) = std::fs::read(path) else { continue };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "reference.png".into());
        st.doc().references[slot] = Some((name, bytes));
        filled = true;
    }
    if filled {
        st.last_reference_drop = Some((paths.to_vec(), std::time::Instant::now()));
        if let Some(job_id) = st.doc().last_job_id.clone()
            && crate::agent_status::job_state(&job_id).as_deref() == Some("marked")
        {
            let refs = st.doc().references.clone();
            let _ = crate::agent_status::attach_references(&job_id, &refs);
        }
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

/// 에이전트가 명령을 받았는지. 받으면(queued/working) 지목 체크를
/// 바로 해제한다: 다음 파일로 넘어가도 이전 지목 표시가 남아
/// 헷갈리지 않게 하기 위해서다. 완료·실패도 당연히 해제한다.
/// 실패 이유와 Retry는 작업 목록에서 계속 볼 수 있다.
fn mark_received(state: Option<&str>) -> bool {
    matches!(state, Some("queued" | "working" | "done" | "imported" | "failed" | "cancelled"))
}

fn selection_bounds(app: &PhotocraftApp) -> Option<[i32; 4]> {
    let st = app.session.active()?;
    let b = st.doc.selection.as_ref()?.content_bounds().intersect(&st.doc.bounds());
    (!b.is_empty()).then_some([b.x0, b.y0, b.x1, b.y1])
}

/// inbox에 지목 job을 만들고 참조이미지를 붙인다. jobId가 없는 성공
/// 응답은 실패로 본다: job 없이 Mark 파란 표시만 켜지면 사용자는
/// 지목된 줄 알지만 에이전트에게는 아무것도 안 간 상태가 된다.
fn create_mark_job(app: &mut PhotocraftApp, ctx: &egui::Context, shared: &Arc<Mutex<StripState>>) -> Result<(String, String), String> {
    let out = crate::menus::invoke(
        app,
        ctx,
        "edit.markForAgent",
        serde_json::json!({"agentName": "일먕이", "panelLanguage": crate::i18n::current().code(), "imageBackend": crate::agent_status::load_image_backend()}),
    )
    .map_err(|e| e.to_string())?;
    let job_id = out
        .get("jobId")
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "Mark failed: no job was created in the inbox.".to_owned())?
        .to_owned();
    let references = shared.lock().map(|mut st| st.doc().references.clone()).unwrap_or_default();
    let mut note = String::new();
    match crate::agent_status::attach_references(&job_id, &references) {
        Ok(n) if n > 0 => note += &format!(" {n} reference image(s) attached."),
        Ok(_) => {}
        Err(e) => note += &format!(" Reference images could not be attached: {e}"),
    }
    Ok((job_id, note))
}

fn mark(app: &mut PhotocraftApp, ctx: &egui::Context) {
    let doc = app.session.active().map(|st| (st.doc.id.0, st.path.clone()));
    let shared = state(ctx);
    if let (Some((id, _)), Ok(mut st)) = (&doc, shared.lock()) {
        st.active_doc_id = *id;
    }
    let (speech, speech_job_id, last_job_id, last_bounds, already_marked) = shared
        .lock()
        .map(|mut st| {
            (
                st.doc().speech_armed,
                st.doc().speech_job_id.clone(),
                st.doc().last_job_id.clone(),
                st.doc().last_job_bounds,
                st.doc().marked_doc.is_some() && st.doc().marked_doc == doc,
            )
        })
        .unwrap_or_default();
    let last_state = last_job_id.as_deref().and_then(crate::agent_status::job_state);
    // Text area만으로 만든 지목은 이미 지목된 상태다. 습관대로 Mark를
    // 또 눌러도 취소되거나 중복 지목이 생기지 않는다. 취소는 Text area
    // 버튼을 다시 누른다.
    if already_marked && !speech && speech_job_id.is_some() && speech_job_id == last_job_id && last_state.as_deref() == Some("marked") {
        app.ui.status = "Already marked. Give the text in the chat, or press Text area again to clear this mark.".into();
        app.ui.status_error = false;
        return;
    }
    // Marked 상태에서 다시 누르면 해제한다. 아직 안 집어간 지목은
    // 취소해 에이전트가 옛 지목을 처리하지 않게 한다.
    if already_marked && !speech && last_state.as_deref() == Some("marked") {
        if let Some(job_id) = &last_job_id {
            let _ = crate::agent_status::request_cancel(job_id);
        }
        if let Ok(mut st) = shared.lock() {
            st.doc().marked_doc = None;
            st.doc().last_job_id = None;
            st.doc().last_job_bounds = None;
            st.doc().speech_job_id = None;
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
        && last_state.as_deref() == Some("marked")
        && let Some(text_bounds) = selection_bounds(app)
    {
        if Some(text_bounds) == last_bounds && speech_job_id.as_deref() == Some(job_id.as_str()) {
            app.ui.status = "Text area already attached to the mark. Give the edit and the text together in the chat.".into();
            app.ui.status_error = false;
            return;
        }
        match crate::agent_status::attach_text(job_id, Some(text_bounds)) {
            Ok(()) => {
                if let Ok(mut st) = shared.lock() {
                    st.doc().speech_job_id = Some(job_id.clone());
                    st.doc().speech_pending_bounds = None;
                    st.doc().speech_pending_since = None;
                }
                app.ui.status = "Text area attached to the mark. Give the edit and the text together in the chat.".into();
                app.ui.status_error = false;
            }
            Err(e) => crate::notices::error(app, e),
        }
        return;
    }
    match create_mark_job(app, ctx, &shared) {
        Ok((job_id, mut note)) => {
            let mut attach_failed = false;
            if speech {
                // 이 지목의 선택 영역 자체가 텍스트 자리다.
                match crate::agent_status::attach_text(&job_id, selection_bounds(app)) {
                    Ok(()) => {
                        if let Ok(mut st) = shared.lock() {
                            st.doc().speech_job_id = Some(job_id.clone());
                            // Text area는 지목 한 번에 소비된다.
                            // 다음 문서 지목에 붙어 새지 않게 끈다.
                            st.doc().speech_armed = false;
                            st.doc().speech_pending_bounds = None;
                            st.doc().speech_pending_since = None;
                        }
                        note += " Text area marked: give the text in the chat. Text over a changed image: mark the edit and the text area together.";
                    }
                    Err(e) => {
                        // 붙이기에 실패하면 Text area 지정을 소비하지 않는다.
                        attach_failed = true;
                        note += &format!(" Text area could not be marked: {e}");
                    }
                }
            }
            if let Ok(mut st) = shared.lock() {
                st.doc().last_job_id = Some(job_id);
                st.doc().last_job_bounds = selection_bounds(app);
                st.doc().marked_doc = doc;
            }
            app.ui.status = format!("Marked. Tell Muse what to do in the chat.{note}");
            app.ui.status_error = attach_failed;
        }
        Err(e) => crate::notices::error(app, e),
    }
}

/// 캐릭터시트 지목: 현재 문서를 인물 입력으로 inbox에 남긴다. 선택 영역이
/// 있으면 그 영역이 인물 입력이고(inputScope=selection), 없으면 문서
/// 전체다. 배경·안 보이는 복장·표정 문구는 편집기에 입력창이 없으므로
/// 채팅으로 에이전트에게 준다. 결과는 새 문서로 열린다.
fn mark_character(app: &mut PhotocraftApp, ctx: &egui::Context) {
    let doc = app.session.active().map(|st| (st.doc.id.0, st.path.clone()));
    let shared = state(ctx);
    if let (Some((id, _)), Ok(mut st)) = (&doc, shared.lock()) {
        st.active_doc_id = *id;
    }
    let (size, body, head_to_toe, close_ups, expressions) = shared
        .lock()
        .map(|st| {
            (
                if matches!(st.character_size, 4 | 8 | 16) { st.character_size } else { 16 },
                if matches!(st.character_body.as_str(), "short" | "regular" | "tall") { st.character_body.clone() } else { "regular".into() },
                st.character_head_to_toe,
                st.character_close_ups,
                st.character_expressions,
            )
        })
        .unwrap_or((16, "regular".into(), false, false, false));
    let params = serde_json::json!({
        "agentName": "일먕이",
        "panelLanguage": crate::i18n::current().code(),
        "imageBackend": crate::agent_status::load_image_backend(),
        "kind": "character_sheet",
        "characterSheet": {
            "size": size,
            "body": body,
            "headToToe": head_to_toe,
            "closeUps": close_ups,
            "expressions": expressions && close_ups,
        },
    });
    match crate::menus::invoke(app, ctx, "edit.markForAgent", params) {
        Ok(out) => {
            if let Ok(mut st) = shared.lock() {
                st.doc().character_marked_doc = doc;
                st.doc().character_job_id = out.get("jobId").and_then(serde_json::Value::as_str).map(str::to_owned);
                st.character_open = false;
            }
            app.ui.status = "Character marked. Tell Muse the background, unseen clothing or expressions in the chat, or just ask for the sheet.".into();
            app.ui.status_error = false;
        }
        Err(e) => crate::notices::error(app, e),
    }
}

/// 팝업 패널 위에서 굴린 휠이 캔버스까지 스크롤하지 않게, 본문을
/// 그리기 전에 그 프레임의 휠 이벤트를 걷어낸다. 선택 목록은 팝업
/// 안에 펼쳐 보여 스크롤 자체가 필요 없다.
pub fn block_popup_wheel(ctx: &egui::Context) {
    let block = state(ctx)
        .lock()
        .map(|st| {
            (st.comfy_open || st.reference_open || st.character_open)
                && st.panel_rect.is_some_and(|r| ctx.pointer_latest_pos().is_some_and(|pos| r.contains(pos)))
        })
        .unwrap_or(false);
    if block {
        ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::MouseWheel { .. })));
    }
}

/// Next file 단축키(Alt+N). 아이콘 열이 숨은 상태에서도 동작하게
/// 본문을 그리기 전에 따로 받는다.
pub fn next_file_shortcut(app: &mut PhotocraftApp, ctx: &egui::Context) {
    if !ctx.egui_wants_keyboard_input() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::ALT, egui::Key::N)) {
        open_next_file(app);
    }
}

/// Ctrl+0(Fit on Screen)을 편집기 전체에서 받는다. 캔버스 포커스가
/// 패널에 있어도 동작해야 한다. 텍스트 입력 중에는 글자라 건드리지
/// 않는다. 웹뷰 채팅에 포커스가 있으면 키가 편집기에 오지 않으므로,
/// 편집기를 한 번 클릭하면 포커스가 돌아온다 (muse_panel 규칙).
pub fn fit_on_screen_shortcut(app: &mut PhotocraftApp, ctx: &egui::Context) {
    if !ctx.egui_wants_keyboard_input() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Num0)) {
        let _ = crate::menus::invoke(app, ctx, "view.fitOnScreen", serde_json::json!({}));
    }
}

/// 팝업 패널 배경: 바탕과 구분되는 회색.
fn popup_frame(style: &egui::Style) -> egui::Frame {
    egui::Frame::popup(style).fill(egui::Color32::from_rgb(0x4A, 0x4A, 0x52)).stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(0x8A, 0x8A, 0x94)))
}

/// 팝업 위치: 아이콘 열의 왼쪽으로 열고, 화면 안에 다 들어오게 잡는다.
/// 오른쪽 패널·웹뷰에 가리지 않는다.
fn popup_pos(ctx: &egui::Context, column: egui::Rect, width: f32, height: f32, anchor_y: f32) -> egui::Pos2 {
    let screen = ctx.content_rect();
    let x = (column.left() - width - 8.0).max(screen.left() + 4.0);
    let y = anchor_y.clamp(screen.top() + 4.0, (screen.bottom() - height - 4.0).max(screen.top() + 4.0));
    egui::pos2(x, y)
}

#[derive(Clone, Copy)]
enum AgentIcon {
    Mark,
    Text,
    Character,
    Reference,
    Next,
    Comfy,
    Connect,
    KoFi,
    YouTube,
}

/// 열 아이콘 하나를 그린다. 기존 패널 아이콘처럼 선 아이콘이고,
/// Mark만 우리 코랄 C다. 켜진 상태(파란 바탕)에서는 흰색으로 그린다.
fn draw_agent_icon(ui: &egui::Ui, rect: egui::Rect, icon: AgentIcon, color: egui::Color32, ref_count: usize) {
    let painter = ui.painter();
    let c = rect.center();
    let stroke = egui::Stroke::new(1.6, color);
    match icon {
        AgentIcon::Mark => {
            // C 모양: 오른쪽이 열린 굵은 호 + 커서 화살표.
            let r = 8.0;
            let points: Vec<egui::Pos2> = (0..=32)
                .map(|i| {
                    let a = std::f32::consts::FRAC_PI_4 + (i as f32 / 32.0) * std::f32::consts::TAU * 0.75;
                    c + egui::vec2(r * a.cos(), r * a.sin())
                })
                .collect();
            painter.add(egui::Shape::line(points, egui::Stroke::new(3.6, color)));
            let tip = c + egui::vec2(3.0, 2.0);
            let cursor = vec![tip, tip + egui::vec2(0.0, 9.0), tip + egui::vec2(2.6, 6.4), tip + egui::vec2(6.8, 6.4)];
            painter.add(egui::Shape::convex_polygon(cursor, egui::Color32::WHITE, egui::Stroke::new(0.8, egui::Color32::BLACK)));
        }
        AgentIcon::Text => {
            // 글자가 들어갈 자리: 점선 느낌의 상자 + T.
            let box_rect = egui::Rect::from_center_size(c, egui::vec2(17.0, 13.0));
            painter.rect_stroke(box_rect, 1.0, stroke, egui::StrokeKind::Inside);
            painter.text(c, egui::Align2::CENTER_CENTER, "T", egui::FontId::proportional(11.0), color);
        }
        AgentIcon::Character => {
            // 인물: 머리 원 + 어깨 호.
            painter.circle_stroke(c + egui::vec2(0.0, -4.5), 3.6, stroke);
            let points: Vec<egui::Pos2> = (0..=20)
                .map(|i| {
                    let a = std::f32::consts::PI + (i as f32 / 20.0) * std::f32::consts::PI;
                    c + egui::vec2(7.5 * a.cos(), 8.5 + 7.0 * a.sin())
                })
                .collect();
            painter.add(egui::Shape::line(points, stroke));
        }
        AgentIcon::Reference => {
            let box_rect = egui::Rect::from_center_size(c, egui::vec2(17.0, 14.0));
            painter.rect_stroke(box_rect, 1.0, stroke, egui::StrokeKind::Inside);
            painter.circle_stroke(c + egui::vec2(-4.0, -3.0), 2.0, stroke);
            let base = box_rect.bottom() - 1.0;
            painter.add(egui::Shape::line(
                vec![
                    egui::pos2(box_rect.left() + 1.0, base),
                    egui::pos2(c.x - 1.0, c.y + 1.0),
                    egui::pos2(c.x + 3.0, base - 3.0),
                    egui::pos2(box_rect.right() - 1.0, base),
                ],
                stroke,
            ));
            if ref_count > 0 {
                let badge = rect.right_top() + egui::vec2(-7.0, 7.0);
                painter.circle_filled(badge, 6.0, egui::Color32::from_rgb(0x1E, 0x6F, 0xD9));
                painter.text(badge, egui::Align2::CENTER_CENTER, ref_count.to_string(), egui::FontId::proportional(9.0), egui::Color32::WHITE);
            }
        }
        AgentIcon::Next => {
            // 다음 파일: 문서 + 오른쪽 화살표.
            let doc = egui::Rect::from_center_size(c + egui::vec2(-2.0, 0.0), egui::vec2(12.0, 15.0));
            painter.rect_stroke(doc, 1.0, stroke, egui::StrokeKind::Inside);
            let y = c.y;
            painter.add(egui::Shape::line(vec![egui::pos2(c.x + 1.0, y), egui::pos2(c.x + 9.0, y)], stroke));
            painter.add(egui::Shape::line(vec![egui::pos2(c.x + 5.5, y - 3.5), egui::pos2(c.x + 9.0, y), egui::pos2(c.x + 5.5, y + 3.5)], stroke));
        }
        AgentIcon::Comfy => {
            // 설정 슬라이더 세 줄.
            for (i, knob) in [-4.0_f32, 3.0, -1.0].iter().enumerate() {
                let y = c.y - 6.0 + i as f32 * 6.0;
                painter.add(egui::Shape::line(vec![egui::pos2(c.x - 8.0, y), egui::pos2(c.x + 8.0, y)], stroke));
                painter.circle_filled(egui::pos2(c.x + knob, y), 2.4, color);
            }
        }
        AgentIcon::Connect => {
            // 연결: 두 노드를 잇는 선. ref_count는 상태점이다
            // (1=연결됨 초록, 2=브릿지 오류 빨강, 0=대기 회색).
            let a = c + egui::vec2(-7.0, 6.0);
            let b = c + egui::vec2(7.0, -6.0);
            painter.line_segment([a, b], stroke);
            painter.circle_stroke(a, 3.4, stroke);
            painter.circle_stroke(b, 3.4, stroke);
            let dot = match ref_count {
                1 => egui::Color32::from_rgb(0x35, 0xC7, 0x59),
                2 => egui::Color32::from_rgb(0xE6, 0x21, 0x17),
                _ => egui::Color32::from_rgb(0x8A, 0x8A, 0x94),
            };
            painter.circle_filled(rect.right_top() + egui::vec2(-7.0, 7.0), 3.5, dot);
        }
        AgentIcon::KoFi => {
            // 파란 바탕에 흰 컵: 컵 몸통 + 손잡이 + 받침.
            let cup = egui::Rect::from_center_size(c + egui::vec2(-1.5, -1.0), egui::vec2(11.0, 9.0));
            painter.rect_filled(cup, 1.5, color);
            painter.circle_stroke(c + egui::vec2(5.5, -1.0), 3.2, egui::Stroke::new(1.8, color));
            painter.hline((c.x - 8.0)..=(c.x + 7.0), c.y + 7.0, egui::Stroke::new(1.8, color));
        }
        AgentIcon::YouTube => {
            // 빨간 바탕에 흰 재생 삼각형 (바탕은 버튼 쪽에서 칠한다).
            let tri = vec![c + egui::vec2(-3.5, -5.0), c + egui::vec2(-3.5, 5.0), c + egui::vec2(5.5, 0.0)];
            painter.add(egui::Shape::convex_polygon(tri, color, egui::Stroke::NONE));
        }
    }
}

/// 아이콘 열 폭 그대로의 버튼 하나. 켜짐은 파란 바탕, 팝업이 열린
/// 상태는 옅은 바탕, 호버는 그보다 옅게 보인다.
fn icon_button(ui: &mut egui::Ui, width: f32, cell: f32, enabled: bool, active: bool, open: bool) -> egui::Response {
    let sense = if enabled { egui::Sense::click() } else { egui::Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, cell), sense);
    let bg = if active {
        Some(egui::Color32::from_rgb(0x1E, 0x6F, 0xD9))
    } else if open {
        Some(egui::Color32::from_rgb(0x3D, 0x4A, 0x5C))
    } else if enabled && resp.hovered() {
        Some(egui::Color32::from_rgb(0x3A, 0x3A, 0x40))
    } else {
        None
    };
    if let Some(bg) = bg {
        ui.painter().rect_filled(rect.shrink2(egui::vec2(2.0, 1.0)), 4.0, bg);
    }
    resp
}

/// Text area 버튼을 눌렀을 때 할 일. 표시 전이는 이 결정 하나로 정해진다.
/// - 영역이 확정돼 있으면 그 자리로 바로 지목한다 (Mark를 또 누를 필요 없음).
/// - 영역이 없으면 켜 두고 선택이 확정되는 순간 지목한다. 다시 누르면 취소.
/// - 편집+텍스트로 붙은 상태(armed + speech_job)에서 다시 누르면 텍스트만 뗀다.
/// - 텍스트만 지목된 상태(!armed + speech_job)에서 다시 누르면 지목을 취소한다.
#[derive(Debug, PartialEq, Eq)]
enum TextAreaClick {
    Arm,
    Disarm,
    MarkNow,
    DetachText,
    ClearTextMark,
}

fn text_area_click(armed: bool, has_selection: bool, has_speech_job: bool) -> TextAreaClick {
    match (armed, has_speech_job) {
        (true, true) => TextAreaClick::DetachText,
        (true, false) => TextAreaClick::Disarm,
        (false, true) => TextAreaClick::ClearTextMark,
        (false, false) if has_selection => TextAreaClick::MarkNow,
        (false, false) => TextAreaClick::Arm,
    }
}

/// 확정된 텍스트 자리로 지목한다. 같은 문서에 아직 안 집어간 편집 지목이
/// 있으면 새 job을 만들지 않고 그 지목에 붙인다 (편집+텍스트 합집합,
/// 두 버튼 다 파란색). 없으면 textBounds가 실린 새 지목을 만들고
/// Text area는 소비돼 꺼지고 Mark만 파랗게 남는다 (텍스트만 지목).
/// 실패하면 지정을 소비하지 않아 표시와 선택이 남는다.
fn mark_text_area(app: &mut PhotocraftApp, ctx: &egui::Context, shared: &Arc<Mutex<StripState>>, text_bounds: [i32; 4]) {
    let doc = app.session.active().map(|st| (st.doc.id.0, st.path.clone()));
    let (last_job_id, last_bounds, already_marked) = shared
        .lock()
        .map(|mut st| (st.doc().last_job_id.clone(), st.doc().last_job_bounds, st.doc().marked_doc.is_some() && st.doc().marked_doc == doc))
        .unwrap_or_default();
    if already_marked
        && let Some(job_id) = &last_job_id
        && crate::agent_status::job_state(job_id).as_deref() == Some("marked")
        && Some(text_bounds) != last_bounds
    {
        match crate::agent_status::attach_text(job_id, Some(text_bounds)) {
            Ok(()) => {
                if let Ok(mut st) = shared.lock() {
                    st.doc().speech_armed = true;
                    st.doc().speech_job_id = Some(job_id.clone());
                    st.doc().speech_pending_bounds = None;
                    st.doc().speech_pending_since = None;
                }
                app.ui.status = "Text area attached to the mark. Give the edit and the text together in the chat.".into();
                app.ui.status_error = false;
            }
            Err(e) => crate::notices::error(app, e),
        }
        return;
    }
    match create_mark_job(app, ctx, shared) {
        Ok((job_id, note)) => match crate::agent_status::attach_text(&job_id, Some(text_bounds)) {
            Ok(()) => {
                if let Ok(mut st) = shared.lock() {
                    st.doc().marked_doc = doc;
                    st.doc().last_job_id = Some(job_id.clone());
                    st.doc().last_job_bounds = selection_bounds(app);
                    st.doc().speech_job_id = Some(job_id);
                    // Text area는 지목 한 번에 소비된다.
                    st.doc().speech_armed = false;
                    st.doc().speech_pending_bounds = None;
                    st.doc().speech_pending_since = None;
                }
                app.ui.status = format!("Text area marked. Give the text in the chat.{note}");
                app.ui.status_error = false;
            }
            Err(e) => {
                // job은 생겼지만 textBounds가 안 실렸다. 지정을 소비하지
                // 않고 오류를 그대로 보여준다.
                if let Ok(mut st) = shared.lock() {
                    st.doc().marked_doc = doc;
                    st.doc().last_job_id = Some(job_id);
                    st.doc().last_job_bounds = selection_bounds(app);
                }
                crate::notices::error(app, format!("Text area could not be marked: {e}"));
            }
        },
        Err(e) => crate::notices::error(app, e),
    }
}

/// Text area 버튼. 영역을 선택해 둔 상태면 그 자리로 바로 지목되고,
/// 영역이 없으면 켜 둔 채 선택이 확정되는 순간 지목된다
/// (show_in_column이 선택 안정을 보고 mark_text_area를 부른다).
fn toggle_text_area(app: &mut PhotocraftApp, ctx: &egui::Context, shared: &Arc<Mutex<StripState>>) {
    let (armed, speech_job_id, last_job_id) =
        shared.lock().map(|mut st| (st.doc().speech_armed, st.doc().speech_job_id.clone(), st.doc().last_job_id.clone())).unwrap_or_default();
    let speech_job_active = speech_job_id.as_deref().and_then(crate::agent_status::job_state).as_deref() == Some("marked");
    match text_area_click(armed, selection_bounds(app).is_some(), speech_job_active) {
        TextAreaClick::MarkNow => {
            if let Some(bounds) = selection_bounds(app) {
                mark_text_area(app, ctx, shared, bounds);
            }
        }
        TextAreaClick::Arm => {
            if let Ok(mut st) = shared.lock() {
                st.doc().speech_armed = true;
                st.doc().speech_pending_bounds = None;
                st.doc().speech_pending_since = None;
            }
            app.ui.status = "Text area on. Select where the text goes and it is marked right away; give the text in the chat.".into();
            app.ui.status_error = false;
        }
        TextAreaClick::Disarm => {
            if let Ok(mut st) = shared.lock() {
                st.doc().speech_armed = false;
                st.doc().speech_pending_bounds = None;
                st.doc().speech_pending_since = None;
            }
            app.ui.status = "Text area off.".into();
            app.ui.status_error = false;
        }
        TextAreaClick::DetachText => {
            if let Some(job_id) = &speech_job_id {
                let _ = crate::agent_status::detach_text(job_id);
            }
            if let Ok(mut st) = shared.lock() {
                st.doc().speech_armed = false;
                st.doc().speech_job_id = None;
                st.doc().speech_pending_bounds = None;
                st.doc().speech_pending_since = None;
            }
            app.ui.status = "Text area detached. The edit mark stays.".into();
            app.ui.status_error = false;
        }
        TextAreaClick::ClearTextMark => {
            if let Some(job_id) = &speech_job_id {
                let _ = crate::agent_status::request_cancel(job_id);
            }
            if let Ok(mut st) = shared.lock() {
                if speech_job_id == last_job_id {
                    st.doc().marked_doc = None;
                    st.doc().last_job_id = None;
                    st.doc().last_job_bounds = None;
                }
                st.doc().speech_job_id = None;
            }
            app.ui.status = "Text mark cleared.".into();
            app.ui.status_error = false;
        }
    }
}

/// 아홉 버튼을 기존 아이콘 열 안에 그린다. `column`은 도크가 배치한
/// 열 rect, `icons_bottom`은 기존 아이콘들이 끝나는 y, `cell`은 기존
/// 아이콘 셀 높이다. 열이 펼쳐진 상태(iconic 아님)에서는 열 아래쪽
/// 왼쪽에 같은 아이콘 폭으로 쌓아 버튼이 사라지지 않게 한다.
pub fn show_in_column(app: &mut PhotocraftApp, ui: &mut egui::Ui, column: egui::Rect, icons_bottom: f32, cell: f32, iconic: bool) {
    // 브릿지 서버는 편집기와 함께 뜬다 (127.0.0.1 전용). 한 번만 시작한다.
    crate::agent_bridge::ensure_started();
    let ctx = ui.ctx().clone();
    let shared = state(&ctx);
    let active = app.session.active().map(|st| (st.doc.id.0, st.path.clone()));
    let (marked, character_marked, speech_armed_now) = {
        let Ok(mut st) = shared.lock() else { return };
        if let Some((id, _)) = &active {
            st.active_doc_id = *id;
        }
        // 에이전트가 명령을 받으면(queued/working) 지목 체크를 바로
        // 해제한다. 완료를 기다리면 다음 파일로 넘어가도 이전 지목
        // 표시가 남아 헷갈린다. Text area와 Character도 같은 규칙이다.
        // 모든 문서의 지목을 확인한다: 다른 탭으로 넘어가 있어도
        // 에이전트가 받은 지목의 체크는 풀려야 한다.
        let any_marked = st.docs.values().any(|d| d.marked_doc.is_some() || d.speech_job_id.is_some() || d.character_job_id.is_some());
        if any_marked {
            let due = st.mark_checked_at.is_none_or(|at| at.elapsed() >= std::time::Duration::from_millis(700));
            if due {
                st.mark_checked_at = Some(std::time::Instant::now());
                let received = |job: &Option<String>| mark_received(job.as_deref().and_then(crate::agent_status::job_state).as_deref());
                for doc_state in st.docs.values_mut() {
                    if received(&doc_state.last_job_id) {
                        doc_state.marked_doc = None;
                        doc_state.last_job_id = None;
                        doc_state.last_job_bounds = None;
                    }
                    if received(&doc_state.speech_job_id) {
                        doc_state.speech_armed = false;
                        doc_state.speech_job_id = None;
                    }
                    if received(&doc_state.character_job_id) {
                        doc_state.character_marked_doc = None;
                        doc_state.character_job_id = None;
                    }
                }
            }
        }
        (st.doc().marked_doc.is_some(), st.doc().character_job_id.is_some(), st.doc().speech_job_id.is_some())
    };
    if marked || character_marked || speech_armed_now {
        // 에이전트가 받는 순간 표시를 끄게 주기적으로 다시 그린다.
        ctx.request_repaint_after(std::time::Duration::from_millis(700));
    }
    // Text area를 먼저 켠 경우: 선택이 확정되는 순간 그 자리로 바로
    // 지목한다. 드래그 중(포인터 눌림)에는 만들지 않고, 선택이 잠시
    // 안정된 뒤에 만든다. 영역 없는 단순 클릭만으로 빈 지목이 생기지 않는다.
    let pending_text_bounds = {
        let armed_waiting = shared.lock().map(|mut st| st.doc().speech_armed && st.doc().speech_job_id.is_none()).unwrap_or(false);
        if armed_waiting {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
            let pointer_down = ctx.input(|i| i.pointer.any_down());
            match (selection_bounds(app), pointer_down) {
                (Some(bounds), false) => {
                    let settled = shared
                        .lock()
                        .map(|mut st| {
                            if st.doc().speech_pending_bounds == Some(bounds) {
                                st.doc().speech_pending_since.is_some_and(|at| at.elapsed() >= std::time::Duration::from_millis(700))
                            } else {
                                st.doc().speech_pending_bounds = Some(bounds);
                                st.doc().speech_pending_since = Some(std::time::Instant::now());
                                false
                            }
                        })
                        .unwrap_or(false);
                    settled.then_some(bounds)
                }
                _ => {
                    if let Ok(mut st) = shared.lock() {
                        st.doc().speech_pending_bounds = None;
                        st.doc().speech_pending_since = None;
                    }
                    None
                }
            }
        } else {
            None
        }
    };
    if let Some(bounds) = pending_text_bounds {
        mark_text_area(app, &ctx, &shared, bounds);
    }
    let has_doc = active.is_some();
    let (ref_count, reference_open, speech_armed, comfy_open, character_open, bridge_open) = shared
        .lock()
        .map(|mut st| {
            (
                st.doc().references.iter().filter(|r| r.is_some()).count(),
                st.reference_open,
                st.doc().speech_armed,
                st.comfy_open,
                st.character_open,
                st.bridge_open,
            )
        })
        .unwrap_or_default();

    let width = if iconic { column.width() } else { 40.0 };
    // 아홉 셀 높이를 열 안에 다 넣는다. 열 아래로 넘치면 위로 당겨,
    // 마지막 아이콘 밑이 잘리지 않게 한다.
    let top = if iconic { icons_bottom + 10.0 } else { column.bottom() - cell * 9.0 - 8.0 }.min(column.bottom() - cell * 9.0).max(column.top());
    let area = egui::Rect::from_min_size(egui::pos2(column.left(), top), egui::vec2(width, cell * 9.0));
    if !iconic {
        ui.painter().rect_filled(area, 4.0, ui.visuals().panel_fill);
    }
    // 기존 아이콘들과의 구분선 (아이콘 그룹 사이 구분과 같은 자리).
    ui.painter().hline((area.left() + 6.0)..=(area.right() - 6.0), top - 5.0, ui.visuals().widgets.noninteractive.bg_stroke);

    let ink = egui::Color32::from_rgb(0xD8, 0xD8, 0xDE);
    let dim = egui::Color32::from_rgb(0x6A, 0x6A, 0x72);
    let mut ref_anchor = area.top();
    let mut comfy_anchor = area.top();
    let mut character_anchor = area.top();
    let mut bridge_anchor = area.top();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area).layout(egui::Layout::top_down(egui::Align::Center)));
    // 버튼 사이 간격이 있으면 아홉 셀이 영역을 넘쳐 마지막 아이콘
    // 밑이 클립에 잘린다. 기존 아이콘 열처럼 붙인다.
    child.spacing_mut().item_spacing = egui::Vec2::ZERO;
    child.set_clip_rect(area.intersect(column));

    // Mark: 평소 코랄 C, 지목되면 파란 바탕. 다시 누르면 해제.
    let mark_resp = icon_button(&mut child, width, cell, has_doc, marked, false);
    draw_agent_icon(
        &child,
        mark_resp.rect,
        AgentIcon::Mark,
        if marked {
            egui::Color32::WHITE
        } else if has_doc {
            egui::Color32::from_rgb(0xFF, 0x6B, 0x57)
        } else {
            dim
        },
        0,
    );
    register_tip(
        &ctx,
        mark_resp.rect,
        "Mark for AI
Mark the selected area for Muse. Give the instruction in the chat. Click again while Marked to clear.",
    );
    if mark_resp.clicked() {
        mark(app, &ctx);
    }

    // 텍스트 위치: 글자를 넣을 자리·크기 지정이다. 말풍선 그림이 아니다.
    let text_resp = icon_button(&mut child, width, cell, has_doc, speech_armed, false);
    draw_agent_icon(
        &child,
        text_resp.rect,
        AgentIcon::Text,
        if speech_armed {
            egui::Color32::WHITE
        } else if has_doc {
            ink
        } else {
            dim
        },
        0,
    );
    register_tip(
        &ctx,
        text_resp.rect,
        "Text area\nSelect where the text goes (place and size), then press this: the place is marked right away, no Mark press needed. Or turn this on first and select; it marks when the selection settles. Give the text in the chat. Press again to clear. It only marks the place; no speech bubble is drawn unless you ask for one.",
    );
    if text_resp.clicked() {
        toggle_text_area(app, &ctx, &shared);
    }

    // 캐릭터시트: 누르면 선택 패널이 열리고, Mark character로 지목한다.
    let character_resp = icon_button(&mut child, width, cell, has_doc, character_marked, character_open);
    draw_agent_icon(
        &child,
        character_resp.rect,
        AgentIcon::Character,
        if character_marked {
            egui::Color32::WHITE
        } else if has_doc {
            ink
        } else {
            dim
        },
        0,
    );
    register_tip(
        &ctx,
        character_resp.rect,
        "Character\nMake a character sheet (front, three-quarter, side and back) from this person. Select the person first, or the whole document is used. Background, unseen clothing and expressions go in the chat. While marked, open this panel to clear the mark.",
    );
    character_anchor = character_resp.rect.top();
    if character_resp.clicked() && has_doc {
        if let Ok(mut st) = shared.lock() {
            st.character_open = !st.character_open;
            if st.character_open {
                st.reference_open = false;
                st.comfy_open = false;
                st.bridge_open = false;
            }
        }
    }

    // 참조이미지: 누르면 열 왼쪽으로 image1..image4 네 칸 패널이 열린다.
    let ref_resp = icon_button(&mut child, width, cell, true, false, reference_open);
    draw_agent_icon(&child, ref_resp.rect, AgentIcon::Reference, ink, ref_count);
    register_tip(&ctx, ref_resp.rect, "Ref image\nReference images image1 to image4. Click to open the panel, then load or drop an image into each slot.");
    ref_anchor = ref_resp.rect.top();
    if ref_resp.clicked()
        && let Ok(mut st) = shared.lock()
    {
        st.reference_open = !st.reference_open;
        if st.reference_open {
            st.comfy_open = false;
            st.character_open = false;
        }
    }

    let next_resp = icon_button(&mut child, width, cell, has_doc, false, false);
    draw_agent_icon(&child, next_resp.rect, AgentIcon::Next, if has_doc { ink } else { dim }, 0);
    register_tip(&ctx, next_resp.rect, "Next file\nOpen the next image in this folder (Alt+N). The previous job keeps running.");
    if next_resp.clicked() {
        open_next_file(app);
    }

    let comfy_resp = icon_button(&mut child, width, cell, true, false, comfy_open);
    draw_agent_icon(&child, comfy_resp.rect, AgentIcon::Comfy, ink, 0);
    register_tip(&ctx, comfy_resp.rect, "Comfy settings\nComfyUI settings: model, LoRA and sampler.");
    comfy_anchor = comfy_resp.rect.top();
    if comfy_resp.clicked() {
        let opening = shared.lock().map(|st| !st.comfy_open).unwrap_or(false);
        if opening {
            load_comfy_state(&shared);
        }
        if let Ok(mut st) = shared.lock() {
            st.comfy_open = !st.comfy_open;
            if st.comfy_open {
                st.reference_open = false;
                st.character_open = false;
                st.bridge_open = false;
            }
        }
    }

    // Agent connect: 숫자 페어링 패널. 연결 상태점이 같이 보인다.
    let bridge = crate::agent_bridge::snapshot();
    let bridge_status = if bridge.error.is_some() {
        2
    } else if bridge.agent_name.is_some() {
        1
    } else {
        0
    };
    let connect_resp = icon_button(&mut child, width, cell, true, false, bridge_open);
    draw_agent_icon(&child, connect_resp.rect, AgentIcon::Connect, ink, bridge_status);
    register_tip(
        &ctx,
        connect_resp.rect,
        "Agent connect\nPair an agent with a 6-digit code. The agent can then see marked jobs, claim them and send results back.",
    );
    bridge_anchor = connect_resp.rect.top();
    if connect_resp.clicked()
        && let Ok(mut st) = shared.lock()
    {
        st.bridge_open = !st.bridge_open;
        if st.bridge_open {
            st.reference_open = false;
            st.comfy_open = false;
            st.character_open = false;
        }
    }

    // Ko-fi: 파란 버튼. 누르면 후원 페이지가 브라우저로 열린다.
    let kofi_resp = icon_button(&mut child, width, cell, true, false, false);
    child.painter().rect_filled(kofi_resp.rect.shrink2(egui::vec2(5.0, 4.0)), 5.0, egui::Color32::from_rgb(0x1E, 0x6F, 0xD9));
    draw_agent_icon(&child, kofi_resp.rect, AgentIcon::KoFi, egui::Color32::WHITE, 0);
    register_tip(&ctx, kofi_resp.rect, "Ko-fi\nSupport Janmang Muse Lab on Ko-fi.");
    if kofi_resp.clicked() {
        crate::links::open(app, &ctx, crate::links::KO_FI);
    }

    // YouTube: 빨간 버튼. 누르면 채널이 브라우저로 열린다.
    let youtube_resp = icon_button(&mut child, width, cell, true, false, false);
    child.painter().rect_filled(youtube_resp.rect.shrink2(egui::vec2(5.0, 5.0)), 5.0, egui::Color32::from_rgb(0xE6, 0x21, 0x17));
    draw_agent_icon(&child, youtube_resp.rect, AgentIcon::YouTube, egui::Color32::WHITE, 0);
    register_tip(&ctx, youtube_resp.rect, "YouTube\nWatch Janmang Muse Lab on YouTube.");
    if youtube_resp.clicked() {
        crate::links::open(app, &ctx, crate::links::YOUTUBE);
    }

    let (comfy_open, reference_open, character_open, bridge_open) =
        shared.lock().map(|st| (st.comfy_open, st.reference_open, st.character_open, st.bridge_open)).unwrap_or_default();
    if bridge_open {
        show_bridge_panel(&ctx, column, bridge_anchor);
    }
    if character_open && !bridge_open {
        show_character_panel(app, &ctx, column, character_anchor);
    }
    if comfy_open && !character_open && !bridge_open {
        show_comfy_panel(&ctx, column, comfy_anchor);
    }
    if reference_open && !comfy_open && !character_open && !bridge_open {
        show_reference_panel(app, &ctx, column, ref_anchor);
    } else if let Ok(mut st) = shared.lock() {
        st.reference_rects = [None; 4];
        st.reference_panel_rect = None;
    }
}

/// 저장된 comfy-settings.json을 처음 열 때 한 번 읽어 화면에 반영한다.
/// 없으면 기본값(Ideogram, euler, Default scheduler, 12 steps)이다.
fn load_comfy_state(shared: &Arc<Mutex<StripState>>) {
    let Ok(mut st) = shared.lock() else { return };
    if st.comfy_loaded {
        return;
    }
    st.comfy_loaded = true;
    st.comfy_model = "ideogram".into();
    st.comfy_text_encoder = "int8".into();
    st.comfy_sampler = "euler".into();
    st.comfy_scheduler = "default".into();
    st.comfy_steps = 12;
    let Some(value) = crate::agent_status::load_comfy_settings() else { return };
    if let Some(model) = value.get("backend").and_then(serde_json::Value::as_str)
        && matches!(model, "ideogram" | "minimax")
    {
        st.comfy_model = model.to_owned();
    }
    let loras: Vec<&str> =
        value.get("loras").and_then(serde_json::Value::as_array).map(|items| items.iter().filter_map(serde_json::Value::as_str).collect()).unwrap_or_default();
    st.comfy_dmd = value.get("dmdLora").and_then(serde_json::Value::as_bool).unwrap_or_else(|| loras.contains(&"dmd"));
    st.comfy_skin = value.get("skinLora").and_then(serde_json::Value::as_bool).unwrap_or_else(|| loras.contains(&"skin"));
    st.comfy_minimax_fast = value.get("minimaxFastLora").and_then(serde_json::Value::as_bool).unwrap_or_else(|| loras.contains(&"minimax-fast"));
    if let Some(encoder) = value.get("minimaxTextEncoder").and_then(serde_json::Value::as_str)
        && matches!(encoder, "int8" | "w4a8")
    {
        st.comfy_text_encoder = encoder.to_owned();
    }
    if let Some(sampler) = value.get("sampler").and_then(serde_json::Value::as_str)
        && SAMPLERS.contains(&sampler)
    {
        st.comfy_sampler = sampler.to_owned();
    }
    if let Some(scheduler) = value.get("scheduler").and_then(serde_json::Value::as_str) {
        // 옛 저장값 "simple"은 기본값과 같아 "default"로 접는다.
        let scheduler = if scheduler == "simple" { "default" } else { scheduler };
        if SCHEDULERS.contains(&scheduler) {
            st.comfy_scheduler = scheduler.to_owned();
        }
    }
    if let Some(steps) = value.get("steps").and_then(serde_json::Value::as_u64) {
        st.comfy_steps = (steps as u32).clamp(2, 30);
    }
    st.comfy_steps_before = value.get("stepsBeforeTwoStep").and_then(serde_json::Value::as_u64).map(|v| (v as u32).clamp(2, 30));
    let active = two_step_active(&st);
    if active && st.comfy_steps == 2 && st.comfy_steps_before.is_none() {
        st.comfy_steps_before = Some(model_default_steps(&st.comfy_model));
    }
    let (mut steps, mut before) = (st.comfy_steps, st.comfy_steps_before);
    apply_two_step(&mut steps, &mut before, active);
    st.comfy_steps = steps;
    st.comfy_steps_before = before;
}

fn two_step_active(st: &StripState) -> bool {
    if st.comfy_model == "minimax" { st.comfy_minimax_fast } else { st.comfy_dmd }
}

fn sync_two_step(st: &mut StripState) {
    let active = two_step_active(st);
    let (mut steps, mut before) = (st.comfy_steps, st.comfy_steps_before);
    apply_two_step(&mut steps, &mut before, active);
    st.comfy_steps = steps;
    st.comfy_steps_before = before;
}

/// Agent connect 패널: 6자리 페어링 코드와 연결 상태.
/// 코드는 10분 유효하고 한 번 쓰면 새 코드로 바뀐다.
fn show_bridge_panel(ctx: &egui::Context, column: egui::Rect, anchor_y: f32) {
    let shared = state(ctx);
    let width = 300.0;
    let height = shared.lock().map(|st| st.bridge_panel_height).unwrap_or(0.0).max(470.0);
    let pos = popup_pos(ctx, column, width, height, anchor_y);
    let bridge = crate::agent_bridge::snapshot();
    // 코드 만료 카운트다운과 연결 상태가 살아 있게 다시 그린다.
    ctx.request_repaint_after(std::time::Duration::from_secs(1));
    let now_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let mut new_code = false;
    let mut disconnect = false;
    let area = egui::Area::new(egui::Id::unique("photojanmang-bridge-panel")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx, |ui| {
        popup_frame(ui.style()).show(ui, |ui| {
            ui.set_width(width - 16.0);
            ui.label(egui::RichText::new("Agent connect").strong());
            if let Some(error) = &bridge.error {
                ui.label(egui::RichText::new(error).color(egui::Color32::from_rgb(0xFF, 0x8A, 0x7A)).small());
            } else if bridge.listening {
                ui.label(egui::RichText::new(format!("Bridge listening on 127.0.0.1:{}", bridge.port)).weak().small());
            } else {
                ui.label(egui::RichText::new("Bridge starting...").weak().small());
            }
            ui.add_space(6.0);
            match &bridge.agent_name {
                Some(name) => {
                    ui.label(egui::RichText::new(format!("Connected: {name}")).color(egui::Color32::from_rgb(0x35, 0xC7, 0x59)).strong());
                    if ui.button("Disconnect").clicked() {
                        disconnect = true;
                    }
                    ui.label(egui::RichText::new("Pair another agent with the code below. It replaces this connection.").weak().small());
                }
                None => {
                    ui.label("Not connected yet.");
                }
            }
            ui.add_space(8.0);
            ui.label("Pairing code");
            let spaced: Vec<String> = bridge.pair_code.chars().map(|c| c.to_string()).collect();
            ui.label(egui::RichText::new(spaced.join(" ")).monospace().size(34.0).strong());
            let remain_s = bridge.pair_expires_at_ms.saturating_sub(now_ms) / 1000;
            ui.label(egui::RichText::new(format!("Give this code to your agent. It works once and expires in {}:{:02}.", remain_s / 60, remain_s % 60)).weak().small());
            if ui.button("New code").clicked() {
                new_code = true;
            }
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new("After pairing, the agent can see marked jobs, claim them, report progress and send results back. The bridge only listens on this computer.")
                    .weak()
                    .small(),
            );
            ui.separator();
            // Agent image: ComfyUI가 없는 사람을 위한 대체. 기본은 ComfyUI.
            // 품질·해상도는 에이전트 모델을 따르며 16MP는 보장되지 않는다.
            ui.label(egui::RichText::new("Image generation").strong());
            if let Ok(mut st) = shared.lock() {
                if !st.image_backend_loaded {
                    st.image_backend_loaded = true;
                    st.image_backend = crate::agent_status::load_image_backend();
                }
                if !matches!(st.image_backend.as_str(), "comfyui" | "agent") {
                    st.image_backend = "comfyui".into();
                }
                let before = st.image_backend.clone();
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut st.image_backend, "comfyui".to_owned(), "ComfyUI (local)");
                    ui.selectable_value(&mut st.image_backend, "agent".to_owned(), "Agent image");
                });
                if st.image_backend != before {
                    let _ = crate::agent_status::save_image_backend(&st.image_backend);
                }
                ui.label(
                    egui::RichText::new(if st.image_backend == "agent" {
                        "The agent makes images with its own image tool. Layouts (character sheet, text place) still apply; resolution follows the agent model."
                    } else {
                        "Local ComfyUI models make the images. Choose Agent image only if ComfyUI is not installed."
                    })
                    .weak()
                    .small(),
                );
            }
        });
    });
    if let Ok(mut st) = shared.lock() {
        st.panel_rect = Some(area.response.rect);
        st.bridge_panel_height = area.response.rect.height();
    }
    if new_code {
        crate::agent_bridge::new_code();
    }
    if disconnect {
        crate::agent_bridge::disconnect();
    }
}

/// 캐릭터시트 선택 패널. 텍스트 입력창은 없다: 배경·안 보이는 복장·
/// 표정 문구는 채팅으로 에이전트에게 준다.
fn show_character_panel(app: &mut PhotocraftApp, ctx: &egui::Context, column: egui::Rect, anchor_y: f32) {
    let shared = state(ctx);
    let width = 300.0;
    let height = shared.lock().map(|st| st.character_panel_height).unwrap_or(0.0).max(380.0);
    let pos = popup_pos(ctx, column, width, height, anchor_y);
    let mut run = false;
    let mut clear = false;
    // 아직 에이전트가 안 집어간 캐릭터 지목이 있으면 버튼이 해제로
    // 바뀐다. Mark 재클릭 해제와 같은 규칙이다: 지시 전에 스스로
    // 취소할 수 있어야 한다 (v0.3.15 실기 지적).
    let pending_character = shared
        .lock()
        .ok()
        .and_then(|mut st| st.doc().character_job_id.clone())
        .filter(|job_id| crate::agent_status::job_state(job_id).as_deref() == Some("marked"));
    let area = egui::Area::new(egui::Id::unique("photojanmang-character-panel")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx, |ui| {
        popup_frame(ui.style()).show(ui, |ui| {
            ui.set_width(width - 16.0);
            ui.label(egui::RichText::new("Character sheet").strong());
            ui.label(egui::RichText::new("Front, three-quarter, side and back views of this person.").weak().small());
            if let Ok(mut st) = shared.lock() {
                if !matches!(st.character_size, 4 | 8 | 16) {
                    st.character_size = 16;
                }
                if !matches!(st.character_body.as_str(), "short" | "regular" | "tall") {
                    st.character_body = "regular".into();
                }
                ui.label("Size");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut st.character_size, 4, "4MP");
                    ui.selectable_value(&mut st.character_size, 8, "8MP");
                    ui.selectable_value(&mut st.character_size, 16, "16MP");
                });
                ui.label("Body");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut st.character_body, "short".to_owned(), "Short");
                    ui.selectable_value(&mut st.character_body, "regular".to_owned(), "Regular");
                    ui.selectable_value(&mut st.character_body, "tall".to_owned(), "Tall");
                });
                ui.checkbox(&mut st.character_head_to_toe, "Head to toe");
                ui.checkbox(&mut st.character_close_ups, "Close-ups");
                // 표정은 클로즈업 행에서만 의미가 있다. Close-ups를
                // 끄면 Expressions 체크도 함께 풀어, 비활성 체크가
                // 남아 보이는 상태를 만들지 않는다.
                if !st.character_close_ups {
                    st.character_expressions = false;
                }
                ui.add_enabled(st.character_close_ups, egui::Checkbox::new(&mut st.character_expressions, "Expressions"));
                ui.label(egui::RichText::new("Background, unseen clothing and expression words go in the chat.").weak().small());
                if pending_character.is_some() {
                    if ui.add_sized([width - 32.0, 28.0], egui::Button::new("Clear character mark")).clicked() {
                        clear = true;
                    }
                    ui.label(egui::RichText::new("Character marked. Clear it here before giving the instruction, or tell Muse in the chat.").weak().small());
                } else if ui.add_sized([width - 32.0, 28.0], egui::Button::new("Mark character")).clicked() {
                    run = true;
                }
            }
        });
    });
    if let Ok(mut st) = shared.lock() {
        st.panel_rect = Some(area.response.rect);
        st.character_panel_height = area.response.rect.height();
    }
    if clear {
        if let Some(job_id) = pending_character {
            let _ = crate::agent_status::request_cancel(&job_id);
        }
        if let Ok(mut st) = shared.lock() {
            st.doc().character_marked_doc = None;
            st.doc().character_job_id = None;
            st.character_open = false;
        }
        app.ui.status = "Character mark cleared.".into();
        app.ui.status_error = false;
    } else if run {
        mark_character(app, ctx);
    }
}

fn show_comfy_panel(ctx: &egui::Context, column: egui::Rect, anchor_y: f32) {
    let shared = state(ctx);
    let width = 300.0;
    // 아이콘 열 왼쪽으로 열고 화면 안에 다 들어오게 잡는다.
    let height = shared.lock().map(|st| st.comfy_panel_height).unwrap_or(0.0).max(460.0);
    let pos = popup_pos(ctx, column, width, height, anchor_y);
    let area = egui::Area::new(egui::Id::unique("photojanmang-comfy-panel")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx, |ui| {
        popup_frame(ui.style()).show(ui, |ui| {
            ui.set_width(width - 16.0);
            ui.label(egui::RichText::new("ComfyUI settings").strong());
            if let Ok(mut st) = shared.lock() {
                ui.label("Model");
                let model_before = st.comfy_model.clone();
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut st.comfy_model, "ideogram".to_owned(), "Ideogram 4.6");
                    ui.selectable_value(&mut st.comfy_model, "minimax".to_owned(), "MiniMax");
                });
                if st.comfy_model != model_before {
                    // 모델을 바꾸면 그 모델 기본값으로 간다: Steps
                    // (Ideogram 12 / MiniMax 6), Sampler euler,
                    // Scheduler simple (default). 2스텝 LoRA가 켜져
                    // 있으면 Steps는 2, 끄면 모델 기본값으로 돌아간다.
                    st.comfy_sampler = "euler".into();
                    st.comfy_scheduler = "default".into();
                    st.comfy_steps = model_default_steps(&st.comfy_model);
                    st.comfy_steps_before = None;
                    sync_two_step(&mut st);
                }

                // LoRA: 눌렀을 때 리스트가 나오고, 여러 개를 동시에 켤 수 있다.
                let lora_summary = if st.comfy_model == "minimax" {
                    if st.comfy_minimax_fast { "Fast (2 steps)".to_owned() } else { "None".to_owned() }
                } else {
                    match (st.comfy_dmd, st.comfy_skin) {
                        (true, true) => "DMD + Skin".to_owned(),
                        (true, false) => "DMD (2 steps)".to_owned(),
                        (false, true) => "Skin texture".to_owned(),
                        (false, false) => "None".to_owned(),
                    }
                };
                ui.label("LoRA");
                if ui.add_sized([width - 32.0, 24.0], egui::Button::new(format!("{lora_summary}  ▼"))).clicked() {
                    st.lora_list_open = !st.lora_list_open;
                }
                if st.lora_list_open {
                    ui.indent("photojanmang-lora-list", |ui| {
                        if st.comfy_model == "minimax" {
                            // PC D:\models\loras\minimax_image에 있는 파일만 목록에 둔다.
                            if ui.checkbox(&mut st.comfy_minimax_fast, "Fast LoRA (2 steps, faster)").changed() {
                                sync_two_step(&mut st);
                            }
                            ui.label(egui::RichText::new("minimax_h3_pdmd_2nfe_comfyui.safetensors").weak().small());
                        } else {
                            if ui.checkbox(&mut st.comfy_dmd, "DMD LoRA (2 steps, faster)").changed() {
                                sync_two_step(&mut st);
                            }
                            ui.checkbox(&mut st.comfy_skin, "Skin texture LoRA");
                        }
                    });
                }

                // MiniMax 텍스트 인코더. Ideogram에서는 쓰이지 않으므로
                // MiniMax 전용임을 드러낸다 (선택 자체는 미리 해 둘 수 있다).
                ui.label("MiniMax text encoder");
                let encoder_label = if st.comfy_text_encoder == "w4a8" { "w4a8 (faster)" } else { "int8 (default)" };
                if ui.add_sized([width - 32.0, 24.0], egui::Button::new(format!("{encoder_label}  ▼"))).clicked() {
                    st.encoder_list_open = !st.encoder_list_open;
                    st.sampler_list_open = false;
                    st.scheduler_list_open = false;
                }
                if st.encoder_list_open {
                    ui.indent("photojanmang-encoder-list", |ui| {
                        for (value, label) in [("int8", "int8 (default)"), ("w4a8", "w4a8 (faster)")] {
                            if ui.selectable_label(st.comfy_text_encoder == value, label).clicked() {
                                st.comfy_text_encoder = value.to_owned();
                                st.encoder_list_open = false;
                            }
                        }
                    });
                }
                if st.comfy_model != "minimax" {
                    ui.label(egui::RichText::new("MiniMax only: used when Model is MiniMax.").weak().small());
                }

                // Sampler·Scheduler도 팝업 드롭다운 대신 패널 안에 펼쳐
                // 고른다. 드롭다운 스크롤이 캔버스까지 같이 스크롤됐다.
                ui.label("Sampler");
                if ui.add_sized([width - 32.0, 24.0], egui::Button::new(format!("{}  ▼", sampler_label(&st.comfy_sampler)))).clicked() {
                    st.sampler_list_open = !st.sampler_list_open;
                    st.scheduler_list_open = false;
                    st.encoder_list_open = false;
                }
                if st.sampler_list_open {
                    ui.indent("photojanmang-sampler-list", |ui| {
                        for name in SAMPLERS {
                            if ui.selectable_label(st.comfy_sampler == name, sampler_label(name)).clicked() {
                                st.comfy_sampler = name.to_owned();
                                st.sampler_list_open = false;
                            }
                        }
                    });
                }
                ui.label("Scheduler");
                if ui.add_sized([width - 32.0, 24.0], egui::Button::new(format!("{}  ▼", scheduler_label(&st.comfy_scheduler)))).clicked() {
                    st.scheduler_list_open = !st.scheduler_list_open;
                    st.sampler_list_open = false;
                    st.encoder_list_open = false;
                }
                if st.scheduler_list_open {
                    ui.indent("photojanmang-scheduler-list", |ui| {
                        for name in SCHEDULERS {
                            if ui.selectable_label(st.comfy_scheduler == name, scheduler_label(name)).clicked() {
                                st.comfy_scheduler = name.to_owned();
                                st.scheduler_list_open = false;
                            }
                        }
                    });
                }
                ui.add(egui::Slider::new(&mut st.comfy_steps, 2..=30).text("Steps"));
                if two_step_active(&st) {
                    ui.label(egui::RichText::new("2-step LoRA on: Steps is 2. Turn it off to go back.").weak().small());
                }
                if ui.button("Save").clicked() {
                    let mut loras: Vec<&str> = Vec::new();
                    if st.comfy_dmd {
                        loras.push("dmd");
                    }
                    if st.comfy_skin {
                        loras.push("skin");
                    }
                    if st.comfy_minimax_fast {
                        loras.push("minimax-fast");
                    }
                    let value = serde_json::json!({
                        "backend": st.comfy_model,
                        "dmdLora": st.comfy_dmd,
                        "skinLora": st.comfy_skin,
                        "minimaxFastLora": st.comfy_minimax_fast,
                        "loras": loras,
                        "minimaxTextEncoder": st.comfy_text_encoder,
                        "sampler": st.comfy_sampler,
                        "scheduler": st.comfy_scheduler,
                        "steps": st.comfy_steps,
                        "stepsBeforeTwoStep": st.comfy_steps_before,
                    });
                    let _ = crate::agent_status::save_comfy_settings(&value);
                    st.comfy_open = false;
                    st.lora_list_open = false;
                    st.encoder_list_open = false;
                    st.sampler_list_open = false;
                    st.scheduler_list_open = false;
                }
            }
        });
    });
    if let Ok(mut st) = shared.lock() {
        st.panel_rect = Some(area.response.rect);
        st.comfy_panel_height = area.response.rect.height();
    }
}

/// 참조 바이트의 캐시 키. 이름·길이·앞뒤 조각만 해시해, 큰 파일을
/// 매 프레임 통째로 해시하지 않는다.
fn reference_key(name: &str, bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    name.hash(&mut hasher);
    bytes.len().hash(&mut hasher);
    let head = bytes.len().min(4096);
    bytes[..head].hash(&mut hasher);
    if bytes.len() > head {
        bytes[bytes.len() - head..].hash(&mut hasher);
    }
    hasher.finish()
}

/// 참조 이미지를 슬롯 안에 들어가는 작은 미리보기로 디코딩한다.
/// 칸(304×120)에 맞춰 비율을 지키고, 블록 평균으로 줄여 계단이
/// 덜 보이게 한다. 디코딩할 수 없는 형식이면 None이다.
fn decode_reference_thumb(bytes: &[u8]) -> Option<egui::ColorImage> {
    let opts = photocraft_codecs::DecodeOptions {
        limits: photocraft_codecs::Limits { max_width: 8192, max_height: 8192, max_pixels: 8192 * 4096, max_alloc: 8192 * 4096 * 4 },
        ..Default::default()
    };
    let img = photocraft_codecs::decode_with(bytes, &opts).ok()?;
    let rgba = img.convert(photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8);
    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
    if w == 0 || h == 0 || rgba.data().len() != w * h * 4 {
        return None;
    }
    // 슬롯 안쪽(가로 288, 세로 96)에 비율을 지켜 맞춘다.
    let scale = (288.0 / w as f32).min(96.0 / h as f32).min(1.0);
    let tw = ((w as f32 * scale).round() as usize).max(1);
    let th = ((h as f32 * scale).round() as usize).max(1);
    let src = rgba.data();
    let mut out = vec![0u8; tw * th * 4];
    for y in 0..th {
        let y0 = y * h / th;
        let y1 = ((y + 1) * h / th).max(y0 + 1).min(h);
        for x in 0..tw {
            let x0 = x * w / tw;
            let x1 = ((x + 1) * w / tw).max(x0 + 1).min(w);
            let mut sum = [0u64; 4];
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let i = (sy * w + sx) * 4;
                    for c in 0..4 {
                        sum[c] += src[i + c] as u64;
                    }
                }
            }
            let n = ((x1 - x0) * (y1 - y0)) as u64;
            let o = (y * tw + x) * 4;
            for c in 0..4 {
                out[o + c] = (sum[c] / n) as u8;
            }
        }
    }
    Some(egui::ColorImage::from_rgba_unmultiplied([tw, th], &out))
}

/// 슬롯의 미리보기 텍스처. 내용이 바뀐 프레임에만 디코딩한다.
fn reference_thumb(ctx: &egui::Context, shared: &Arc<Mutex<StripState>>, slot: usize) -> Option<egui::TextureHandle> {
    let (key, bytes) = {
        let mut st = shared.lock().ok()?;
        let (name, bytes) = st.doc().references.get(slot)?.as_ref()?.clone();
        let key = reference_key(&name, &bytes);
        if let Some((cached_key, tex)) = &st.reference_thumbs[slot]
            && *cached_key == key
        {
            return tex.clone();
        }
        (key, bytes)
    };
    let tex = decode_reference_thumb(&bytes).map(|img| ctx.load_texture(format!("photojanmang-ref-thumb-{slot}"), img, egui::TextureOptions::LINEAR));
    if let Ok(mut st) = shared.lock() {
        st.reference_thumbs[slot] = Some((key, tex.clone()));
    }
    tex
}

/// 참조 패널: 아이콘 열 왼쪽으로 열리는 image1..image4 네 칸.
/// 칸을 누르면 파일 선택, 끌어다 놓아도 된다. ✕로 비운다.
fn show_reference_panel(app: &mut PhotocraftApp, ctx: &egui::Context, column: egui::Rect, anchor_y: f32) {
    let shared = state(ctx);
    let names: Vec<Option<String>> =
        shared.lock().map(|mut st| st.doc().references.iter().map(|r| r.as_ref().map(|(n, _)| n.clone())).collect()).unwrap_or_default();
    let width = 320.0;
    let height = shared.lock().map(|st| st.reference_panel_height).unwrap_or(0.0).max(620.0);
    let pos = popup_pos(ctx, column, width, height, anchor_y);
    let mut load_slot: Option<usize> = None;
    let mut clear_slot: Option<usize> = None;
    let area = egui::Area::new(egui::Id::unique("photojanmang-ref-panel")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx, |ui| {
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
                // 등록된 참조는 어떤 이미지인지 작은 미리보기로 보여주고,
                // 아래에 image 번호와 파일 이름을 붙인다. 미리보기를 만들
                // 수 없는 형식이면 이름만 보여준다.
                let thumb = if names.get(slot).is_some_and(|n| n.is_some()) { reference_thumb(ctx, &shared, slot) } else { None };
                match (names.get(slot).and_then(|n| n.as_deref()), thumb) {
                    (Some(name), Some(tex)) => {
                        let file_name = std::path::Path::new(name).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| name.to_owned());
                        let size = tex.size_vec2();
                        let area = egui::Rect::from_min_max(rect.min + egui::vec2(6.0, 4.0), rect.max - egui::vec2(6.0, 20.0));
                        let scale = (area.width() / size.x).min(area.height() / size.y);
                        let drawn = egui::Rect::from_center_size(area.center(), size * scale);
                        ui.painter().image(tex.id(), drawn, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
                        let label: String = format!("image{} · {file_name}", slot + 1).chars().take(44).collect();
                        ui.painter().text(
                            egui::pos2(rect.center().x, rect.bottom() - 10.0),
                            egui::Align2::CENTER_CENTER,
                            label,
                            egui::FontId::proportional(10.0),
                            ui.visuals().text_color(),
                        );
                    }
                    (Some(name), None) => {
                        let text = format!(
                            "image{}\n{}",
                            slot + 1,
                            std::path::Path::new(name).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| name.to_owned())
                        );
                        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(11.0), ui.visuals().text_color());
                    }
                    (None, _) => {
                        let text = format!("image{}\nDrop image here\nor click to load", slot + 1);
                        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(11.0), ui.visuals().text_color());
                    }
                }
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
                    st.doc().references[slot] = Some((name, bytes));
                    st.last_reference_drop = Some((vec![path], std::time::Instant::now()));
                    if let Some(job_id) = st.doc().last_job_id.clone() {
                        let refs = st.doc().references.clone();
                        let _ = crate::agent_status::attach_references(&job_id, &refs);
                    }
                }
                if names.get(slot).is_some_and(|n| n.is_some()) && ui.small_button(format!("Clear image{}", slot + 1)).clicked() {
                    clear_slot = Some(slot);
                }
            }
        });
    });
    if let Ok(mut st) = shared.lock() {
        st.panel_rect = Some(area.response.rect);
        st.reference_panel_rect = Some(area.response.rect);
        st.reference_panel_height = area.response.rect.height();
    }
    if let Some(slot) = clear_slot
        && let Ok(mut st) = shared.lock()
    {
        st.doc().references[slot] = None;
        st.reference_thumbs[slot] = None;
    }
    if let Some(slot) = load_slot {
        let shared = shared.clone();
        let doc_id = app.session.active().map(|st| st.doc.id.0).unwrap_or_default();
        let _ = app.pick_file_bytes_filtered(&["png", "jpg", "jpeg", "webp", "bmp", "gif"], move |_app, name, bytes| {
            if let Ok(mut st) = shared.lock() {
                st.doc_for(doc_id).references[slot] = Some((name, bytes));
                if let Some(job_id) = st.doc_for(doc_id).last_job_id.clone() {
                    let refs = st.doc_for(doc_id).references.clone();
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
    fn two_step_lora_moves_steps_to_two_and_back() {
        let (mut steps, mut before) = (12, None);
        apply_two_step(&mut steps, &mut before, true);
        assert_eq!((steps, before), (2, Some(12)));
        apply_two_step(&mut steps, &mut before, false);
        assert_eq!((steps, before), (12, None));
        // 켠 채 직접 바꾼 Steps는 끈 뒤에도 그대로다.
        apply_two_step(&mut steps, &mut before, true);
        steps = 3;
        apply_two_step(&mut steps, &mut before, false);
        assert_eq!((steps, before), (3, None));
    }

    #[test]
    fn mark_indicator_clears_when_the_agent_receives_the_job() {
        for state in ["done", "imported", "failed", "cancelled"] {
            assert!(mark_received(Some(state)), "{state} clears the blue mark");
        }
        // 에이전트가 받으면(queued/working) 완료 전이라도 체크가 풀린다.
        for state in ["queued", "working"] {
            assert!(mark_received(Some(state)), "{state} clears the blue mark");
        }
        assert!(!mark_received(Some("marked")), "marked keeps the blue mark");
        assert!(!mark_received(None));
    }

    #[test]
    fn text_area_click_marks_without_a_mark_press() {
        // 영역을 선택해 둔 상태: Text area만으로 바로 지목된다.
        assert_eq!(text_area_click(false, true, false), TextAreaClick::MarkNow);
        // 영역이 없으면 켜 두고 선택 확정을 기다린다 (빈 지목 없음).
        assert_eq!(text_area_click(false, false, false), TextAreaClick::Arm);
        // 켜 둔 상태에서 다시 누르면 취소.
        assert_eq!(text_area_click(true, false, false), TextAreaClick::Disarm);
        assert_eq!(text_area_click(true, true, false), TextAreaClick::Disarm);
        // 편집+텍스트로 붙은 상태: 다시 누르면 텍스트만 뗀다.
        assert_eq!(text_area_click(true, true, true), TextAreaClick::DetachText);
        // 텍스트만 지목된 상태: 다시 누르면 지목을 취소한다.
        assert_eq!(text_area_click(false, true, true), TextAreaClick::ClearTextMark);
    }

    #[test]
    fn model_defaults_and_scheduler_label() {
        assert_eq!(model_default_steps("ideogram"), 12);
        assert_eq!(model_default_steps("minimax"), 6);
        assert_eq!(scheduler_label("default"), "simple (default)");
        assert!(!SCHEDULERS.contains(&"simple"));
        assert_eq!(sampler_label("euler"), "euler (default)");
        assert_eq!(sampler_label("dpmpp_2m"), "dpmpp_2m");
    }

    #[test]
    fn reference_thumb_decodes_and_fits_the_slot() {
        let png = include_bytes!("../../../assets/app-icon/hicolor/128x128/apps/ai.storyteller.photocraft.png");
        let thumb = decode_reference_thumb(png).expect("the icon PNG decodes to a thumbnail");
        assert!(thumb.size[0] <= 288 && thumb.size[1] <= 96, "thumbnail fits the slot: {:?}", thumb.size);
        assert!(decode_reference_thumb(b"not an image").is_none());
    }

    #[test]
    fn next_sibling_skips_non_images_and_uses_natural_order() {
        let siblings: Vec<PathBuf> = ["a1.jpg", "a10.jpg", "a2.jpg", "notes.txt", "a3.png"].iter().map(|n| PathBuf::from("/photos").join(n)).collect();
        assert_eq!(next_sibling(&PathBuf::from("/photos/a1.jpg"), &siblings), Some(PathBuf::from("/photos/a2.jpg")));
        assert_eq!(next_sibling(&PathBuf::from("/photos/a3.png"), &siblings), Some(PathBuf::from("/photos/a10.jpg")));
        assert_eq!(next_sibling(&PathBuf::from("/photos/a10.jpg"), &siblings), None);
    }
}
