//! 딸각 AI 작업 큐: 지시한 작업들의 대기·실행·완료·실패 상태를 한눈에 보여주는 창.
//! 작업이 실행 중이거나 최근에 끝난 AI 작업이 있을 때만 나타난다. 사용자는 이 창을
//! 보면서도 캔버스에서 다음 영역을 지목해 또 지시할 수 있다 (비동기 큐).
//!
//! 영속 큐(`photocraft_engine::ai_queue`)에 남은 지난 세션 작업도 함께 보여준다:
//! 앱을 껐다 켜도 실패·중단된 지시를 고쳐 다시 넣거나, 완료된 기록을 지울 수 있다.

use std::sync::{Arc, Mutex};

use photocraft_engine::ai_queue::{self, PersistedAiJob};
use photocraft_engine::jobs::JobId;

use crate::PhotocraftApp;

#[derive(Default)]
struct QueueUiState {
    /// 영속 큐 목록 캐시와 마지막으로 읽은 시각(egui 시간). 매 프레임 폴더를
    /// 읽지 않도록 2초 간격으로만 새로 읽는다.
    persisted: Vec<PersistedAiJob>,
    refreshed_at: f64,
    dirty: bool,
    /// 지시 고쳐 재시도 편집 중인 작업 id와 편집 중인 지시문.
    retry: Option<(String, String)>,
    /// 펼쳐진 상태인지. 기본은 상태 요약만 작게 보인다.
    expanded: bool,
}

fn state(ctx: &egui::Context) -> Arc<Mutex<QueueUiState>> {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<QueueUiState>>>(egui::Id::unique("ttalgak-ai-queue-state")).clone())
}

enum Action {
    Cancel(JobId),
    Remove(String),
    ClearFinished,
    ToggleRetry(String, String),
    SubmitRetry(String, String),
    CloseRetry,
}

fn state_label(state: &str) -> &str {
    match state {
        "queued" => crate::i18n::t2("Queued", "대기 중"),
        "running" => crate::i18n::t2("Running", "실행 중"),
        "done" => crate::i18n::t2("Done", "완료"),
        "failed" => crate::i18n::t2("Failed", "실패"),
        "cancelled" => crate::i18n::t2("Cancelled", "취소됨"),
        "interrupted" => crate::i18n::t2("Interrupted", "중단됨"),
        other => other,
    }
}

/// 캔버스 태스크바 둘째 줄: AI 작업 수행 정도(대기·실행·완료·실패 개수와
/// 실행 중 작업의 진행률)를 버튼 줄 아래에 작게 보여준다. AI 작업이 없으면
/// 줄 자체를 만들지 않는다.
///
/// 둘째 줄 위치는 여기서 직접 할당한다. craft 바 본문에서 `ui.end_row()`를
/// 부르면 커서가 영역 바닥으로 이동해 바가 화면 높이만큼 늘어난다.
pub(crate) fn has_ai_jobs(app: &PhotocraftApp) -> bool {
    app.session.jobs_with_recent().iter().any(|job| job.command == "edit.aiFill")
}

pub(crate) fn task_bar_progress(app: &PhotocraftApp, ui: &mut egui::Ui) {
    let jobs: Vec<_> = app.session.jobs_with_recent().into_iter().filter(|job| job.command == "edit.aiFill").collect();
    if jobs.is_empty() {
        return;
    }
    let waiting = jobs.iter().filter(|job| job.state == "running" && job.progress <= 0.2).count();
    let running = jobs.iter().filter(|job| job.state == "running" && job.progress > 0.2).count();
    let done = jobs.iter().filter(|job| job.state == "done").count();
    let failed = jobs.iter().filter(|job| job.state == "failed").count();
    let summary = if crate::i18n::current().code() == "ko" {
        format!(
            "AI 작업  대기 {waiting} · 실행 {running} · 완료 {done}{}",
            if failed > 0 { format!(" · 실패 {failed}") } else { String::new() }
        )
    } else {
        format!(
            "AI jobs  queued {waiting} · running {running} · done {done}{}",
            if failed > 0 { format!(" · failed {failed}") } else { String::new() }
        )
    };
    // 버튼 줄(지금까지 쌓인 내용) 바로 아래 한 줄 높이만 할당한다.
    let content = ui.min_rect();
    let top = content.bottom() + ui.spacing().item_spacing.y;
    let height = ui.spacing().interact_size.y;
    let rect = egui::Rect::from_min_size(egui::pos2(ui.max_rect().left(), top), egui::vec2(content.width().max(340.0), height));
    ui.allocate_rect(rect, egui::Sense::empty());
    let mut row = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::left_to_right(egui::Align::Center)));
    row.label(egui::RichText::new(summary).small());
    if let Some(job) = jobs.iter().filter(|job| job.state == "running").max_by(|a, b| a.progress.total_cmp(&b.progress)) {
        let fraction = job.progress.clamp(0.0, 1.0);
        row.add(egui::ProgressBar::new(fraction).desired_width(140.0).desired_height(height).text(format!("{:.0}%", (fraction * 100.0).floor())));
    }
}

