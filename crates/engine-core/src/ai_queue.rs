//! 딸각 영속 AI 작업 큐: AI 지시(`edit.aiFill`) 작업을 앱 데이터 폴더 아래
//! `ai-queue/<작업 id>/job.json`(+ 입력/레퍼런스/결과 PNG)에 남겨, 앱을 껐다
//! 켜도 큐 창에 지난 작업이 복원 표시된다. 야간 배치를 맡겨놓고 자는 흐름에서
//! 앱이 죽거나 재시작해도 지시 내용과 결과가 사라지지 않는 것이 목표다.
//!
//! 기록 시점: 작업 생성([`create`]), 결과 PNG 저장,
//! 종료 상태 전이([`finish_engine_job`], [`claim_inline`]). 모든 `job.json`
//! 쓰기는 임시 파일 후 rename 하는 원자적 쓰기다.
//!
//! 복원: [`list`]가 폴더를 읽어 돌려준다. 다른 세션이 남긴 대기/실행 중
//! 작업은 거짓으로 "실행 중"으로 남지 않도록 "interrupted"(중단됨)로 바꿔
//! 기록한다. 브리지에 상태를 다시 조회해 이어받는 것은 아직 하지 않는다.
//! tela 전환 전(ComfyUI/브리지 시절) 작업의 실패·취소·중단은 보관 처리해
//! 큐 창에서 숨긴다(폴더·결과 파일은 남긴다). 종료된 작업은 결과 파일이
//! 없을 때만 7일이 지나면 [`list`]가 지우고, 그 전에는 큐 창에서
//! 사용자가 지울 수 있다([`remove`], [`clear_finished`]).
//!
//! 저장 위치는 데스크톱 앱의 설정 폴더 규칙(`apps/photocraft/src/app_dirs.rs`)을
//! 따른다: `CLICKCHAT_AI_QUEUE_DIR` > `PHOTOCRAFT_CONFIG_DIR/ai-queue` >
//! 실행 파일 옆 portable 마커의 `PhotoCraftData/ai-queue` > 플랫폼 설정
//! 폴더의 `ai-queue`. wasm에서는 영속 큐가 꺼진다(모든 함수가 no-op).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use serde::{Deserialize, Serialize};

/// 종료된 작업을 자동 삭제하기까지의 기간.
const RETENTION_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// 영속 큐에 남는 AI 작업 하나. `job.json`의 내용 그대로다.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PersistedAiJob {
    /// 영속 작업 id (폴더 이름). 세션을 넘어 유일하다.
    pub id: String,
    /// 이 작업을 만든 앱 세션 id. 현재 세션의 실행 중 작업은 라이브 큐가
    /// 이미 보여주므로, 큐 창은 이 값으로 중복 표시를 피한다.
    pub session_id: String,
    /// 만든 세션 안에서의 엔진 작업 id (세션마다 다시 매겨진다).
    pub engine_job_id: Option<u64>,
    pub label: String,
    pub prompt: String,
    pub quality: Option<String>,
    pub softness: Option<f64>,
    pub document_name: String,
    pub document_path: Option<String>,
    pub document_id: u64,
    /// 선택 영역 bounds `[x0, y0, x1, y1]`.
    pub bounds: Option<[i32; 4]>,
    /// 결과 패치가 얹히는 영역 bounds (맥락 포함).
    pub result_bounds: Option<[i32; 4]>,
    /// 작업 폴더 안 파일명들.
    pub input_file: Option<String>,
    pub reference_file: Option<String>,
    pub result_file: Option<String>,
    /// `queued` | `running` | `done` | `failed` | `cancelled` | `interrupted`.
    pub state: String,
    pub error: Option<String>,
    /// 옛 브리지(ComfyUI 호환) 쪽 작업 id. tela 전환 전 기록에만 있다.
    pub bridge_job_id: Option<String>,
    /// 생성 백엔드. tela 전환 뒤 작업은 "tela"로 기록되고, 옛 기록은 없다.
    pub backend: Option<String>,
    /// 보관 처리된 옛 작업. 폴더와 결과 파일은 남기고 큐 창에서만 숨긴다.
    pub archived: bool,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

