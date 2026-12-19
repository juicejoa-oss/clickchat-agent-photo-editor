//! 오른쪽 Muse 웹뷰 스트립 (WEBVIEW_SPEC.md 규격).
//!
//! - 기본 꺼짐. 헤더 Muse 버튼으로만 켜고 끈다.
//! - 오른쪽 스트립 너비 = 창 너비 28% (340~460px), 헤더 아래~상태바 위.
//!   본문만 스트립만큼 줄고 헤더·상태바는 전체 너비를 유지한다.
//! - bounds/visible은 변경 시에만 적용한다 (매 프레임 재적용 금지:
//!   웹페이지가 키보드 포커스를 계속 되가져간다).
//! - 미니창에는 웹뷰 없음. 다이얼로그가 열려 있는 동안만 숨긴다(차선).
//!   팝업·툴팁은 위치 제한이 우선이며 GUI 확인 항목이다.
//! - 지시는 여기서 채팅으로 넣는다. 편집기에는 입력창·AI 설정이 없다.

use std::sync::{Arc, Mutex};

#[derive(Default)]
struct PanelState {
    open: bool,
    /// 본문이 예약해 둔 스트립 영역 (헤더 아래~상태바 위).
    strip: Option<egui::Rect>,
    last_rect: Option<egui::Rect>,
    last_visible: bool,
    last_dark: Option<bool>,
    last_import_check: f64,
    /// 사용자가 드래그로 조절한 스트립 너비 (340~460px). 없으면 28% 기본값.
    custom_width: Option<f32>,
    width_loaded: bool,
}

fn state(ctx: &egui::Context) -> Arc<Mutex<PanelState>> {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<PanelState>>>(egui::Id::unique("photojanmang-muse-panel")).clone())
}

pub fn toggle(ctx: &egui::Context) {
    let shared = state(ctx);
    if let Ok(mut st) = shared.lock() {
        st.open = !st.open;
        if !st.open {
            // 닫으면 키보드 포커스를 편집기로 돌려준다.
            sync_webview(None, false, true);
            st.last_visible = false;
        }
    }
}

pub fn is_open(ctx: &egui::Context) -> bool {
    state(ctx).lock().map(|st| st.open).unwrap_or(false)
}

/// 스트립 너비: 창 너비의 28%, 340~460px 제한.
pub fn strip_width(window_width: f32) -> f32 {
    (window_width * 0.28).clamp(340.0, 460.0)
}

/// 본문 영역에서 오른쪽 스트립을 예약하고 본문을 그만큼 줄여 실행한다.
/// 헤더·상태바는 본문 밖이라 전체 너비를 유지한다.
pub fn with_body<R>(ui: &mut egui::Ui, run: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let ctx = ui.ctx().clone();
    let shared = state(&ctx);
    let open = shared.lock().map(|st| st.open).unwrap_or(false);
    if !open {
        if let Ok(mut st) = shared.lock() {
            st.strip = None;
        }
        return run(ui);
    }
    let full = ui.max_rect();
    // 저장된 너비를 한 번만 읽는다.
    if let Ok(mut st) = shared.lock()
        && !st.width_loaded
    {
        st.width_loaded = true;
        st.custom_width = load_width();
    }
    let custom = shared.lock().ok().and_then(|st| st.custom_width);
    let width = custom.map(|w| w.clamp(340.0, 460.0)).unwrap_or_else(|| strip_width(ctx.content_rect().width())).min(full.width() * 0.5);
    let strip = egui::Rect::from_min_max(egui::pos2(full.right() - width, full.top()), full.max);
    if let Ok(mut st) = shared.lock() {
        st.strip = Some(strip);
    }
    let body = egui::Rect::from_min_max(full.min, egui::pos2(full.right() - width, full.bottom()));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(*ui.layout()));
    child.set_clip_rect(body);
    let out = run(&mut child);
    // 경계 드래그로 너비 조절 (340~460px, 기억한다).
    // 핸들은 본문을 그린 뒤에 등록해야 본문 위젯보다 위에 있어 드래그를
    // 가져간다. 또 웹뷰(네이티브 자식 창) 아래로 들어간 부분은 마우스를
    // 못 받으므로, 핸들 전체를 스트립 왼쪽(본문 쪽)에만 둔다.
    let handle = egui::Rect::from_min_max(egui::pos2(strip.left() - 10.0, full.top()), egui::pos2(strip.left(), full.bottom()));
    let response = ui.interact(handle, egui::Id::unique("photojanmang-muse-strip-drag"), egui::Sense::drag());
    if response.hovered() || response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        // 잡을 수 있는 경계임을 보이게 한다.
        ui.painter().rect_filled(
            egui::Rect::from_min_max(egui::pos2(strip.left() - 3.0, full.top()), egui::pos2(strip.left(), full.bottom())),
            0.0,
            ui.visuals().selection.bg_fill,
        );
    }
    if response.dragged()
        && let Some(pos) = response.interact_pointer_pos()
    {
        let new_width = (full.right() - pos.x).clamp(340.0, 460.0);
        if let Ok(mut st) = shared.lock() {
            st.custom_width = Some(new_width);
        }
        ui.ctx().request_repaint();
    }
    if response.drag_stopped()
        && let Some(w) = shared.lock().ok().and_then(|st| st.custom_width)
    {
        save_width(w);
    }
    out
}

