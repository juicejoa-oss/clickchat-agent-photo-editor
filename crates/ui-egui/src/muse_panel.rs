//! 오른쪽 Muse 패널: 대화(웹뷰 자리)와 AI 백엔드·모델 설정.
//!
//! 웹뷰 내장(wry/WebView2 자식 창)은 로그인 유지 스파이크 후 확정한다.
//! 그 전에는 muse.ai를 앱 모드 창으로 여는 버튼을 두고, 패널 아래에
//! 백엔드·양자화 등급·LoRA 설정을 둔다. 생성 백엔드는 방향 전환 검토
//! 중이라 기본값이 미확정이며, tela 안은 127.0.0.1:8765 OpenAI 호환
//! API + MiniMax-H3-Image다.

use std::sync::{Arc, Mutex};

use photocraft_engine::ai_settings::{AiSettings, BackendKind, ModelTier, model_files};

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

fn open_muse_window() {
    // WebView2 내장 확정 전 임시 경로: Edge 앱 모드(없으면 기본 브라우저).
    #[cfg(windows)]
    {
        let spawned = std::process::Command::new("msedge")
            .args(["--app=https://muse.ai"])
            .spawn()
            .is_ok();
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
            ui.label(crate::i18n::t2(
                "Chat with Muse here. The embedded webview is being verified; for now it opens as an app window.",
                "여기서 Muse와 대화해요. 내장 웹뷰는 로그인 유지 확인 중이라, 지금은 앱 창으로 열려요.",
            ));
            if ui.button(crate::i18n::t2("Open Muse", "Muse 열기")).clicked() {
                open_muse_window();
            }
            ui.separator();
            ui.heading(crate::i18n::t2("AI backend & models", "AI 백엔드·모델"));
            let Some(mut settings_owned) = st.settings.clone() else { return };
            let settings = &mut settings_owned;
            let mut changed = false;
            ui.horizontal(|ui| {
                ui.label(crate::i18n::t2("Backend", "백엔드"));
                for (kind, label) in [(BackendKind::Tela, "tela + MiniMax-H3-Image")] {
                    if ui.selectable_label(settings.backend == kind, label).clicked() {
                        settings.backend = kind;
                        changed = true;
                    }
                }
            });
            ui.label(crate::i18n::t2(
                "tela = MiniMax-H3-Image only, OpenAI-compatible API on 127.0.0.1:8765.",
                "tela = MiniMax-H3-Image 전용, 127.0.0.1:8765 OpenAI 호환 API예요.",
            ));
            ui.horizontal(|ui| {
                ui.label(crate::i18n::t2("Quantization", "양자화 등급"));
                for (tier, label) in [
                    (ModelTier::Minimal, crate::i18n::t2("Minimal", "최소")),
                    (ModelTier::Balanced, crate::i18n::t2("Balanced", "균형")),
                    (ModelTier::Quality, crate::i18n::t2("Quality", "품질")),
                ] {
                    if ui.selectable_label(settings.tier == tier, label).clicked() {
                        settings.tier = tier;
                        changed = true;
                    }
                }
            });
            ui.label(crate::i18n::t2(
                "Minimal quantization is the default for low-spec PCs. Your agent can download a higher tier and upgrade.",
                "사양이 낮은 PC를 위해 최소 양자화가 기본이에요. 에이전트가 상위 등급을 받아 업그레이드할 수 있어요.",
            ));
            ui.horizontal(|ui| {
                ui.label("tela");
                changed |= ui.text_edit_singleline(&mut settings.tela_path).changed();
            });
            ui.horizontal(|ui| {
                ui.label(crate::i18n::t2("tela port", "tela 포트"));
                changed |= ui.add(egui::DragValue::new(&mut settings.tela_port).range(1..=65535)).changed();
            });
            ui.horizontal(|ui| {
                ui.label("LoRA");
                changed |= ui.text_edit_singleline(&mut settings.minimax_lora).changed();
            });
            ui.horizontal(|ui| {
                ui.label(crate::i18n::t2("LoRA strength", "LoRA 강도"));
                changed |= ui.add(egui::Slider::new(&mut settings.minimax_lora_strength, 0.0..=2.0)).changed();
            });
            let files = model_files(settings.tier);
            ui.collapsing(crate::i18n::t2("MiniMax model files (agent downloads)", "MiniMax 모델 파일 (에이전트 다운로드)"), |ui| {
                ui.label(format!("diffusion_models/{}", files.minimax_model));
                ui.label(format!("text_encoders/{}", files.minimax_clip));
                ui.label(format!("vae/{}", files.minimax_vae));
            });
            if ui.button(crate::i18n::t2("Ask agent to upgrade models", "에이전트에게 모델 업그레이드 요청")).clicked() {
                st.note = match photocraft_engine::ai_settings::write_upgrade_request(None) {
                    Ok(path) => format!("{}: {}", crate::i18n::t2("Upgrade request saved", "업그레이드 요청 저장됨"), path.display()),
                    Err(e) => e,
                };
            }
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