/// AI 지시 작업만 골라 큐 창을 그린다.
pub fn show(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let jobs: Vec<_> = app.session.jobs_with_recent().into_iter().filter(|job| job.command == "edit.aiFill").collect();
    let state = state(ui.ctx());
    let now = ui.ctx().input(|i| i.time);
    let (persisted, mut retry) = {
        let Ok(mut guard) = state.lock() else { return };
        if guard.dirty || now - guard.refreshed_at > 2.0 {
            guard.persisted = ai_queue::list();
            guard.refreshed_at = now;
            guard.dirty = false;
        }
        (guard.persisted.clone(), guard.retry.clone())
    };
    // 현재 세션 작업은 라이브 목록이 이미 보여주므로 영속 목록에서 뺀다.
    // (최근 목록에서 밀려난 종료 작업은 영속 기록으로 다시 나타난다.)
    let live_ids: Vec<u64> = jobs.iter().map(|job| job.id.0).collect();
    let persisted: Vec<_> =
        persisted.into_iter().filter(|job| !(job.session_id == ai_queue::session_id() && job.engine_job_id.is_some_and(|id| live_ids.contains(&id)))).collect();
    if jobs.is_empty() && persisted.is_empty() {
        return;
    }
    let running = jobs.iter().filter(|job| job.state == "running").count();
    let waiting = jobs.iter().filter(|job| job.state == "running" && job.progress <= 0.2).count();
    let done = jobs.iter().filter(|job| job.state == "done").count()
        + persisted.iter().filter(|job| job.state == "done").count();
    let failed = jobs.iter().filter(|job| job.state == "failed").count()
        + persisted.iter().filter(|job| matches!(job.state.as_str(), "failed" | "interrupted")).count();
    let expanded = state.lock().map(|guard| guard.expanded).unwrap_or(false);
    let title = crate::i18n::t2("AI job queue", "AI 작업 큐").to_owned();
    let has_finished = persisted.iter().any(|job| matches!(job.state.as_str(), "done" | "cancelled"));
    let mut action = None;
    let mut toggle_expanded = false;
    egui::Window::new(title)
        .id(egui::Id::unique("ttalgak-ai-queue"))
        .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -48.0))
        .resizable(false)
        .collapsible(false)
        .title_bar(false)
        .show(ui.ctx(), |ui| {
            // 기본은 상태 요약만 작게. 클릭하면 펼쳐진다.
            let summary = if crate::i18n::current().code() == "ko" {
                format!(
                    "AI 작업  대기 {waiting} · 실행 {running} · 완료 {done}{}  {}",
                    if failed > 0 { format!(" · 실패 {failed}") } else { String::new() },
                    if expanded { "▾" } else { "▸" }
                )
            } else {
                format!(
                    "AI jobs  queued {waiting} · running {running} · done {done}{}  {}",
                    if failed > 0 { format!(" · failed {failed}") } else { String::new() },
                    if expanded { "▾" } else { "▸" }
                )
            };
            if ui.small_button(summary).clicked() {
                toggle_expanded = true;
            }
            if !expanded {
                return;
            }
            ui.set_max_width(360.0);
            for job in jobs.iter().rev().take(8) {
                ui.horizontal(|ui| {
                    let state = match job.state {
                        "running" if job.progress <= 0.2 => crate::i18n::t2("Queued", "대기 중"),
                        other => state_label(other),
                    };
                    ui.label(state);
                    ui.label(&job.label);
                    if job.state == "running" && ui.small_button(crate::i18n::t2("Cancel", "취소")).clicked() {
                        action = Some(Action::Cancel(job.id));
                    }
                });
                if job.state == "running" {
                    ui.add(egui::ProgressBar::new(job.progress.clamp(0.0, 1.0)).text(&job.message));
                }
                if let Some(error) = &job.error {
                    ui.label(egui::RichText::new(error).color(ui.visuals().error_fg_color));
                }
            }
            if !persisted.is_empty() {
                if !jobs.is_empty() {
                    ui.separator();
                    ui.label(crate::i18n::t2("Past jobs (kept across restarts)", "지난 작업 (앱을 껐다 켜도 남아요)"));
                }
                for job in persisted.iter().rev().take(10) {
                    ui.horizontal(|ui| {
                        ui.label(state_label(&job.state));
                        ui.label(&job.label);
                    });
                    if !job.document_name.is_empty() {
                        ui.label(egui::RichText::new(&job.document_name).weak());
                    }
                    if job.result_file.is_some() {
                        ui.label(egui::RichText::new(crate::i18n::t2("Result image saved in the job folder", "결과 이미지가 작업 폴더에 저장돼 있어요")).weak());
                    }
                    if let Some(error) = &job.error {
                        ui.label(egui::RichText::new(error).color(ui.visuals().error_fg_color));
                    }
                    ui.horizontal(|ui| {
                        if matches!(job.state.as_str(), "failed" | "interrupted" | "cancelled") && ui.small_button(crate::i18n::t2("Edit instruction and retry", "지시 고쳐 재시도")).clicked() {
                            action = Some(Action::ToggleRetry(job.id.clone(), job.prompt.clone()));
                        }
                        if job.is_terminal() && ui.small_button(crate::i18n::t2("Remove", "지우기")).clicked() {
                            action = Some(Action::Remove(job.id.clone()));
                        }
                    });
                    if let Some((retry_id, text)) = &mut retry
                        && *retry_id == job.id
                    {
                        ui.add(egui::TextEdit::multiline(text).desired_rows(2).desired_width(330.0));
                        ui.label(egui::RichText::new(crate::i18n::t2("Re-queues into the current selection.", "지금 선택한 영역에 다시 넣어요.")).weak());
                        ui.horizontal(|ui| {
                            if ui.small_button(crate::i18n::t2("Queue again", "다시 큐에 넣기")).clicked() {
                                action = Some(Action::SubmitRetry(job.id.clone(), text.clone()));
                            }
                            if ui.small_button(crate::i18n::t2("Close", "닫기")).clicked() {
                                action = Some(Action::CloseRetry);
                            }
                        });
                    }
                }
            }
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(crate::i18n::t2("Point at the next area and instruct again.", "다음 영역을 지목해 또 지시할 수 있어요."));
                if has_finished && ui.small_button(crate::i18n::t2("Clear finished", "완료 정리")).clicked() {
                    action = Some(Action::ClearFinished);
                }
            });
        });
    if toggle_expanded
        && let Ok(mut guard) = state.lock()
    {
        guard.expanded = !guard.expanded;
    }
    // 편집 중인 지시문을 상태에 되돌려 놓는다 (다음 프레임에도 이어진다).
    if let Ok(mut guard) = state.lock()
        && guard.retry.is_some()
    {
        guard.retry = retry;
    }
    let Some(action) = action else { return };
    let mark_dirty = |state: &Arc<Mutex<QueueUiState>>| {
        if let Ok(mut guard) = state.lock() {
            guard.dirty = true;
        }
    };
    match action {
        Action::Cancel(id) => {
            crate::jobs_ui::cancel(app, id);
        }
        Action::Remove(id) => {
            ai_queue::remove(&id);
            mark_dirty(&state);
        }
        Action::ClearFinished => {
            ai_queue::clear_finished();
            mark_dirty(&state);
        }
        Action::ToggleRetry(id, prompt) => {
            if let Ok(mut guard) = state.lock() {
                guard.retry = if guard.retry.as_ref().is_some_and(|(open, _)| *open == id) { None } else { Some((id, prompt)) };
            }
        }
        Action::CloseRetry => {
            if let Ok(mut guard) = state.lock() {
                guard.retry = None;
            }
        }
        Action::SubmitRetry(id, prompt) => {
            let prompt = prompt.trim().to_owned();
            if prompt.is_empty() {
                app.ui.status = crate::i18n::t2("Enter an instruction.", "지시를 입력해 주세요.").into();
                app.ui.status_error = true;
                return;
            }
            let saved = ai_queue::list().into_iter().find(|job| job.id == id);
            let mut params = serde_json::json!({ "prompt": prompt });
            if let Some(saved) = &saved {
                if let Some(quality) = &saved.quality {
                    params["quality"] = serde_json::json!(quality);
                }
                if let Some(softness) = saved.softness {
                    params["softness"] = serde_json::json!(softness);
                }
            }
            if let Some(reference) = ai_queue::reference_png(&id) {
                use base64::Engine as _;
                params["referencePng"] = serde_json::json!(base64::engine::general_purpose::STANDARD.encode(reference));
            }
            match crate::jobs_ui::run(app, "edit.aiFill", params) {
                Ok(_) => {
                    crate::bridge_status::ensure_started();
                    app.ui.status = crate::i18n::t2("AI job queued again.", "AI 작업을 큐에 다시 넣었어요.").into();
                    app.ui.status_error = false;
                    if let Ok(mut guard) = state.lock() {
                        guard.retry = None;
                        guard.dirty = true;
                    }
                }
                Err(error) => {
                    app.ui.status = error;
                    app.ui.status_error = true;
                }
            }
        }
    }
}