impl Default for PersistedAiJob {
    fn default() -> Self {
        Self {
            id: String::new(),
            session_id: String::new(),
            engine_job_id: None,
            label: String::new(),
            prompt: String::new(),
            quality: None,
            softness: None,
            document_name: String::new(),
            document_path: None,
            document_id: 0,
            bounds: None,
            result_bounds: None,
            input_file: None,
            reference_file: None,
            result_file: None,
            state: "queued".into(),
            error: None,
            bridge_job_id: None,
            backend: None,
            archived: false,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }
}

impl PersistedAiJob {
    /// 더 이상 상태가 바뀌지 않는 종료 상태인가.
    pub fn is_terminal(&self) -> bool {
        matches!(self.state.as_str(), "done" | "failed" | "cancelled" | "interrupted")
    }

    /// 옛 백엔드(브리지/tela 시절) 작업인가. 새 작업은 backend가 "comfy"로
    /// 기록된다. 완료된 옛 작업은 결과 기록이라 숨기지 않는다.
    pub fn is_legacy(&self) -> bool {
        if self.backend.as_deref() == Some("comfy") || self.state == "done" {
            return false;
        }
        if self.backend.as_deref() == Some("tela") || self.bridge_job_id.is_some() {
            return true;
        }
        let error = self.error.as_deref().unwrap_or_default();
        error.contains("ComfyUI") || error.contains("8188") || error.contains("브리지") || error.contains("tela")
    }
}

/// 작업 생성에 필요한 정보. [`create`]가 나머지를 채운다.
pub struct NewAiJob {
    pub label: String,
    pub prompt: String,
    pub quality: Option<String>,
    pub softness: Option<f64>,
    pub document_name: String,
    pub document_path: Option<String>,
    pub document_id: u64,
    pub bounds: Option<[i32; 4]>,
    /// 레퍼런스 PNG 바이트 (있으면 작업 폴더에 `reference.png`로 남는다).
    pub reference_png: Option<Vec<u8>>,
}

fn now_ms() -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        0
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
    }
}

fn pid() -> u32 {
    #[cfg(target_arch = "wasm32")]
    {
        0
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::process::id()
    }
}

/// 이 프로세스의 세션 id. 작업 폴더에 남아, 다음 실행이 "지난 세션이 남긴
/// 실행 중 작업"을 알아보는 데 쓴다.
pub fn session_id() -> &'static str {
    static SESSION: OnceLock<String> = OnceLock::new();
    SESSION.get_or_init(|| format!("{}-{}", pid(), now_ms()))
}

/// 영속 큐 폴더. wasm이거나 플랫폼 폴더를 알 수 없으면 `None`(큐 꺼짐).
/// 단위 테스트에서는 실제 사용자 폴더를 건드리지 않도록 환경 변수
/// 오버라이드가 있을 때만 켜진다.
pub fn queue_dir() -> Option<PathBuf> {
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(dir) = std::env::var_os("CLICKCHAT_AI_QUEUE_DIR").filter(|d| !d.is_empty()) {
            return Some(PathBuf::from(dir));
        }
        #[cfg(test)]
        {
            None
        }
        #[cfg(not(test))]
        {
            if let Some(dir) = std::env::var_os("PHOTOCRAFT_CONFIG_DIR").filter(|d| !d.is_empty()) {
                return Some(PathBuf::from(dir).join("ai-queue"));
            }
            if let Some(exe_dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(PathBuf::from))
                && ["portable.txt", "PhotoCraft.portable"].iter().any(|marker| exe_dir.join(marker).is_file())
            {
                return Some(exe_dir.join("PhotoCraftData").join("ai-queue"));
            }
            platform_config_dir().map(|dir| dir.join("ai-queue"))
        }
    }
}

#[cfg(all(not(target_arch = "wasm32"), not(test)))]
fn platform_config_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
    if cfg!(target_os = "macos") {
        return home.map(|h| h.join("Library/Application Support/Photocraft"));
    }
    if cfg!(windows) {
        return std::env::var_os("APPDATA").filter(|a| !a.is_empty()).map(|a| PathBuf::from(a).join("Photocraft"));
    }
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|x| x.has_root()).or_else(|| home.map(|h| h.join(".config"))).map(|c| c.join("photocraft"))
}