/// 열려 있는 웹뷰 스트립의 왼쪽 경계 x. 툴팁이 웹뷰 아래로 들어가지 않게
/// 오른쪽 끝을 여기서 끊는 데 쓴다.
pub fn strip_left(ctx: &egui::Context) -> Option<f32> {
    let st = state(ctx);
    let guard = st.lock().ok()?;
    if guard.open { guard.strip.map(|rect| rect.left()) } else { None }
}

/// 편집기 메인 창 HWND. 앱 시작 때 한 번 등록한다 (Windows 웹뷰 부모 창).
static PARENT_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

pub fn set_parent_hwnd(hwnd: isize) {
    PARENT_HWND.store(hwnd, std::sync::atomic::Ordering::Relaxed);
}

thread_local! {
    /// 내장 웹뷰는 UI 스레드에만 산다 (WebView2 자식 창).
    static WEBVIEW: std::cell::RefCell<Option<photocraft_muse_webview::MuseWebView>> = const { std::cell::RefCell::new(None) };
}

fn width_file() -> std::path::PathBuf {
    webview_data_dir().parent().map(|p| p.join("webview-width.txt")).unwrap_or_else(|| std::env::temp_dir().join("photojanmang-webview-width.txt"))
}

fn load_width() -> Option<f32> {
    std::fs::read_to_string(width_file()).ok()?.trim().parse::<f32>().ok().map(|w| w.clamp(340.0, 460.0))
}

fn save_width(width: f32) {
    let file = width_file();
    if let Some(parent) = file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(file, format!("{width:.0}"));
}

fn webview_data_dir() -> std::path::PathBuf {
    // 규격: %LOCALAPPDATA%\<앱 이름>\ 아래 (로그인 유지).
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|a| !a.is_empty()) {
        return std::path::PathBuf::from(local).join("PhotoJanMang").join("webview");
    }
    if let Some(appdata) = std::env::var_os("APPDATA").filter(|a| !a.is_empty()) {
        return std::path::PathBuf::from(appdata).join("PhotoJanMang").join("webview");
    }
    std::env::temp_dir().join("photojanmang-webview")
}

/// 웹뷰를 `rect`에 맞춘다. 호출 쪽에서 변경 시에만 부른다.
fn sync_webview(rect: Option<egui::Rect>, visible: bool, dark: bool) -> Option<String> {
    WEBVIEW.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() && visible {
            let hwnd = PARENT_HWND.load(std::sync::atomic::Ordering::Relaxed);
            if hwnd == 0 {
                return Some(crate::i18n::t2("Embedded webview is not ready yet.", "내장 웹뷰가 아직 준비되지 않았어요.").to_owned());
            }
            let rect = rect.unwrap_or(egui::Rect::NOTHING);
            *slot = Some(photocraft_muse_webview::MuseWebView::new(
                hwnd,
                webview_data_dir(),
                photocraft_muse_webview::ViewRect { x: rect.min.x, y: rect.min.y, width: rect.width(), height: rect.height() },
                dark,
            ));
        }
        let view = slot.as_ref()?;
        if visible {
            if let Some(rect) = rect {
                view.set_bounds(photocraft_muse_webview::ViewRect { x: rect.min.x, y: rect.min.y, width: rect.width(), height: rect.height() });
            }
            view.set_dark(dark);
        }
        view.set_visible(visible);
        if !visible {
            view.focus_parent();
        }
        view.error().map(str::to_owned)
    })
}

fn open_muse_window() {
    #[cfg(windows)]
    {
        let spawned = std::process::Command::new("msedge").args(["--app=https://muse.ai"]).spawn().is_ok();
        if spawned {
            return;
        }
        let _ = std::process::Command::new("cmd").args(["/C", "start", "https://muse.ai"]).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg("https://muse.ai").spawn();
    }
}

