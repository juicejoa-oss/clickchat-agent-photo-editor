//! 미니패널 모드: 창을 작은 패널로 줄여 AI 작업 큐 상태(대기·실행·완료,
//! 진행률)만 보여준다. 에이전트가 `CLICKCHAT_MINI=1`로 실행하면 미니패널로
//! 시작하고, 패널에서 전체 화면 복원·최소화로 전환할 수 있다. 일반 모드에서는
//! 왼쪽 아래 "미니패널" 버튼으로 들어간다.

use std::sync::{Arc, Mutex};

use crate::PhotocraftApp;

#[derive(Default)]
struct MiniState {
    /// None이면 아직 시작 모드를 정하지 않은 상태 (환경변수를 한 번만 읽는다).
    active: Option<bool>,
    /// 미니패널로 줄이기 전 창 크기 (복원용).
    saved_size: Option<egui::Vec2>,
}

fn state(ctx: &egui::Context) -> Arc<Mutex<MiniState>> {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<MiniState>>>(egui::Id::unique("clickchat-mini-panel")).clone())
}

const MINI_SIZE: egui::Vec2 = egui::vec2(380.0, 300.0);

fn enter(ctx: &egui::Context, st: &mut MiniState) {
    st.saved_size = Some(ctx.content_rect().size());
    st.active = Some(true);
    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(MINI_SIZE));
}

fn exit(ctx: &egui::Context, st: &mut MiniState) {
    st.active = Some(false);
    let size = st.saved_size.take().unwrap_or(egui::vec2(1280.0, 860.0));
    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size.max(egui::vec2(900.0, 600.0))));
}

/// 위쪽 제목 바 아이콘에서 미니패널을 켜고 끈다.
pub fn toggle(ctx: &egui::Context) {
    let shared = state(ctx);
    if let Ok(mut st) = shared.lock() {
        if st.active == Some(true) {
            exit(ctx, &mut st);
        } else {
            enter(ctx, &mut st);
        }
    }
}

pub fn is_active(ctx: &egui::Context) -> bool {
    state(ctx).lock().map(|st| st.active == Some(true)).unwrap_or(false)
}