/// 모든 폴더 읽고 쓰기를 한 줄로 세운다. 작업마다 폴더가 따로라 경합은
/// 같은 작업을 워커(브리지 id·결과)와 UI 스레드(종료 상태)가 함께 고칠 때뿐이고,
/// 작은 JSON이라 잠금으로 충분하다.
fn lock() -> std::sync::MutexGuard<'static, ()> {
    static STORE: Mutex<()> = Mutex::new(());
    STORE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn next_counter() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// 우리가 만든 id만 폴더 이름으로 쓴다 (경로 탈출 방지).
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 80 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn job_dir(root: &std::path::Path, id: &str) -> Option<PathBuf> {
    valid_id(id).then(|| root.join(id))
}

/// 임시 파일에 쓰고 rename 한다. 쓰는 도중 앱이 죽어도 `job.json`이 반쯤
/// 쓰인 상태로 남지 않는다.
fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}-{}", pid(), next_counter()));
    let result = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn write_job(root: &std::path::Path, job: &PersistedAiJob) -> std::io::Result<()> {
    let Some(dir) = job_dir(root, &job.id) else {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid ai queue job id"));
    };
    std::fs::create_dir_all(&dir)?;
    let json = serde_json::to_vec_pretty(job).map_err(std::io::Error::other)?;
    write_atomic(&dir.join("job.json"), &json)
}

fn read_job(root: &std::path::Path, id: &str) -> Option<PersistedAiJob> {
    let dir = job_dir(root, id)?;
    let bytes = std::fs::read(dir.join("job.json")).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// 기록을 읽어 `edit`으로 고치고 원자적으로 다시 쓴다. 실패는 조용히
/// 무시한다: 영속 큐 기록 실패가 생성 자체를 막아서는 안 된다.
fn update_in(root: &std::path::Path, id: &str, edit: impl FnOnce(&mut PersistedAiJob)) {
    if let Some(mut job) = read_job(root, id) {
        edit(&mut job);
        job.updated_at_ms = now_ms();
        let _ = write_job(root, &job);
    }
}

fn update(id: &str, edit: impl FnOnce(&mut PersistedAiJob)) {
    if let Some(root) = queue_dir() {
        let _guard = lock();
        update_in(&root, id, edit);
    }
}

thread_local! {
    /// 이 스레드에서 막 만든 작업 id. 명령 dispatch가 엔진 작업 id와
    /// 연결([`claim_for_engine_job`])하거나 인라인 종료를 기록
    /// ([`claim_inline`])할 때까지 여기 머문다. dispatch는 동기라
    /// 만든 직후 바로 claim 된다.
    static UNCLAIMED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn take_unclaimed() -> Option<String> {
    UNCLAIMED.with(|ids| ids.borrow_mut().pop())
}

/// 엔진 작업 id -> 영속 작업 id (현재 세션 것만).
fn engine_map() -> std::sync::MutexGuard<'static, HashMap<u64, String>> {
    static MAP: OnceLock<Mutex<HashMap<u64, String>>> = OnceLock::new();
    MAP.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner)
}

/// 작업을 영속 큐에 기록하고 id를 돌려준다. 큐가 꺼져 있거나 기록에
/// 실패하면 `None`이고, 생성은 영속 기록 없이 그대로 진행된다.
pub fn create(new: NewAiJob) -> Option<String> {
    let root = queue_dir()?;
    let _guard = lock();
    let created = now_ms();
    let id = format!("{created}-{}-{}", pid(), next_counter());
    let mut job = PersistedAiJob {
        id: id.clone(),
        session_id: session_id().to_owned(),
        label: new.label,
        prompt: new.prompt,
        quality: new.quality,
        softness: new.softness,
        document_name: new.document_name,
        document_path: new.document_path,
        document_id: new.document_id,
        bounds: new.bounds,
        backend: Some("comfy".into()),
        created_at_ms: created,
        updated_at_ms: created,
        ..Default::default()
    };
    if let Some(reference) = &new.reference_png
        && let Some(dir) = job_dir(&root, &id)
        && std::fs::create_dir_all(&dir).is_ok()
        && write_atomic(&dir.join("reference.png"), reference).is_ok()
    {
        job.reference_file = Some("reference.png".into());
    }
    write_job(&root, &job).ok()?;
    UNCLAIMED.with(|ids| ids.borrow_mut().push(id.clone()));
    Some(id)
}