/// 스트립을 그린다. `hide`는 미니창·다이얼로그처럼 웹뷰를 숨겨야 할 때.
/// 숨김으로 처리하는 목록: 미니창, 모달 다이얼로그. 팝업·툴팁은 위치
/// 제한이 우선이라 여기서 숨기지 않는다 (GUI 확인 항목).
pub fn show(ui: &mut egui::Ui, hide: bool) {
    let ctx = ui.ctx().clone();
    let shared = state(&ctx);
    let dark = ui.visuals().dark_mode;
    let (open, strip, last_rect, last_visible, last_dark) = {
        let Ok(st) = shared.lock() else { return };
        (st.open, st.strip, st.last_rect, st.last_visible, st.last_dark)
    };
    let visible = open && !hide && strip.is_some();
    // 포커스 규칙 (WEBVIEW_SPEC 4장): 웹뷰가 키보드를 가진 상태에서
    // 편집기 쪽(스트립 밖)을 클릭하면 키보드를 편집기로 되찾는다.
    // 안 그러면 Ctrl +/- 같은 편집기 단축키가 채팅창으로 간다 (실기 지적).
    if visible
        && let Some(strip) = strip
        && ctx.input(|i| i.pointer.primary_pressed())
        && let Some(pos) = ctx.input(|i| i.pointer.interact_pos())
        && !strip.contains(pos)
    {
        WEBVIEW.with(|cell| {
            if let Some(view) = cell.borrow().as_ref() {
                view.focus_parent();
            }
        });
    }
    // 변경 시에만 bounds/visible 적용 (매 프레임 재적용 금지).
    if visible != last_visible || (visible && (strip != last_rect || last_dark != Some(dark))) {
        let error = sync_webview(strip, visible, dark);
        if let Ok(mut st) = shared.lock() {
            st.last_visible = visible;
            st.last_rect = strip;
            st.last_dark = Some(dark);
        }
        if let Some(error) = error
            && let Some(strip) = strip
        {
            egui::Area::new(egui::Id::unique("photojanmang-muse-error")).fixed_pos(strip.min + egui::vec2(12.0, 12.0)).show(&ctx, |ui| {
                ui.set_max_width(strip.width() - 24.0);
                ui.label(egui::RichText::new(error).color(ui.visuals().error_fg_color));
                if ui.button(crate::i18n::t2("Open Muse in a browser", "브라우저에서 Muse 열기")).clicked() {
                    open_muse_window();
                }
            });
        }
    }
    if visible {
        if let Some(strip) = strip {
            // 스트립 배경을 편집기 외관에 맞춘다 (웹뷰가 덮기 전 빈틈 방지).
            let bg = if dark { egui::Color32::from_rgb(0x18, 0x18, 0x18) } else { egui::Color32::from_rgb(0xF5, 0xF5, 0xF5) };
            ui.painter().rect_filled(strip, 0.0, bg);
            // 드래그 경계선 표시.
            ui.painter().vline(strip.left(), strip.y_range(), ui.visuals().widgets.noninteractive.bg_stroke);
        }
    }
}

/// 결과가 도착하면 자동 적용한다 (미리보기 게이트 없음, Ctrl+Z 가능).
/// 로컬 파일 확인이라 토큰 비용이 없고, 에이전트 상시 감시와는 다르다.
pub fn auto_import(app: &mut crate::PhotocraftApp, ctx: &egui::Context) {
    let shared = state(ctx);
    let now = ctx.input(|i| i.time);
    {
        let Ok(mut st) = shared.lock() else { return };
        if now - st.last_import_check < 2.0 {
            // 스로틀에 걸려 그냥 돌아가면, 활성 작업이 끝난 뒤에는
            // 다음 프레임을 깨울 것이 없어 done 결과가 안 들어온다.
            // 남은 시간 뒤에 한 번 더 확인하게 예약한다.
            let remain = 2.0 - (now - st.last_import_check);
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(remain.max(0.05)));
            return;
        }
        st.last_import_check = now;
    }
    // 활성 탭이 원본이 아니어도 가져온다. 캐릭터시트는 새 문서로,
    // 일반 결과는 원본 탭으로 들어간다 (다른 파일 작업 중에도 도착).
    let jobs = crate::agent_status::list_jobs();
    let has_done = jobs.iter().any(|j| j.state == "done");
    if !has_done {
        // 진행 중 작업이 있으면 끝나는 순간을 놓치지 않게 계속 확인한다.
        // (대기열·지목 표시도 같은 주기로 다시 그린다.)
        if jobs.iter().any(|j| j.is_active()) {
            ctx.request_repaint_after(std::time::Duration::from_millis(700));
        }
        return;
    }
    // done이 있는데 대상 탭이 닫혀 있어 못 가져온 경우에도, 탭을 다시
    // 열면 들어오게 주기적으로 다시 시도한다. 가져온 뒤에도 남은
    // done이 있으면 다음 확인에서 이어서 가져온다.
    ctx.request_repaint_after(std::time::Duration::from_secs(2));
    if let Ok(out) = crate::menus::invoke(app, ctx, "edit.importAgentResult", serde_json::json!({})) {
        app.ui.status = if out.get("kind").and_then(serde_json::Value::as_str) == Some("character_sheet") {
            "Character sheet opened as a new document.".into()
        } else if let Some(name) = out.get("documentName").and_then(serde_json::Value::as_str).filter(|n| !n.is_empty()) {
            format!("Muse result applied to {name}. Ctrl+Z to undo.")
        } else {
            crate::i18n::t2("Muse result applied. Ctrl+Z to undo.", "뮤즈 결과를 적용했어요. Ctrl+Z로 되돌릴 수 있어요.").into()
        };
        app.ui.status_error = false;
    }
}

#[cfg(test)]
mod tests {
    use super::strip_width;

    #[test]
    fn strip_is_28_percent_clamped() {
        assert_eq!(strip_width(1920.0), 460.0);
        assert_eq!(strip_width(1400.0), 392.0);
        assert_eq!(strip_width(1000.0), 340.0);
    }
}
