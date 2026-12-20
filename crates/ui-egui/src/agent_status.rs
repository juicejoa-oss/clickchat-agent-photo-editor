//! 에이전트 작업 상태 파일 규격 (편집기 ↔ 에이전트 스크립트).
//!
//! 교환 폴더(`photocraft_engine::ai_queue::exchange_dir()`, 사용자 PC에서는
//! `D:\muse1\photojanmang`) 아래:
//!
//! ```text
//! inbox/<jobId>/job.json       편집기가 지목할 때 쓴다. state는 에이전트가 갱신한다.
//! inbox/<jobId>/input.png      전체 사진 맥락.
//! inbox/<jobId>/mask.png       지목 영역 마스크 (경계 부드럽게 기본 0).
//! inbox/<jobId>/reference.*    참조이미지 복사본 (있을 때만). 경로는 job.json의
//!                              referencePath/referenceFile과 reference.json에도 남는다.
//! inbox/<jobId>/status.json    에이전트가 진행 상황을 쓴다 (아래 규격).
//! inbox/<jobId>/retry.json     편집기가 다시 시도 요청을 남긴다 (아래 규격).
//! output/<jobId>/result.png    결과 이미지.
//! output/<jobId>/result.json   결과 메타 (기존 규격, import가 읽는다).
//! output/<jobId>/status.json   status.json은 여기 써도 된다 (inbox보다 우선).
//! ```
//!
//! ## status.json (에이전트 → 편집기)
//!
//! 진행이 바뀔 때마다(최소 단계 전환 시, 가능하면 ComfyUI 진행률마다)
//! 원자적으로(임시 파일 후 rename) 덮어쓴다. 모든 필드는 선택이지만
//! `state`와 `progressPercent`는 사실상 필수다.
//!
//! ```json
//! {
//!   "id": "mark-1730000000000-1234",
//!   "state": "working",
//!   "progressPercent": 42,
//!   "message": "Generating (step 8/20)",
//!   "error": null,
//!   "queuePosition": 1,
//!   "queueTotal": 3,
//!   "documentName": "photo.jpg",
//!   "updatedAtMs": 1730000000000
//! }
//! ```
//!
//! - `state`: `queued` | `marked` | `working` | `done` | `failed` | `imported`.
//!   (`marked`는 지목만 되고 아직 안 집어간 상태 = 대기열 맨 뒤로 취급.)
//! - `progressPercent`: 0~100 숫자. 대신 `progress`(0.0~1.0)를 써도 읽는다.
//!   없으면 상태로 추정한다 (marked/queued 0, done/imported 100).
//! - `message`: 지금 단계 한 줄 (영어 권장, 그대로 표시된다).
//! - `error`: 실패 이유 한 줄 이상. `state: "failed"`면 반드시 채운다.
//! - `queuePosition`/`queueTotal`: 대기열에서 몇 번째인지 (1부터). 없으면
//!   편집기가 marked/working 작업 순서로 계산한다.
//! - `updatedAtMs`: 마지막 갱신 시각 (epoch ms). inbox와 output 양쪽에
//!   status.json이 있으면 더 최근 것이 이긴다.
//!
//! status.json이 아직 없으면 편집기는 job.json의 `state`(와 `error`,
//! `progressPercent`가 있으면 그것)로 표시한다. 즉 옛 스크립트도 상태와
//! 실패 표시는 되고, 퍼센티지만 status.json을 써야 나온다.
//!
//! ## retry.json (편집기 → 에이전트)
//!
//! 사용자가 실패한 작업의 Retry를 누르면 편집기가 남긴다:
//!
//! ```json
//! { "id": "mark-...", "requestedAtMs": 1730000000000, "attempt": 2 }
//! ```
//!
//! 동시에 job.json의 `state`를 `marked`로 되돌리고 `error`를 지우며
//! `retryRequestedAtMs`를 넣는다. 그래서 retry.json을 모르는 옛 스크립트도
//! 다음 실행 때 다시 집어간다. retry.json을 아는 스크립트는 집어갈 때
//! 파일을 지우고 status.json을 `queued` 0%로 쓴다.

use std::path::PathBuf;

use serde_json::Value;