/// dispatch가 백그라운드로 시작한 엔진 작업과 영속 기록을 연결하고
/// 상태를 실행 중으로 바꾼다.
pub fn claim_for_engine_job(engine_job_id: u64) {
    let Some(id) = take_unclaimed() else { return };
    engine_map().insert(engine_job_id, id.clone());
    update(&id, |job| {
        job.engine_job_id = Some(engine_job_id);
        if !job.is_terminal() {
            job.state = "running".into();
        }
    });
}

/// 인라인(동기)으로 끝난 작업의 종료 상태를 기록한다. 백그라운드 작업은
/// [`finish_engine_job`]가 맡는다.
pub fn claim_inline(state: &str, error: Option<&str>) {
    let Some(id) = take_unclaimed() else { return };
    update(&id, |job| {
        job.state = state.into();
        job.error = error.map(str::to_owned);
    });
}

/// 백그라운드 작업이 종료 상태에 닿았을 때 기록한다 (`done`/`failed`/
/// `cancelled`). 취소도 여기로 온다.
pub fn finish_engine_job(engine_job_id: u64, state: &str, error: Option<&str>) {
    let Some(id) = engine_map().remove(&engine_job_id) else { return };
    update(&id, |job| {
        job.state = state.into();
        job.error = error.map(str::to_owned);
    });
}

/// 입력 크롭 PNG를 작업 폴더에 남긴다.
pub fn save_input_png(id: &str, png: &[u8]) {
    save_png(id, "input.png", png, |job| job.input_file = Some("input.png".into()));
}

/// 결과 패치 PNG와 그 영역을 작업 폴더에 남긴다. 문서가 닫혀 레이어로
/// 얹지 못해도 결과는 폴더에 남는다.
pub fn save_result_png(id: &str, png: &[u8], result_bounds: [i32; 4]) {
    save_png(id, "result.png", png, |job| {
        job.result_file = Some("result.png".into());
        job.result_bounds = Some(result_bounds);
    });
}

fn save_png(id: &str, name: &str, png: &[u8], mark: impl FnOnce(&mut PersistedAiJob)) {
    let Some(root) = queue_dir() else { return };
    let _guard = lock();
    let Some(dir) = job_dir(&root, id) else { return };
    if std::fs::create_dir_all(&dir).is_ok() && write_atomic(&dir.join(name), png).is_ok() {
        update_in(&root, id, mark);
    }
}

/// 재시도용 레퍼런스 PNG 바이트.
pub fn reference_png(id: &str) -> Option<Vec<u8>> {
    let root = queue_dir()?;
    let job = read_job(&root, id)?;
    let name = job.reference_file?;
    // 파일명은 우리가 기록한 것만 믿되, 경로 조각이 섞이면 읽지 않는다.
    if name.contains(['/', '\\']) {
        return None;
    }
    std::fs::read(job_dir(&root, id)?.join(name)).ok()
}

/// 큐 폴더를 읽어 오래된 순으로 돌려준다. 지난 세션이 남긴 대기/실행 중
/// 작업은 중단됨으로 바꿔 기록하고, 종료된 지 7일이 지난 작업은 지운다.
pub fn list() -> Vec<PersistedAiJob> {
    let Some(root) = queue_dir() else { return Vec::new() };
    let _guard = lock();
    list_in(&root, now_ms())
}

fn list_in(root: &std::path::Path, now: u64) -> Vec<PersistedAiJob> {
    let Ok(entries) = std::fs::read_dir(root) else { return Vec::new() };
    let mut jobs = Vec::new();
    for entry in entries.flatten() {
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else { continue };
        let Some(mut job) = read_job(root, &id) else { continue };
        if job.is_terminal() && job.result_file.is_none() && now.saturating_sub(job.updated_at_ms) > RETENTION_MS {
            if let Some(dir) = job_dir(root, &id) {
                let _ = std::fs::remove_dir_all(dir);
            }
            continue;
        }
        if !job.is_terminal() && job.session_id != session_id() {
            job.state = "interrupted".into();
            job.error = Some("앱이 종료되어 중단됐어요. 지시를 고쳐 다시 넣을 수 있어요.".into());
            job.updated_at_ms = now;
            let _ = write_job(root, &job);
        }
        // tela 전환 전 작업의 실패·취소·중단은 현재 실패처럼 보이지 않게
        // 보관 처리한다. 폴더와 결과 파일은 지우지 않고 큐 창에서만 숨긴다.
        // 완료된 옛 작업은 결과 기록이라 그대로 보여준다.
        if !job.archived && job.state != "done" && job.session_id != session_id() && job.is_legacy() {
            job.archived = true;
            let _ = write_job(root, &job);
        }
        if !job.archived {
            jobs.push(job);
        }
    }
    jobs.sort_by_key(|job| (job.created_at_ms, job.id.clone()));
    jobs
}

