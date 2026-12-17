//! 오른쪽 Muse 패널: muse.ai 내장 웹뷰(Windows WebView2 자식 창)와
//! AI 백엔드·모델 설정. 웹뷰 사용자 데이터 폴더를 영속시켜 로그인 유지.
//! 생성은 ComfyUI(127.0.0.1:8188) + Krea 2 Turbo, 수정은 MOSS-Image Edit다.

use std::sync::{Arc, Mutex};

use photocraft_engine::ai_settings::{AiSettings, BackendKind};

#[derive(Default)]
struct PanelState {
    open: bool,
    settings: Option<AiSettings>,
    note: String,
}

fn state(ctx: &egui::Context) -> Arc<Mutex<PanelState>> {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<PanelState>>>(egui::Id::unique("photojanmang-muse-panel")).clone())
}

pub fn toggle(ctx: &egui::Context) {
    let shared = state(ctx);
    if let Ok(mut st) = shared.lock() {
        st.open = !st.open;
    }
}

pub fn is_open(ctx: &egui::Context) -> bool {
    state(ctx).lock().map(|st| st.open).unwrap_or(false)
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

fn webview_data_dir() -> std::path::PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA").filter(|a| !a.is_empty()) {
        return std::path::PathBuf::from(appdata).join("Photocraft").join("muse-webview");
    }
    std::env::temp_dir().join("photojanmang-muse-webview")
}

/// 패널 안 `rect`(논리 좌표)에 웹뷰를 맞춘다. 처음 열릴 때 만들고,
/// 이후에는 위치·크기·표시만 갱신한다. 오류 문구가 있으면 돌려준다.
fn sync_webview(rect: egui::Rect, visible: bool) -> Option<String> {
    WEBVIEW.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() && visible {
            let hwnd = PARENT_HWND.load(std::sync::atomic::Ordering::Relaxed);
            if hwnd == 0 {
                return Some(crate::i18n::t2("Embedded webview is not ready yet.", "내장 웹뷰가 아직 준비되지 않았어요.").to_owned());
            }
            *slot = Some(photocraft_muse_webview::MuseWebView::new(
                hwnd,
                webview_data_dir(),
                photocraft_muse_webview::ViewRect { x: rect.min.x, y: rect.min.y, width: rect.width(), height: rect.height() },
            ));
        }
        let view = slot.as_ref()?;
        if visible {
            view.set_bounds(photocraft_muse_webview::ViewRect { x: rect.min.x, y: rect.min.y, width: rect.width(), height: rect.height() });
        }
        view.set_visible(visible);
        view.error().map(str::to_owned)
    })
}

fn open_muse_window() {
    // 웹뷰를 띄우지 못했을 때의 예비 경로: Edge 앱 모드(없으면 기본 브라우저).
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

pub fn show(ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    let shared = state(&ctx);
    let open = shared.lock().map(|st| st.open).unwrap_or(false);
    if !open {
        sync_webview(egui::Rect::NOTHING, false);
        return;
    }
    let screen = ctx.content_rect();
    egui::Window::new("Muse")
        .id(egui::Id::unique("photojanmang-muse-panel"))
        .anchor(egui::Align2::RIGHT_TOP, egui::vec2(0.0, 0.0))
        .default_width(360.0)
        .min_width(280.0)
        .max_width(560.0)
        .default_height(screen.height())
        .resizable(true)
        .title_bar(false)
        .show(&ctx, |ui| {
            let Ok(mut st) = shared.lock() else { return };
            if st.settings.is_none() {
                st.settings = Some(photocraft_engine::ai_settings::load());
            }
            ui.horizontal(|ui| {
                ui.heading("Muse");
                if ui.small_button("✕").clicked() {
                    st.open = false;
                }
            });
            // muse.ai 내장 웹뷰 자리. 실제 WebView2 자식 창이 이 영역에 겹쳐 뜬다.
            let web_height = (screen.height() * 0.52).max(280.0);
            let (web_rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), web_height), egui::Sense::hover());
            let web_error = sync_webview(web_rect, st.open);
            if let Some(error) = web_error {
                ui.label(egui::RichText::new(error).color(ui.visuals().error_fg_color));
                if ui.button(crate::i18n::t2("Open Muse in a window instead", "대신 창으로 Muse 열기")).clicked() {
                    open_muse_window();
                }
            }
            ui.separator();
            ui.heading(crate::i18n::t2("AI backend & models", "AI 백엔드·모델"));
            let Some(mut settings_owned) = st.settings.clone() else { return };
            let settings = &mut settings_owned;
            let mut changed = false;
            ui.horizontal(|ui| {
                ui.label(crate::i18n::t2("Backend", "백엔드"));
                for (kind, label) in [(BackendKind::Comfy, "ComfyUI · Krea 2 + MOSS-Image Edit")] {
                    if ui.selectable_label(settings.backend == kind, label).clicked() {
                        settings.backend = kind;
                        changed = true;
                    }
                }
            });
            ui.label(crate::i18n::t2(
                "Generation uses Krea 2 Turbo; photo edits use MOSS-Image Edit. Existing ComfyUI and models are reused.",
                "생성은 Krea 2 Turbo, 사진 수정은 MOSS-Image Edit를 써요. 기존 ComfyUI와 모델을 그대로 재사용해요.",
            ));
            ui.horizontal(|ui| {
                ui.label("ComfyUI");
                changed |= ui.text_edit_singleline(&mut settings.comfy_dir).changed();
            });
            ui.horizontal(|ui| {
                ui.label(crate::i18n::t2("ComfyUI port", "ComfyUI 포트"));
                changed |= ui.add(egui::DragValue::new(&mut settings.comfy_port).range(1..=65535)).changed();
            });
            ui.horizontal(|ui| {
                ui.label("LoRA");
                changed |= ui.text_edit_singleline(&mut settings.lora).changed();
            });
            ui.horizontal(|ui| {
                ui.label(crate::i18n::t2("LoRA strength", "LoRA 강도"));
                changed |= ui.add(egui::Slider::new(&mut settings.lora_strength, 0.0..=2.0)).changed();
            });
            ui.collapsing(crate::i18n::t2("Model files", "모델 파일"), |ui| {
                for (label, field) in [
                    ("Krea 2", &mut settings.krea_model),
                    ("Krea CLIP", &mut settings.krea_clip),
                    ("Krea VAE", &mut settings.krea_vae),
                    ("MOSS", &mut settings.moss_model),
                    ("MOSS CLIP", &mut settings.moss_clip),
                    ("MOSS VAE", &mut settings.moss_vae),
                    ("MOSS Edit LoRA", &mut settings.moss_edit_lora),
                ] {
                    ui.horizontal(|ui| {
                        ui.label(label);
                        changed |= ui.text_edit_singleline(field).changed();
                    });
                }
            });
            if !st.note.is_empty() {
                ui.label(&st.note);
            }
            if changed {
                st.settings = Some(settings_owned.clone());
                if let Err(e) = photocraft_engine::ai_settings::save(&settings_owned) {
                    st.note = e;
                }
            }
        });
}
