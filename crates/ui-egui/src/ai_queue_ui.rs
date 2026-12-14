//! 딸각 AI 작업 큐: 지시한 작업들의 대기·실행·완료·실패 상태를 한눈에 보여주는 창.
//! 작업이 실행 중이거나 최근에 끝난 AI 작업이 있을 때만 나타난다. 사용자는 이 창을
//! 보면서도 캔버스에서 다음 영역을 지목해 또 지시할 수 있다 (비동기 큐).

use crate::PhotocraftApp;

/// AI 지시 작업만 골라 큐 창을 그린다.
pub fn show(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let jobs: Vec<_> = app
        .session
        .jobs_with_recent()
        .into_iter()
        .filter(|job| job.command == "edit.aiFill")
        .collect();
    if jobs.is_empty() {
        return;
    }
    let running = jobs.iter().filter(|job| job.state == "running").count();
    let title = if running > 0 {
        format!("AI 작업 큐 — 실행 중 {running}개")
    } else {
        "AI 작업 큐".to_owned()
    };
    let mut cancel = None;
    egui::Window::new(title)
        .id(egui::Id::unique("ttalgak-ai-queue"))
        .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -48.0))
        .resizable(false)
        .collapsible(true)
        .show(ui.ctx(), |ui| {
            ui.set_max_width(340.0);
            for job in jobs.iter().rev().take(8) {
                ui.horizontal(|ui| {
                    let state = match job.state {
                        "running" if job.progress <= 0.2 => "대기 중",
                        "running" => "실행 중",
                        "done" => "완료",
                        "failed" => "실패",
                        "cancelled" => "취소됨",
                        other => other,
                    };
                    ui.label(state);
                    ui.label(&job.label);
                    if job.state == "running" && ui.small_button("취소").clicked() {
                        cancel = Some(job.id);
                    }
                });
                if job.state == "running" {
                    ui.add(egui::ProgressBar::new(job.progress.clamp(0.0, 1.0)).text(&job.message));
                }
                if let Some(error) = &job.error {
                    ui.label(egui::RichText::new(error).color(ui.visuals().error_fg_color));
                }
            }
            ui.separator();
            ui.label("다음 영역을 지목해 또 지시할 수 있어요. 실패한 작업은 지시를 고쳐 다시 넣으세요.");
        });
    if let Some(id) = cancel {
        crate::jobs_ui::cancel(app, id);
    }
}