/// 상태 파일들을 합친 작업 하나의 표시용 상태.
#[derive(Clone, Debug, Default)]
pub struct AgentJobStatus {
    pub id: String,
    /// queued | marked | working | done | failed | imported
    pub state: String,
    /// 0~100. 모르면 `None` (상태로 추정해 표시한다).
    pub progress_percent: Option<f32>,
    pub message: Option<String>,
    pub error: Option<String>,
    pub queue_position: Option<usize>,
    pub queue_total: Option<usize>,
    pub document_name: String,
    pub whole_document: bool,
    /// character_sheet 등 작업 종류. 대기열에서 무엇인지 구분한다.
    pub kind: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    /// Retry를 눌렀지만 에이전트가 아직 다시 집어가지 않은 상태.
    pub retry_requested: bool,
    pub cancel_requested: bool,
}

impl AgentJobStatus {
    pub fn is_active(&self) -> bool {
        matches!(self.state.as_str(), "queued" | "marked" | "working")
    }

    /// 표시용 퍼센티지: 파일 값이 있으면 그 값, 없으면 상태로 추정.
    pub fn percent(&self) -> f32 {
        if let Some(p) = self.progress_percent {
            return p.clamp(0.0, 100.0);
        }
        match self.state.as_str() {
            "done" | "imported" => 100.0,
            _ => 0.0,
        }
    }
}

fn read_json(path: &std::path::Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned).filter(|s| !s.is_empty())
}