/// 매 프레임 호출한다.
pub fn show(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    let shared = state(&ctx);
    let Ok(mut st) = shared.lock() else { return };
    if st.active.is_none() {
        // 에이전트가 CLICKCHAT_MINI=1로 실행하면 미니패널로 시작한다.
        let mini = std::env::var_os("CLICKCHAT_MINI").is_some_and(|v| v != "0");
        st.active = Some(false);
        if mini {
            enter(&ctx, &mut st);
        }
    }
    if st.active != Some(true) {
        // 진입은 위쪽 제목 바 아이콘으로만 한다 (왼쪽 아래 겹침 제거).
        return;
    }

    // 미니패널: 창 전체를 덮는 큐 상태 패널.
    let jobs: Vec<_> = app.session.jobs_with_recent().into_iter().filter(|job| job.command == "edit.aiFill").collect();
    let marks = crate::agent_status::list_jobs();
    let waiting = jobs.iter().filter(|job| job.state == "running" && job.progress <= 0.2).count()
        + marks.iter().filter(|m| matches!(m.state.as_str(), "marked" | "queued")).count();
    let running = jobs.iter().filter(|job| job.state == "running" && job.progress > 0.2).count() + marks.iter().filter(|m| m.state == "working").count();
    let done = jobs.iter().filter(|job| job.state == "done").count() + marks.iter().filter(|m| matches!(m.state.as_str(), "done" | "imported")).count();
    let failed = jobs.iter().filter(|job| job.state == "failed").count() + marks.iter().filter(|m| m.state == "failed").count();
    if running + waiting > 0 {
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
    }
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::unique("clickchat-mini-panel-area")).order(egui::Order::Foreground).fixed_pos(screen.min).show(&ctx, |ui| {
        ui.painter().rect_filled(screen, 0.0, egui::Color32::from_rgb(24, 24, 28));
        let mut panel = ui.new_child(egui::UiBuilder::new().max_rect(screen.shrink(16.0)).layout(egui::Layout::top_down(egui::Align::LEFT)));
        panel.horizontal(|ui| {
            ui.heading("PhotoJanMang");
            ui.label(egui::RichText::new(crate::i18n::t2("Mini panel", "미니패널")).weak());
        });
        panel.add_space(6.0);
        let summary = if crate::i18n::current().code() == "ko" {
            format!("뮤즈 작업  지목 {waiting} · 실행 {running} · 완료 {done}{}", if failed > 0 { format!(" · 실패 {failed}") } else { String::new() })
        } else {
            format!("Muse jobs  marked {waiting} · running {running} · done {done}{}", if failed > 0 { format!(" · failed {failed}") } else { String::new() })
        };
        panel.label(egui::RichText::new(summary).size(16.0).strong());
        if let Some(job) = jobs.iter().filter(|job| job.state == "running").max_by(|a, b| a.progress.total_cmp(&b.progress)) {
            let fraction = job.progress.clamp(0.0, 1.0);
            panel.add(egui::ProgressBar::new(fraction).desired_width(screen.width() - 32.0).text(format!("{:.0}%", (fraction * 100.0).floor())));
        }
        panel.add_space(4.0);
        for job in jobs.iter().rev().take(5) {
            let label = match job.state {
                "running" if job.progress <= 0.2 => crate::i18n::t2("Queued", "대기 중"),
                "running" => crate::i18n::t2("Running", "실행 중"),
                "done" => crate::i18n::t2("Done", "완료"),
                "failed" => crate::i18n::t2("Failed", "실패"),
                other => other,
            };
            panel.horizontal(|ui| {
                ui.label(egui::RichText::new(label).weak());
                ui.label(&job.label);
            });
        }
        let error_color = panel.visuals().error_fg_color;
        let mut retry: Option<String> = None;
        for mark in marks.iter().rev().take(5) {
            panel.horizontal(|ui| {
                ui.label(egui::RichText::new(&mark.state).weak());
                ui.label(&mark.document_name);
                if mark.is_active() {
                    ui.label(format!("{:.0}%", mark.percent()));
                }
                if let (Some(pos), Some(total)) = (mark.queue_position, mark.queue_total)
                    && mark.is_active()
                {
                    ui.label(egui::RichText::new(format!("({pos}/{total})")).weak());
                }
                if mark.state == "failed" && ui.small_button("Retry").clicked() {
                    retry = Some(mark.id.clone());
                }
            });
            if mark.state == "working" {
                let text = match &mark.message {
                    Some(message) => format!("{:.0}%  {message}", mark.percent()),
                    None => format!("{:.0}%", mark.percent()),
                };
                panel.add(egui::ProgressBar::new(mark.percent() / 100.0).desired_width(screen.width() - 32.0).text(text));
            }
            if let Some(error) = &mark.error
                && mark.state == "failed"
            {
                panel.label(egui::RichText::new(error).color(error_color));
            }
        }
        if let Some(id) = retry {
            let _ = crate::agent_status::request_retry(&id);
        }
        if jobs.is_empty() && marks.is_empty() {
            panel.label(crate::i18n::t2("No marks yet.", "아직 지목한 영역이 없어요."));
        }
        panel.add_space(10.0);
        panel.horizontal(|ui| {
            if ui.button(crate::i18n::t2("⛶ Full window", "⛶ 전체 화면")).clicked() {
                exit(&ctx, &mut st);
            }
            if ui.button(crate::i18n::t2("— Minimize", "— 최소화")).clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
            if ui.button(crate::i18n::t2("Maximize", "최대화")).clicked() {
                exit(&ctx, &mut st);
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
            }
        });
    });
}