/// 작업 하나를 폴더째 지운다 (큐 창의 지우기 버튼).
pub fn remove(id: &str) -> bool {
    let Some(root) = queue_dir() else { return false };
    let _guard = lock();
    match job_dir(&root, id) {
        Some(dir) => std::fs::remove_dir_all(dir).is_ok(),
        None => false,
    }
}

/// 완료·취소된 작업을 한꺼번에 지운다. 실패·중단된 작업은 재시도할 수
/// 있게 남긴다. 지운 개수를 돌려준다.
pub fn clear_finished() -> usize {
    let Some(root) = queue_dir() else { return 0 };
    let _guard = lock();
    let mut removed = 0;
    for job in list_in(&root, now_ms()) {
        if matches!(job.state.as_str(), "done" | "cancelled")
            && let Some(dir) = job_dir(&root, &job.id)
            && std::fs::remove_dir_all(dir).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("clickchat-ai-queue-test-{}-{name}", pid()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn sample(root: &std::path::Path, id: &str, state: &str, session: &str, updated_at_ms: u64) {
        let job = PersistedAiJob {
            id: id.into(),
            session_id: session.into(),
            label: "AI 지시: 테스트".into(),
            prompt: "테스트".into(),
            state: state.into(),
            created_at_ms: updated_at_ms,
            updated_at_ms,
            ..Default::default()
        };
        write_job(root, &job).unwrap();
    }

    #[test]
    fn atomic_write_round_trips_and_leaves_no_tmp() {
        let root = temp_root("roundtrip");
        sample(&root, "100-1-0", "running", session_id(), 100);
        update_in(&root, "100-1-0", |job| job.state = "done".into());
        let job = read_job(&root, "100-1-0").unwrap();
        assert_eq!(job.state, "done");
        assert_eq!(job.prompt, "테스트");
        let names: Vec<_> = std::fs::read_dir(root.join("100-1-0")).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(names.len(), 1, "임시 파일이 남으면 안 된다: {names:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_running_from_other_session_becomes_interrupted() {
        let root = temp_root("interrupted");
        sample(&root, "100-1-0", "running", "other-session", 100);
        sample(&root, "200-1-1", "running", session_id(), 200);
        let jobs = list_in(&root, 300);
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].state, "interrupted");
        assert!(jobs[0].error.is_some());
        assert_eq!(jobs[1].state, "running", "현재 세션 작업은 건드리지 않는다");
        // 파일에도 반영돼 다음 실행이 같은 상태를 본다.
        assert_eq!(read_job(&root, "100-1-0").unwrap().state, "interrupted");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn terminal_jobs_older_than_a_week_are_pruned() {
        let root = temp_root("prune");
        let now = RETENTION_MS + 1_000_000;
        sample(&root, "100-1-0", "done", "other-session", 100);
        sample(&root, "200-1-1", "failed", "other-session", now - 1000);
        let jobs = list_in(&root, now);
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, "200-1-1");
        assert!(!root.join("100-1-0").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_failed_jobs_are_archived_not_shown_as_current_failures() {
        let root = temp_root("legacy");
        // 옛 ComfyUI 실패 (스크린샷의 오류 그대로)
        let mut old = PersistedAiJob {
            id: "100-1-0".into(),
            session_id: "other-session".into(),
            prompt: "붉은계열 선글라스, 테는 검은색이다".into(),
            state: "failed".into(),
            error: Some("invalid parameters for 'edit.aiFill': Local ComfyUI: io: 연결 거부 (os error 10061)".into()),
            created_at_ms: 100,
            updated_at_ms: 100,
            ..Default::default()
        };
        write_job(&root, &old).unwrap();
        // 옛 완료 작업은 결과 기록이라 남는다
        old.id = "200-1-1".into();
        old.state = "done".into();
        old.error = None;
        old.result_file = Some("result.png".into());
        write_job(&root, &old).unwrap();
        // 새 ComfyUI 실패는 그대로 보인다
        old.id = "300-1-2".into();
        old.state = "failed".into();
        old.error = Some("ComfyUI 오류".into());
        old.result_file = None;
        old.backend = Some("comfy".into());
        write_job(&root, &old).unwrap();
        // tela 시절 실패는 보관 처리된다
        old.id = "400-1-3".into();
        old.error = Some("tela 오류".into());
        old.backend = Some("tela".into());
        write_job(&root, &old).unwrap();

        let jobs = list_in(&root, 500);
        let ids: Vec<_> = jobs.iter().map(|j| j.id.as_str()).collect();
        assert_eq!(ids, ["200-1-1", "300-1-2"], "옛 실패만 숨겨야 한다");
        // 보관 처리만 하고 폴더는 지우지 않는다
        let archived = read_job(&root, "100-1-0").unwrap();
        assert!(archived.archived);
        assert!(root.join("100-1-0/job.json").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn invalid_ids_never_escape_the_queue_dir() {
        let root = temp_root("ids");
        assert!(job_dir(&root, "../escape").is_none());
        assert!(job_dir(&root, "a/b").is_none());
        assert!(job_dir(&root, "").is_none());
        assert!(job_dir(&root, "123-45-6").is_some());
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// 에이전트 교환 폴더. 편집기는 지목만 여기 남기고(inbox), 에이전트가
/// 지시를 받아 ComfyUI로 처리한 결과를 output에 넣으면 편집기가 가져간다.
/// 편집기 안에 지시 입력창·AI 설정은 없다.
pub fn exchange_dir() -> Option<PathBuf> {
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(dir) = std::env::var_os("PHOTOJANMANG_EXCHANGE_DIR").filter(|d| !d.is_empty()) {
            return Some(PathBuf::from(dir));
        }
        // 사용자 PC 고정 위치 (D:\muse1\photojanmang\inbox|output)
        let fixed = PathBuf::from(r"D:\muse1\photojanmang");
        if fixed.is_dir() {
            return Some(fixed);
        }
        queue_dir().and_then(|q| q.parent().map(|p| p.join("agent-exchange")))
    }
}

/// 지목 체크 한 건 (inbox/<id>/job.json).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentMark {
    pub id: String,
    /// marked | working | done | imported | failed
    pub state: String,
    pub document_name: String,
    pub document_path: Option<String>,
    pub bounds: Option<[i32; 4]>,
    pub whole_document: bool,
    pub created_at_ms: u64,
    /// 에이전트가 처리할 때 기록하는 지시·결과 정보 (지목 시점에는 없다).
    pub instruction: Option<String>,
    pub layer_name: Option<String>,
    /// edit | generate | outpaint
    pub mode: Option<String>,
    pub reference_file: Option<String>,
    pub seed: Option<i64>,
    pub attempt: Option<u32>,
    /// 결과가 쌓인 output 폴더 id (재시도 후보도 같은 폴더를 덮어쓴다).
    pub output_id: Option<String>,
    pub error: Option<String>,
}

/// 에이전트 처리 진행 상태 (output/<id>/status.json).
/// 스크립트가 ComfyUI 진행률을 퍼센티지로 기록하고, 실패하면 이유를 남긴다.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentStatus {
    pub id: String,
    /// queued | working | done | failed
    pub state: String,
    pub percent: u32,
    /// 표시용 퍼센티지 (percent와 같은 값, 편집기 규격 필드).
    pub progress_percent: Option<f32>,
    pub stage: String,
    pub message: Option<String>,
    pub error: Option<String>,
    pub source_job_id: Option<String>,
    pub attempt: Option<u32>,
    pub seed: Option<i64>,
    pub layer_name: Option<String>,
    pub instruction: Option<String>,
    pub updated_at_ms: u64,
}

pub fn agent_status(output_id: &str) -> Option<AgentStatus> {
    let dir = exchange_dir()?;
    let path = job_dir(&dir.join("output"), output_id)?.join("status.json");
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

pub fn list_marks() -> Vec<AgentMark> {
    let Some(dir) = exchange_dir() else { return Vec::new() };
    let mut marks = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir.join("inbox")) {
        for entry in entries.flatten() {
            if let Ok(text) = std::fs::read_to_string(entry.path().join("job.json"))
                && let Ok(mark) = serde_json::from_str::<AgentMark>(&text)
            {
                marks.push(mark);
            }
        }
    }
    marks.sort_by_key(|m| m.created_at_ms);
    marks
}