fn u64_field(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn percent_field(v: &Value) -> Option<f32> {
    if let Some(p) = v.get("progressPercent").and_then(Value::as_f64) {
        return Some((p as f32).clamp(0.0, 100.0));
    }
    v.get("progress").and_then(Value::as_f64).map(|p| ((p * 100.0) as f32).clamp(0.0, 100.0))
}

/// job.json(+status.json, +result.json)을 표시 상태로 합친다. 순수 함수라 테스트한다.
pub fn merge_status(job: &Value, status: Option<&Value>, result: Option<&Value>, retry_requested: bool) -> AgentJobStatus {
    merge_status_cancel(job, status, result, retry_requested, false)
}
pub fn merge_status_cancel(job: &Value, status: Option<&Value>, result: Option<&Value>, retry_requested: bool, cancel_requested: bool) -> AgentJobStatus {
    let mut out = AgentJobStatus {
        id: str_field(job, "id").unwrap_or_default(),
        state: str_field(job, "state").unwrap_or_else(|| "marked".into()),
        progress_percent: percent_field(job),
        message: str_field(job, "message"),
        error: str_field(job, "error"),
        queue_position: job.get("queuePosition").and_then(Value::as_u64).map(|n| n as usize),
        queue_total: job.get("queueTotal").and_then(Value::as_u64).map(|n| n as usize),
        document_name: str_field(job, "documentName").unwrap_or_default(),
        whole_document: job.get("wholeDocument").and_then(Value::as_bool).unwrap_or(false),
        kind: str_field(job, "kind"),
        created_at_ms: u64_field(job, "createdAtMs"),
        updated_at_ms: u64_field(job, "updatedAtMs"),
        retry_requested,
        cancel_requested,
    };
    let status_state = status.and_then(|status| str_field(status, "state"));
    if let Some(status) = status {
        if let Some(state) = &status_state {
            out.state = state.clone();
        }
        if let Some(p) = percent_field(status) {
            out.progress_percent = Some(p);
        }
        if status.get("message").is_some() {
            out.message = str_field(status, "message");
        }
        if status.get("error").is_some() {
            out.error = str_field(status, "error");
        }
        if let Some(n) = status.get("queuePosition").and_then(Value::as_u64) {
            out.queue_position = Some(n as usize);
        }
        if let Some(n) = status.get("queueTotal").and_then(Value::as_u64) {
            out.queue_total = Some(n as usize);
        }
        if let Some(name) = str_field(status, "documentName") {
            out.document_name = name;
        }
        out.updated_at_ms = out.updated_at_ms.max(u64_field(status, "updatedAtMs"));
    }
    // 재처리 중에는 이전 시도 result.json이 imported/done으로 남아 있다.
    // 그 옛 결과가 지금 queued/working 상태를 덮으면 편집기가 활성
    // 작업이 없다고 보고 다시 그리지 않아, 새 결과가 done이 돼도
    // 가져오기가 멈춘다 (v0.3.16 실기: 재시도 3차 결과가 안 들어옴).
    // 활성 상태는 결과 파일보다 우선하고, 결과가 새로 도착하면
    // 스크립트/브릿지가 status를 done으로 바꿔 그때 완료로 읽힌다.
    if let Some(result) = result {
        // status.json이 활성 상태를 말할 때만 옛 결과를 무시한다.
        // status가 없는 옛 스크립트는 result.json이 완료 신호다.
        if !matches!(status_state.as_deref(), Some("queued" | "working")) {
            match str_field(result, "state").as_deref() {
                Some("imported") => out.state = "imported".into(),
                Some("done") if out.state != "failed" => out.state = "done".into(),
                _ => {}
            }
        }
        if out.document_name.is_empty() {
            out.document_name = str_field(result, "documentName").unwrap_or_default();
        }
        if out.kind.is_none() {
            out.kind = str_field(result, "kind");
        }
    }
    if out.state == "failed" && out.error.is_none() {
        out.error = Some("Failed without a reason. Ask Muse in the chat.".into());
    }
    out
}

/// inbox의 모든 작업을 오래된 순으로 읽는다. 로컬 파일 확인이라 토큰 비용이 없다.
pub fn list_jobs() -> Vec<AgentJobStatus> {
    let Some(exchange) = photocraft_engine::ai_queue::exchange_dir() else { return Vec::new() };
    list_jobs_in(&exchange)
}

pub(crate) fn list_jobs_in(exchange: &std::path::Path) -> Vec<AgentJobStatus> {
    let mut jobs = Vec::new();
    let Ok(entries) = std::fs::read_dir(exchange.join("inbox")) else { return jobs };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Some(job) = read_json(&dir.join("job.json")) else { continue };
        let id = str_field(&job, "id").unwrap_or_else(|| entry.file_name().to_string_lossy().into_owned());
        // status.json은 inbox/output 양쪽 허용, 더 최근 갱신이 이긴다.
        let inbox_status = read_json(&dir.join("status.json"));
        let output_dir = exchange.join("output").join(&id);
        let output_status = read_json(&output_dir.join("status.json"));
        let status = match (inbox_status, output_status) {
            (Some(a), Some(b)) => Some(if u64_field(&b, "updatedAtMs") >= u64_field(&a, "updatedAtMs") { b } else { a }),
            (a, b) => a.or(b),
        };
        let result = read_json(&output_dir.join("result.json"));
        let retry_requested = dir.join("retry.json").is_file();
        let cancel_requested = dir.join("cancel.json").is_file();
        let mut merged = merge_status_cancel(&job, status.as_ref(), result.as_ref(), retry_requested, cancel_requested);
        if cancel_requested && merged.is_active() {
            merged.state = "cancelled".into();
        }
        if merged.id.is_empty() {
            merged.id = id;
        }
        jobs.push(merged);
    }
    jobs.sort_by_key(|j| (j.created_at_ms, j.id.clone()));
    // queuePosition이 없는 활성 작업은 순서대로 번호를 매긴다.
    let active: Vec<usize> = jobs.iter().enumerate().filter(|(_, j)| j.is_active()).map(|(i, _)| i).collect();
    let total = active.len();
    for (rank, idx) in active.into_iter().enumerate() {
        if jobs[idx].queue_position.is_none() {
            jobs[idx].queue_position = Some(rank + 1);
        }
        if jobs[idx].queue_total.is_none() && total > 1 {
            jobs[idx].queue_total = Some(total);
        }
    }
    jobs
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn write_json(path: &std::path::Path, value: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    // 임시 파일 후 rename: 에이전트가 반쯤 쓰인 파일을 읽지 않게.
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn job_dir(id: &str) -> Option<PathBuf> {
    // id는 폴더 이름이다. 경로 조각이 섞이면 거부한다.
    if id.is_empty() || id.len() > 120 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return None;
    }
    photocraft_engine::ai_queue::exchange_dir().map(|dir| dir.join("inbox").join(id))
}

/// 실패한 작업의 다시 시도 요청을 남긴다 (retry.json + job.json을 marked로 복귀).
pub fn request_retry(id: &str) -> Result<(), String> {
    let dir = job_dir(id).ok_or("Agent exchange folder is unavailable")?;
    let job_path = dir.join("job.json");
    let mut job = read_json(&job_path).ok_or("Job file not found")?;
    let attempt = job.get("retryCount").and_then(Value::as_u64).unwrap_or(0) + 1;
    let requested_at = now_ms();
    write_json(&dir.join("retry.json"), &serde_json::json!({ "id": id, "requestedAtMs": requested_at, "attempt": attempt }))?;
    if let Some(obj) = job.as_object_mut() {
        obj.insert("state".into(), Value::String("marked".into()));
        obj.remove("error");
        obj.insert("retryCount".into(), serde_json::json!(attempt));
        obj.insert("retryRequestedAtMs".into(), serde_json::json!(requested_at));
    }
    write_json(&job_path, &job)
}

/// 지목 직후 참조이미지를 job에 포함시킨다: inbox 폴더로 복사하고
/// job.json에 referencePath/referenceFile을, reference.json에도 남긴다.
/// 에이전트가 이미 job.json을 읽었을 수 있어 reference.json이 정본이다.
pub fn attach_reference(job_id: &str, reference: &std::path::Path) -> Result<(), String> {
    let dir = job_dir(job_id).ok_or("Agent exchange folder is unavailable")?;
    let ext = reference.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).filter(|e| !e.is_empty()).unwrap_or_else(|| "png".into());
    let file_name = format!("reference.{ext}");
    let copied = std::fs::copy(reference, dir.join(&file_name)).is_ok();
    let record = serde_json::json!({
        "referencePath": reference.to_string_lossy(),
        "referenceFile": if copied { Value::String(file_name.clone()) } else { Value::Null },
    });
    write_json(&dir.join("reference.json"), &record)?;
    let job_path = dir.join("job.json");
    if let Some(mut job) = read_json(&job_path)
        && let Some(obj) = job.as_object_mut()
    {
        obj.insert("referencePath".into(), record["referencePath"].clone());
        obj.insert("referenceFile".into(), record["referenceFile"].clone());
        let _ = write_json(&job_path, &job);
    }
    Ok(())
}

