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
    marks: Vec<crate::agent_status::AgentJobStatus>,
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
    Retry(String),
    CancelMark(String),
}

fn state_label(state: &str) -> &str {
    match state {
        "queued" => crate::i18n::t2("Queued", "대기 중"),
        "marked" => crate::i18n::t2("Marked", "지목됨"),
        "working" => crate::i18n::t2("Working", "작업 중"),
        "imported" => crate::i18n::t2("Imported", "가져옴"),
        "running" => crate::i18n::t2("Running", "실행 중"),
        "done" => crate::i18n::t2("Done", "완료"),
        "failed" => crate::i18n::t2("Failed", "실패"),
        "cancelled" => crate::i18n::t2("Cancelled", "취소됨"),
        "interrupted" => crate::i18n::t2("Interrupted", "중단됨"),
        other => other,
    }
}

/// 접힌 요약은 누적 개수가 아니라 지금 상태 하나만 보여준다.
/// 옛 done/failed/queued 기록은 펼친 목록에서만 보인다. 그래야 새
/// 작업이 도는 동안 옛 실패 숫자가 지금 실패한 것처럼 보이지 않는다.
/// `live`는 현재 세션 작업 (state, progress 0.0~1.0, error) 목록이다.
fn summary_text(marks: &[crate::agent_status::AgentJobStatus], live: &[(&str, f32, Option<&str>)], ko: bool) -> String {
    let working_percent = marks
        .iter()
        .filter(|m| m.state == "working")
        .map(|m| m.percent())
        .chain(live.iter().filter(|(state, progress, _)| *state == "running" && *progress > 0.2).map(|(_, progress, _)| progress * 100.0))
        .max_by(f32::total_cmp);
    let waiting = marks.iter().filter(|m| matches!(m.state.as_str(), "marked" | "queued")).count()
        + live.iter().filter(|(state, progress, _)| *state == "running" && *progress <= 0.2).count();
    if let Some(percent) = working_percent {
        let extra = if waiting > 0 { if ko { format!(" · 대기 {waiting}") } else { format!(" · {waiting} queued") } } else { String::new() };
        return if ko { format!("뮤즈 작업 · 작업 중 {percent:.0}%{extra}") } else { format!("Muse job · Working {percent:.0}%{extra}") };
    }
    if waiting > 0 {
        return if ko {
            if waiting > 1 { format!("뮤즈 작업 · 지목 {waiting} · 대기 중") } else { "뮤즈 작업 · 지목됨 · 대기 중".into() }
        } else if waiting > 1 {
            format!("Muse jobs · {waiting} marked · waiting")
        } else {
            "Muse job · Marked · waiting".into()
        };
    }
    // 활성 작업이 없으면 가장 최근 지목의 결과만 보여준다. 영속 큐의
    // 지난 세션 기록은 요약에 넣지 않는다.
    if let Some(mark) = marks.iter().rev().find(|m| matches!(m.state.as_str(), "done" | "imported" | "failed" | "cancelled")) {
        return match mark.state.as_str() {
            "failed" => {
                let reason: String = mark.error.as_deref().unwrap_or_default().chars().take(48).collect();
                if ko { format!("뮤즈 작업 · 실패: {reason}") } else { format!("Muse job · Failed: {reason}") }
            }
            "cancelled" => {
                if ko {
                    "뮤즈 작업 · 취소됨".into()
                } else {
                    "Muse job · Cancelled".into()
                }
            }
            _ => {
                if ko {
                    "뮤즈 작업 · 완료".into()
                } else {
                    "Muse job · Done".into()
                }
            }
        };
    }
    if let Some((state, _, error)) = live.iter().rev().find(|(state, _, _)| matches!(*state, "done" | "failed" | "cancelled")) {
        return match *state {
            "failed" => {
                let reason: String = error.unwrap_or_default().chars().take(48).collect();
                if ko { format!("뮤즈 작업 · 실패: {reason}") } else { format!("Muse job · Failed: {reason}") }
            }
            "cancelled" => {
                if ko {
                    "뮤즈 작업 · 취소됨".into()
                } else {
                    "Muse job · Cancelled".into()
                }
            }
            _ => {
                if ko {
                    "뮤즈 작업 · 완료".into()
                } else {
                    "Muse job · Done".into()
                }
            }
        };
    }
    if ko { "뮤즈 작업".into() } else { "Muse jobs".into() }
}

/// 지금 대기열에 속하는 작업만 추린다. 옛 marked 잔재(그 뒤에 끝난
/// 작업이 있는 지목)는 누적 숫자로 세지 않는다. working/queued는
/// 언제 시작했든 지금 작업이고, 끝난 작업은 가장 최근 하나만 남긴다.
fn current_marks(marks: &[crate::agent_status::AgentJobStatus]) -> Vec<crate::agent_status::AgentJobStatus> {
    let latest_terminal_created = marks
        .iter()
        .filter(|m| matches!(m.state.as_str(), "done" | "imported" | "failed" | "cancelled"))
        .map(|m| m.created_at_ms)
        .max();
    let latest_terminal_id = marks
        .iter()
        .rev()
        .find(|m| matches!(m.state.as_str(), "done" | "imported" | "failed" | "cancelled"))
        .map(|m| m.id.clone());
    marks
        .iter()
        .filter(|m| match m.state.as_str() {
            "working" | "queued" => true,
            "marked" => latest_terminal_created.is_none_or(|t| m.created_at_ms >= t),
            "done" | "imported" | "failed" | "cancelled" => Some(&m.id) == latest_terminal_id.as_ref(),
            _ => false,
        })
        .cloned()
        .collect()
}