/// 취소 요청: cancel.json을 남기고 대기 중이면 job state도 cancelled로.
/// 실행 중이면 에이전트 스크립트가 cancel.json을 보고 ComfyUI를 중단한다.
pub fn request_cancel(id: &str) -> Result<(), String> {
    let dir = job_dir(id).ok_or("Agent exchange folder is unavailable")?;
    write_json(&dir.join("cancel.json"), &serde_json::json!({"id": id, "requestedAtMs": now_ms()}))?;
    let job_path = dir.join("job.json");
    if let Some(mut job) = read_json(&job_path)
        && let Some(obj) = job.as_object_mut()
    {
        if matches!(obj.get("state").and_then(Value::as_str), Some("marked" | "queued")) {
            obj.insert("state".into(), Value::String("cancelled".into()));
        }
        obj.insert("cancelRequestedAtMs".into(), serde_json::json!(now_ms()));
        let _ = write_json(&job_path, &job);
    }
    Ok(())
}

/// 참조이미지 최대 4개(image1..image4 슬롯)를 job에 포함시킨다.
/// 파일은 reference1..4.*로 복사하고 reference.json에 목록을 남긴다.
/// 에이전트 스크립트는 슬롯 순서대로 Ideogram image2..image5에 연결한다
/// (image1은 편집할 사진 자체다).
pub fn attach_references(job_id: &str, slots: &[Option<(String, Vec<u8>)>]) -> Result<usize, String> {
    let dir = job_dir(job_id).ok_or("Agent exchange folder is unavailable")?;
    let mut records = Vec::new();
    for (i, slot) in slots.iter().enumerate().take(4) {
        let Some((name, bytes)) = slot else {
            records.push(Value::Null);
            continue;
        };
        let ext =
            std::path::Path::new(name).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).filter(|e| !e.is_empty()).unwrap_or_else(|| "png".into());
        let file_name = format!("reference{}.{ext}", i + 1);
        std::fs::write(dir.join(&file_name), bytes).map_err(|e| e.to_string())?;
        records.push(serde_json::json!({"slot": i + 1, "label": format!("image{}", i + 1), "referenceFile": file_name, "originalName": name}));
    }
    let count = records.iter().filter(|r| !r.is_null()).count();
    if count == 0 {
        return Ok(0);
    }
    write_json(&dir.join("reference.json"), &serde_json::json!({"references": records}))?;
    let job_path = dir.join("job.json");
    if let Some(mut job) = read_json(&job_path)
        && let Some(obj) = job.as_object_mut()
    {
        obj.insert("references".into(), serde_json::json!(records));
        let _ = write_json(&job_path, &job);
    }
    Ok(count)
}

/// 저장된 Comfy 설정. 없으면 None (편집기가 기본값으로 연다).
pub fn load_comfy_settings() -> Option<Value> {
    let dir = photocraft_engine::ai_queue::exchange_dir()?;
    read_json(&dir.join("comfy-settings.json"))
}

pub fn save_comfy_settings(value: &Value) -> Result<(), String> {
    let dir = photocraft_engine::ai_queue::exchange_dir().ok_or("Agent exchange folder is unavailable")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // Agent image 선택은 Comfy 설정 저장에 지워지면 안 된다.
    let mut value = value.clone();
    if value.get("imageBackend").is_none()
        && let Some(previous) = load_comfy_settings().and_then(|v| v.get("imageBackend").cloned())
        && let Some(obj) = value.as_object_mut()
    {
        obj.insert("imageBackend".into(), previous);
    }
    write_json(&dir.join("comfy-settings.json"), &value)
}

/// 이미지 생성 백엔드: "comfyui"(기본, 로컬) | "agent"(Agent image).
/// comfy-settings.json에 같이 저장해 지목할 때 job.json에 실린다.
/// Comfy가 없다고 몰래 agent로 넘어가지 않는다: 사용자가 Agent connect
/// 패널에서 고른 경우만 agent다.
pub fn load_image_backend() -> String {
    load_comfy_settings()
        .and_then(|v| v.get("imageBackend").and_then(Value::as_str).map(str::to_owned))
        .filter(|b| matches!(b.as_str(), "comfyui" | "agent"))
        .unwrap_or_else(|| "comfyui".into())
}

pub fn save_image_backend(backend: &str) -> Result<(), String> {
    let backend = if backend == "agent" { "agent" } else { "comfyui" };
    let mut value = load_comfy_settings().unwrap_or_else(|| serde_json::json!({}));
    if let Some(obj) = value.as_object_mut() {
        obj.insert("imageBackend".into(), Value::String(backend.into()));
    }
    save_comfy_settings(&value)
}

/// 작업 상태 (marked/queued/working/done/imported...). 없으면 None.
/// job.json만이 아니라 status.json·result.json까지 합친 표시 상태다.
/// 스크립트가 status.json에만 done/failed를 쓰고 job.json은 아직
/// working인 순간에도 완료로 읽혀야 Mark 표시가 제때 돌아온다.
pub fn job_state(job_id: &str) -> Option<String> {
    let exchange = photocraft_engine::ai_queue::exchange_dir()?;
    job_state_in(&exchange, job_id)
}

pub(crate) fn job_state_in(exchange: &std::path::Path, job_id: &str) -> Option<String> {
    if job_id.is_empty() || job_id.len() > 120 || !job_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return None;
    }
    let dir = exchange.join("inbox").join(job_id);
    let job = read_json(&dir.join("job.json"))?;
    let output_dir = exchange.join("output").join(job_id);
    let inbox_status = read_json(&dir.join("status.json"));
    let output_status = read_json(&output_dir.join("status.json"));
    let status = match (inbox_status, output_status) {
        (Some(a), Some(b)) => Some(if u64_field(&b, "updatedAtMs") >= u64_field(&a, "updatedAtMs") { b } else { a }),
        (a, b) => a.or(b),
    };
    let result = read_json(&output_dir.join("result.json"));
    let cancel_requested = dir.join("cancel.json").is_file();
    let merged = merge_status_cancel(&job, status.as_ref(), result.as_ref(), false, cancel_requested);
    if cancel_requested && merged.is_active() {
        return Some("cancelled".into());
    }
    Some(merged.state)
}

/// 텍스트 위치 지목: 선택 영역이 글자를 넣을 자리·크기다. 진짜 만화
/// 말풍선을 그리는 도구가 아니다. 위치 좌표(textBounds)를 job에 따로
/// 실어야 합성이 글자를 잘라내지 않는다. 글자는 채팅 지시로 받는다.
pub fn attach_text(job_id: &str, text_bounds: Option<[i32; 4]>) -> Result<(), String> {
    let dir = job_dir(job_id).ok_or("Agent exchange folder is unavailable")?;
    let record = serde_json::json!({
        "mode": "text", "textArea": true, "speechBubble": false,
        "textBounds": text_bounds,
    });
    write_json(&dir.join("speech.json"), &record)?;
    let job_path = dir.join("job.json");
    if let Some(mut job) = read_json(&job_path)
        && let Some(obj) = job.as_object_mut()
    {
        // 의상 교체 등 편집 지목에 텍스트 위치를 붙인 경우 mode는 edit로
        // 남긴다 (한 번에 처리). 텍스트만 지목한 job은 bounds 자체가
        // 텍스트 자리라 textBounds가 bounds와 같아진다.
        if obj.get("mode").and_then(Value::as_str).is_none() && text_bounds.is_some() {
            obj.insert("mode".into(), Value::String("edit".into()));
        }
        obj.insert("textArea".into(), Value::Bool(true));
        obj.insert("speechBubble".into(), Value::Bool(false));
        if let Some(bounds) = text_bounds {
            obj.insert("textBounds".into(), serde_json::json!(bounds));
        }
        let _ = write_json(&job_path, &job);
    }
    Ok(())
}