/// 펼친 목록에서 옛 기록을 지금 작업과 구분하는 상대 시간.
fn age_label(created_at_ms: u64, now_ms: u64) -> String {
    if created_at_ms == 0 || now_ms <= created_at_ms {
        return String::new();
    }
    let minutes = (now_ms - created_at_ms) / 60_000;
    match minutes {
        0 => "just now".into(),
        1..=59 => format!("{minutes}m ago"),
        60..=1439 => format!("{}h ago", minutes / 60),
        _ => format!("{}d ago", minutes / 1440),
    }
}

/// 뮤즈 작업 큐 창을 그린다. 지목 표시와 상태만 보여준다.
pub fn show(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let jobs: Vec<_> = app.session.jobs_with_recent().into_iter().filter(|job| job.command == "edit.aiFill").collect();
    let state = state(ui.ctx());
    let now = ui.ctx().input(|i| i.time);
    let (persisted, all_marks) = {
        let Ok(mut guard) = state.lock() else { return };
        if guard.dirty || now - guard.refreshed_at > 1.0 {
            guard.persisted = ai_queue::list();
            guard.marks = crate::agent_status::list_jobs();
            guard.refreshed_at = now;
            guard.dirty = false;
        }
        (guard.persisted.clone(), guard.marks.clone())
    };
    // 현재 세션 작업은 라이브 목록이 이미 보여주므로 영속 목록에서 뺀다.
    // (최근 목록에서 밀려난 종료 작업은 영속 기록으로 다시 나타난다.)
    let live_ids: Vec<u64> = jobs.iter().map(|job| job.id.0).collect();
    let persisted: Vec<_> =
        persisted.into_iter().filter(|job| !(job.session_id == ai_queue::session_id() && job.engine_job_id.is_some_and(|id| live_ids.contains(&id)))).collect();
    let marks = current_marks(&all_marks);
    if jobs.is_empty() && persisted.is_empty() && marks.is_empty() {
        return;
    }
    // 진행 중인 작업이 있으면 퍼센티지가 갱신되도록 주기적으로 다시 그린다.
    if marks.iter().any(|m| m.is_active()) {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(700));
    }
    let expanded = state.lock().map(|guard| guard.expanded).unwrap_or(false);
    let title = crate::i18n::t2("Muse job queue", "뮤즈 작업 큐").to_owned();
    let has_finished = persisted.iter().any(|job| matches!(job.state.as_str(), "done" | "cancelled"));
    let mut action = None;
    let mut toggle_expanded = false;
    // Muse 웹뷰 스트립이 열려 있으면 그 왼쪽에 붙인다. 오른쪽 아래에
    // 그대로 두면 네이티브 웹뷰 아래로 들어가 대기열이 안 보인다.
    let queue_offset_x = match crate::muse_panel::strip_left(ui.ctx()) {
        Some(strip_left) => strip_left - ui.ctx().content_rect().right() - 16.0,
        None => -16.0,
    };
    egui::Window::new(title)
        .id(egui::Id::unique("ttalgak-ai-queue"))
        .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(queue_offset_x, -48.0))
        .resizable(false)
        .collapsible(false)
        .title_bar(false)
        .show(ui.ctx(), |ui| {
            // 기본은 지금 상태 하나만 작게. 클릭하면 펼쳐져 옛 기록까지
            // 보인다. 누적 개수는 요약에 넣지 않는다.
            let live: Vec<(&str, f32, Option<&str>)> = jobs.iter().map(|job| (job.state, job.progress, job.error.as_deref())).collect();
            let summary = format!("{}  {}", summary_text(&marks, &live, crate::i18n::current().code() == "ko"), if expanded { "▾" } else { "▸" });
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
            for mark in marks.iter().rev().take(8) {
                ui.horizontal(|ui| {
                    ui.label(state_label(&mark.state));
                    ui.label(if mark.kind.as_deref() == Some("character_sheet") {
                        crate::i18n::t2("Character sheet", "캐릭터시트")
                    } else if mark.whole_document {
                        crate::i18n::t2("Whole document", "전체 문서")
                    } else {
                        crate::i18n::t2("Marked area", "지목한 영역")
                    });
                    ui.label(egui::RichText::new(&mark.document_name).weak());
                    let age = age_label(
                        mark.created_at_ms,
                        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
                    );
                    if !age.is_empty() {
                        ui.label(egui::RichText::new(age).weak());
                    }
                    if let (Some(pos), Some(total)) = (mark.queue_position, mark.queue_total)
                        && mark.is_active()
                    {
                        ui.label(egui::RichText::new(format!("({pos}/{total} in queue)")).weak());
                    }
                    if mark.state == "failed" && ui.small_button("Retry").clicked() {
                        action = Some(Action::Retry(mark.id.clone()));
                    }
                    if mark.is_active() && !mark.cancel_requested && ui.small_button(crate::i18n::t2("Cancel", "취소")).clicked() {
                        action = Some(Action::CancelMark(mark.id.clone()));
                    }
                });
                if mark.is_active() || mark.state == "done" {
                    let text = match &mark.message {
                        Some(message) => format!("{:.0}%  {message}", mark.percent()),
                        None => format!("{:.0}%", mark.percent()),
                    };
                    ui.add(egui::ProgressBar::new(mark.percent() / 100.0).text(text));
                }
                if mark.retry_requested && mark.state != "failed" {
                    ui.label(egui::RichText::new("Retry requested. Waiting for Muse to pick it up.").weak());
                }
                if let Some(error) = &mark.error
                    && mark.state == "failed"
                {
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
                        ui.label(
                            egui::RichText::new(crate::i18n::t2("Result image saved in the job folder", "결과 이미지가 작업 폴더에 저장돼 있어요")).weak(),
                        );
                    }
                    if let Some(error) = &job.error {
                        ui.label(egui::RichText::new(error).color(ui.visuals().error_fg_color));
                    }
                    ui.horizontal(|ui| {
                        if job.is_terminal() && ui.small_button(crate::i18n::t2("Remove", "지우기")).clicked() {
                            action = Some(Action::Remove(job.id.clone()));
                        }
                    });
                }
            }
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(crate::i18n::t2("Mark an area, then tell Muse in the chat.", "영역을 지목하고 뮤즈에게 채팅으로 지시하세요."));
                if has_finished && ui.small_button(crate::i18n::t2("Clear finished", "완료 정리")).clicked() {
                    action = Some(Action::ClearFinished);
                }
            });
        });
    if toggle_expanded && let Ok(mut guard) = state.lock() {
        guard.expanded = !guard.expanded;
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
        Action::CancelMark(id) => {
            match crate::agent_status::request_cancel(&id) {
                Ok(()) => {
                    app.ui.status = "Cancel requested.".into();
                    app.ui.status_error = false;
                }
                Err(e) => crate::notices::error(app, e),
            }
            mark_dirty(&state);
        }
        Action::Retry(id) => {
            match crate::agent_status::request_retry(&id) {
                Ok(()) => {
                    app.ui.status = "Retry requested. Muse will pick the job up again.".into();
                    app.ui.status_error = false;
                }
                Err(e) => crate::notices::error(app, e),
            }
            mark_dirty(&state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mark(state: &str) -> crate::agent_status::AgentJobStatus {
        crate::agent_status::AgentJobStatus { state: state.into(), ..Default::default() }
    }

    #[test]
    fn summary_shows_current_work_not_cumulative_counts() {
        // 옛 실패·완료·지목이 쌓여 있어도 지금 도는 작업만 보인다.
        let mut working = mark("working");
        working.progress_percent = Some(42.0);
        let mut failed = mark("failed");
        failed.error = Some("old failure".into());
        let marks = vec![failed, mark("imported"), mark("marked"), working];
        let summary = summary_text(&marks, &[], false);
        assert!(summary.contains("Working 42%"), "{summary}");
        assert!(!summary.contains("failed"), "old failure stays out of the summary: {summary}");
        assert!(!summary.contains("done"), "{summary}");
    }

    #[test]
    fn summary_falls_back_to_latest_result_only() {
        let mut failed = mark("failed");
        failed.error = Some("ComfyUI refused".into());
        assert_eq!(summary_text(&[mark("imported"), failed], &[], false), "Muse job · Failed: ComfyUI refused");
        assert_eq!(summary_text(&[mark("failed"), mark("imported")], &[], false), "Muse job · Done");
        assert_eq!(summary_text(&[mark("marked")], &[], false), "Muse job · Marked · waiting");
    }

    #[test]
    fn current_marks_drop_stale_marked_leftovers() {
        let mut old_marked = mark("marked");
        old_marked.id = "old".into();
        old_marked.created_at_ms = 100;
        let mut done = mark("imported");
        done.id = "done".into();
        done.created_at_ms = 200;
        let mut new_marked = mark("marked");
        new_marked.id = "new".into();
        new_marked.created_at_ms = 300;
        let current = current_marks(&[old_marked, done, new_marked]);
        let ids: Vec<&str> = current.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["done", "new"], "옛 marked 잔재는 대기 숫자에 안 들어간다");
        assert_eq!(summary_text(&current, &[], false), "Muse job · Marked · waiting");
    }

    #[test]
    fn age_label_separates_old_records() {
        assert_eq!(age_label(0, 1_000_000), "");
        assert_eq!(age_label(1_000_000, 1_000_000 + 30 * 60_000), "30m ago");
        assert_eq!(age_label(1_000_000, 1_000_000 + 3 * 86_400_000), "3d ago");
    }
}