/// 옛 이름 호환: 위치 없이 플래그만 붙인다.
pub fn attach_speech(job_id: &str) -> Result<(), String> {
    attach_text(job_id, None)
}

/// 붙였던 텍스트 위치를 뗀다 (편집+텍스트 지목에서 텍스트만 취소).
/// job 자체는 편집 지목으로 남는다.
pub fn detach_text(job_id: &str) -> Result<(), String> {
    let dir = job_dir(job_id).ok_or("Agent exchange folder is unavailable")?;
    let _ = std::fs::remove_file(dir.join("speech.json"));
    let job_path = dir.join("job.json");
    if let Some(mut job) = read_json(&job_path)
        && let Some(obj) = job.as_object_mut()
    {
        obj.remove("textBounds");
        obj.remove("textArea");
        obj.remove("speechBubble");
        let _ = write_json(&job_path, &job);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_json_wins_over_job_state_and_carries_percent_and_error() {
        let job = serde_json::json!({"id": "mark-1", "state": "marked", "documentName": "a.jpg", "createdAtMs": 10});
        let status = serde_json::json!({"state": "working", "progressPercent": 42, "message": "Generating", "updatedAtMs": 20});
        let merged = merge_status(&job, Some(&status), None, false);
        assert_eq!(merged.state, "working");
        assert_eq!(merged.percent(), 42.0);
        assert_eq!(merged.message.as_deref(), Some("Generating"));

        let failed = serde_json::json!({"state": "failed", "error": "ComfyUI refused the connection"});
        let merged = merge_status(&job, Some(&failed), None, false);
        assert_eq!(merged.state, "failed");
        assert_eq!(merged.error.as_deref(), Some("ComfyUI refused the connection"));
    }

    #[test]
    fn old_script_without_status_still_shows_state_and_a_failure_reason() {
        let job = serde_json::json!({"id": "mark-2", "state": "failed", "documentName": "b.jpg"});
        let merged = merge_status(&job, None, None, false);
        assert_eq!(merged.state, "failed");
        assert!(merged.error.is_some(), "이유 없는 실패도 빈칸으로 보이지 않는다");
        let done = serde_json::json!({"id": "mark-2", "state": "done"});
        assert_eq!(merge_status(&done, None, None, false).percent(), 100.0);
    }

    #[test]
    fn retry_working_status_wins_over_previous_imported_result() {
        // 재처리 중 이전 시도 result.json은 imported로 남아 있다.
        // 그게 working을 덮으면 활성 작업이 사라져 새 결과 가져오기가 멈춘다.
        let job = serde_json::json!({"id": "mark-3", "state": "working"});
        let status = serde_json::json!({"state": "working", "progressPercent": 40, "updatedAtMs": 200});
        let previous = serde_json::json!({"state": "imported", "createdAtMs": 100});
        assert_eq!(merge_status(&job, Some(&status), Some(&previous), false).state, "working");
        // claim 직후 queued도 마찬가지다 (파란 체크가 바로 풀려야 한다).
        let queued = serde_json::json!({"state": "queued", "progressPercent": 0, "updatedAtMs": 200});
        assert_eq!(merge_status(&job, Some(&queued), Some(&previous), false).state, "queued");
        // 새 결과가 도착해 status가 done이 되면 완료로 읽힌다.
        let done_status = serde_json::json!({"state": "done", "progressPercent": 100, "updatedAtMs": 300});
        let fresh = serde_json::json!({"state": "done", "createdAtMs": 300});
        assert_eq!(merge_status(&job, Some(&done_status), Some(&fresh), false).state, "done");
    }

    #[test]
    fn result_file_marks_done_then_imported() {
        let job = serde_json::json!({"id": "mark-3", "state": "working"});
        let result = serde_json::json!({"state": "done", "documentName": "c.jpg"});
        assert_eq!(merge_status(&job, None, Some(&result), false).state, "done");
        let imported = serde_json::json!({"state": "imported"});
        assert_eq!(merge_status(&job, None, Some(&imported), false).state, "imported");
    }
}
