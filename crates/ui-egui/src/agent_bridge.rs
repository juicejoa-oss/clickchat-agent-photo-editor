//! PhotoJanMang 에이전트 브릿지 서버 (숫자 페어링).
//!
//! 편집기가 켜지면 `127.0.0.1:8792`에서만 듣는 작은 HTTP 서버가 같이
//! 뜬다. 다른 인터페이스에는 열지 않는다: 에이전트는 같은 PC에서, 또는
//! SSH 터널을 통해서만 닿는다. 벡터잔망식 흐름이다.
//!
//! 1. 사용자가 오른쪽 열의 Agent connect 버튼을 누르면 6자리 페어링
//!    코드가 보인다 (10분 유효, 한 번 쓰면 소멸, 5번 틀리면 교체).
//! 2. 에이전트가 코드를 받아 `POST /muse/pair`로 자기 이름을 등록하면
//!    토큰을 한 번 받는다. 토큰 원문은 저장하지 않고 해시만
//!    `%LOCALAPPDATA%\PhotoJanMang\bridge.json`에 남겨 편집기를 다시
//!    켜도 연결이 유지된다.
//! 3. 이후 요청은 `Authorization: Bearer <token>`이 있어야 한다.
//!    작업 목록·상세·파일 받기, claim(리스), 상태 보고, 결과 PNG
//!    제출까지 브릿지로 된다. 폴더 교환(inbox/output)이 정본이라
//!    브릿지로 제출한 결과도 같은 폴더에 써서 편집기가 자동 적용한다.
//!
//! 엔드포인트:
//! - `GET  /muse/ping`                       인증 없음. 서비스·연결 상태.
//! - `POST /muse/pair`   {code, agent_name}  코드로 페어링, 토큰 발급.
//! - `POST /muse/disconnect`                 연결 해제 (토큰 필요).
//! - `GET  /muse/jobs`                       작업 목록 (최신 상태 합본).
//! - `GET  /muse/jobs/<id>`                  job.json + 상태 + 폴더 경로.
//! - `GET  /muse/jobs/<id>/files/<name>`     input.png 등 파일 원본.
//! - `POST /muse/jobs/<id>/claim`            작업 집어가기 (30분 리스).
//! - `POST /muse/jobs/<id>/status`           진행 상태 보고.
//! - `POST /muse/jobs/<id>/result`           결과 PNG(base64) 제출.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Value, json};

/// 브릿지 포트. ComfyUI 8188, 필름잔망 8189와 겹치지 않게 잡았다.
pub const BRIDGE_PORT: u16 = 8792;
const PAIR_CODE_TTL_MS: u64 = 10 * 60 * 1000;
const PAIR_MAX_ATTEMPTS: u32 = 5;
const CLAIM_LEASE_MS: u64 = 30 * 60 * 1000;
const MAX_BODY_BYTES: usize = 96 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Default)]
pub struct BridgeSnapshot {
    pub listening: bool,
    pub port: u16,
    pub pair_code: String,
    pub pair_expires_at_ms: u64,
    pub agent_name: Option<String>,
    pub agent_id: Option<String>,
    pub paired_at_ms: u64,
    pub last_seen_at_ms: u64,
    pub error: Option<String>,
}

#[derive(Default)]
struct BridgeState {
    listening: bool,
    pair_code: String,
    pair_expires_at_ms: u64,
    pair_attempts: u32,
    agent_name: Option<String>,
    agent_id: Option<String>,
    token_hash: Option<String>,
    paired_at_ms: u64,
    last_seen_at_ms: u64,
    error: Option<String>,
    started: bool,
}

fn state() -> &'static Arc<Mutex<BridgeState>> {
    static STATE: OnceLock<Arc<Mutex<BridgeState>>> = OnceLock::new();
    STATE.get_or_init(|| Arc::new(Mutex::new(BridgeState::default())))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    if getrandom::fill(&mut buf).is_err() {
        // 난수원이 죽으면 시각·pid로라도 채운다. 코드/토큰이 예측 가능해지는
        // 쪽보다 서버가 안 뜨는 쪽이 나쁘지 않지만, 이 경로는 사실상 없다.
        let seed = now_ms() ^ (std::process::id() as u64) << 32;
        for (i, byte) in buf.iter_mut().enumerate() {
            *byte = (seed >> ((i % 8) * 8)) as u8 ^ (i as u8).wrapping_mul(0x9e);
        }
    }
    buf
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn new_pair_code() -> String {
    let n = u32::from_le_bytes(random_bytes::<4>()) % 1_000_000;
    format!("{n:06}")
}

/// UTF-8 바이트가 latin-1 문자로 잘못 실려 온 이름("일먕이"가 9자로
/// 깨진 경우)을 되돌린다. 모든 문자가 255 이하이고 그 바이트열이
/// 유효한 UTF-8이며 비ASCII가 있을 때만 바꾼다. 정상 이름은 그대로다.
fn repair_mojibake(text: &str) -> String {
    if text.is_ascii() || !text.chars().all(|c| (c as u32) <= 0xff) {
        return text.to_owned();
    }
    let bytes: Vec<u8> = text.chars().map(|c| c as u8).collect();
    match std::str::from_utf8(&bytes) {
        Ok(decoded) if !decoded.is_ascii() => decoded.to_owned(),
        _ => text.to_owned(),
    }
}

fn clean_agent_name(raw: Option<&str>) -> String {
    repair_mojibake(raw.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Agent")).chars().take(64).collect()
}

fn token_hash(token: &str) -> String {
    blake3::hash(token.as_bytes()).to_hex().to_string()
}

/// 페어링 저장 파일. 교환 폴더가 아니라 사용자 프로필 아래에 둔다:
/// 교환 폴더는 에이전트가 읽는 곳이라 토큰 해시라도 거기 두지 않는다.
fn bridge_file() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|p| !p.is_empty()) {
            return Some(PathBuf::from(local).join("PhotoJanMang").join("bridge.json"));
        }
    }
    let home = std::env::var_os("HOME").filter(|p| !p.is_empty())?;
    Some(PathBuf::from(home).join(".local").join("share").join("PhotoJanMang").join("bridge.json"))
}

fn load_saved(st: &mut BridgeState) {
    let Some(path) = bridge_file() else { return };
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    let Ok(value) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) else { return };
    st.agent_name = value.get("agentName").and_then(Value::as_str).map(repair_mojibake);
    st.agent_id = value.get("agentId").and_then(Value::as_str).map(str::to_owned);
    st.token_hash = value.get("tokenHash").and_then(Value::as_str).map(str::to_owned);
    st.paired_at_ms = value.get("pairedAtMs").and_then(Value::as_u64).unwrap_or(0);
    if st.token_hash.is_none() {
        st.agent_name = None;
        st.agent_id = None;
    }
}

fn save(st: &BridgeState) {
    // 테스트가 개발자 프로필에 페어링 파일을 쓰지 않게 한다.
    #[cfg(test)]
    {
        let _ = st;
        return;
    }
    #[allow(unreachable_code)]
    let Some(path) = bridge_file() else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let value = json!({
        "agentName": st.agent_name,
        "agentId": st.agent_id,
        "tokenHash": st.token_hash,
        "pairedAtMs": st.paired_at_ms,
    });
    if let Ok(text) = serde_json::to_string_pretty(&value) {
        let tmp = path.with_extension(format!("tmp-{}-{}", std::process::id(), hex(&random_bytes::<4>())));
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

fn rotate_code(st: &mut BridgeState) {
    st.pair_code = new_pair_code();
    st.pair_expires_at_ms = now_ms() + PAIR_CODE_TTL_MS;
    st.pair_attempts = 0;
}

/// 서버를 한 번만 띄운다. 편집기 프레임에서 매번 불러도 된다.
/// 포트를 이미 다른 PhotoJanMang가 잡고 있으면 그 사실을 상태에 남기고
/// 조용히 물러난다 (두 번째 창이 첫 창의 연결을 끊지 않는다).
pub fn ensure_started() {
    let shared = state().clone();
    {
        let Ok(mut st) = shared.lock() else { return };
        if st.started {
            return;
        }
        st.started = true;
        load_saved(&mut st);
        rotate_code(&mut st);
    }
    std::thread::spawn(move || {
        let listener = match TcpListener::bind(("127.0.0.1", BRIDGE_PORT)) {
            Ok(listener) => listener,
            Err(e) => {
                if let Ok(mut st) = shared.lock() {
                    st.listening = false;
                    st.error = Some(format!("Port {BRIDGE_PORT} is unavailable: {e}"));
                }
                return;
            }
        };
        if let Ok(mut st) = shared.lock() {
            st.listening = true;
            st.error = None;
        }
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let shared = shared.clone();
            std::thread::spawn(move || handle(stream, &shared));
        }
    });
}

pub fn snapshot() -> BridgeSnapshot {
    ensure_started();
    let Ok(mut st) = state().lock() else { return BridgeSnapshot { port: BRIDGE_PORT, ..Default::default() } };
    if st.pair_expires_at_ms <= now_ms() {
        rotate_code(&mut st);
    }
    BridgeSnapshot {
        listening: st.listening,
        port: BRIDGE_PORT,
        pair_code: st.pair_code.clone(),
        pair_expires_at_ms: st.pair_expires_at_ms,
        agent_name: st.agent_name.clone(),
        agent_id: st.agent_id.clone(),
        paired_at_ms: st.paired_at_ms,
        last_seen_at_ms: st.last_seen_at_ms,
        error: st.error.clone(),
    }
}

/// 새 페어링 코드를 발급한다 (옛 코드는 즉시 무효).
pub fn new_code() {
    ensure_started();
    if let Ok(mut st) = state().lock() {
        rotate_code(&mut st);
    }
}

/// 연결을 끊는다. 토큰이 무효가 되고 새 코드가 발급된다.
pub fn disconnect() {
    ensure_started();
    if let Ok(mut st) = state().lock() {
        st.agent_name = None;
        st.agent_id = None;
        st.token_hash = None;
        st.paired_at_ms = 0;
        rotate_code(&mut st);
        save(&st);
    }
}

// ---------------------------------------------------------------- HTTP

struct Request {
    method: String,
    path: String,
    authorization: Option<String>,
    body: Vec<u8>,
}

struct Response {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
}

fn json_response(status: u16, value: Value) -> Response {
    Response { status, content_type: "application/json", body: serde_json::to_vec(&value).unwrap_or_default() }
}

fn error_response(status: u16, message: &str) -> Response {
    json_response(status, json!({ "ok": false, "error": message }))
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(30)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        if let Some(pos) = find(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > MAX_HEADER_BYTES {
            return None;
        }
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.lines();
    let first = lines.next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_owned();
    let raw_path = parts.next()?.to_owned();
    let path = raw_path.split('?').next().unwrap_or("/").to_owned();
    let mut content_length = 0usize;
    let mut authorization = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            match name.trim().to_ascii_lowercase().as_str() {
                "content-length" => content_length = value.trim().parse().unwrap_or(0),
                "authorization" => authorization = Some(value.trim().to_owned()),
                _ => {}
            }
        }
    }
    if content_length > MAX_BODY_BYTES {
        return None;
    }
    let mut body = buf.split_off(header_end);
    while body.len() < content_length {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_length);
    Some(Request { method, path, authorization, body })
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn write_response(stream: &mut TcpStream, response: &Response) {
    let reason = match response.status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        410 => "Gone",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        response.status,
        reason,
        response.content_type,
        response.body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&response.body);
    let _ = stream.flush();
}

fn body_json(req: &Request) -> Value {
    serde_json::from_slice(&req.body).unwrap_or(Value::Null)
}

fn authorized(req: &Request, shared: &Arc<Mutex<BridgeState>>) -> bool {
    let Some(auth) = &req.authorization else { return false };
    let Some(token) = auth.strip_prefix("Bearer ").or_else(|| auth.strip_prefix("bearer ")) else { return false };
    let Ok(mut st) = shared.lock() else { return false };
    let presented = token_hash(token.trim());
    let ok = st
        .token_hash
        .as_deref()
        .is_some_and(|saved| saved.len() == presented.len() && saved.bytes().zip(presented.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0);
    if ok {
        st.last_seen_at_ms = now_ms();
    }
    ok
}

fn handle(mut stream: TcpStream, shared: &Arc<Mutex<BridgeState>>) {
    let Some(req) = read_request(&mut stream) else { return };
    let response = route(&req, shared);
    write_response(&mut stream, &response);
}

fn route(req: &Request, shared: &Arc<Mutex<BridgeState>>) -> Response {
    let segments: Vec<&str> = req.path.trim_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    match (req.method.as_str(), segments.as_slice()) {
        ("GET", ["muse", "ping"]) => ping(shared),
        ("POST", ["muse", "pair"]) => pair(req, shared),
        ("POST", ["muse", "disconnect"]) => {
            if !authorized(req, shared) {
                return error_response(401, "Pair first: POST /muse/pair with the code shown in PhotoJanMang.");
            }
            disconnect();
            json_response(200, json!({ "ok": true, "paired": false }))
        }
        ("GET", ["muse", "jobs"]) => {
            if !authorized(req, shared) {
                return error_response(401, "Missing or invalid bridge token.");
            }
            match exchange() {
                Some(dir) => jobs(&dir),
                None => error_response(500, "Agent exchange folder is unavailable."),
            }
        }
        ("GET", ["muse", "jobs", id]) => {
            if !authorized(req, shared) {
                return error_response(401, "Missing or invalid bridge token.");
            }
            match exchange() {
                Some(dir) => job_detail(&dir, id),
                None => error_response(500, "Agent exchange folder is unavailable."),
            }
        }
        ("GET", ["muse", "jobs", id, "files", name]) => {
            if !authorized(req, shared) {
                return error_response(401, "Missing or invalid bridge token.");
            }
            match exchange() {
                Some(dir) => job_file(&dir, id, name),
                None => error_response(500, "Agent exchange folder is unavailable."),
            }
        }
        ("POST", ["muse", "jobs", id, "claim"]) => {
            if !authorized(req, shared) {
                return error_response(401, "Missing or invalid bridge token.");
            }
            match exchange() {
                Some(dir) => claim(req, &dir, id, shared),
                None => error_response(500, "Agent exchange folder is unavailable."),
            }
        }
        ("POST", ["muse", "jobs", id, "status"]) => {
            if !authorized(req, shared) {
                return error_response(401, "Missing or invalid bridge token.");
            }
            match exchange() {
                Some(dir) => report_status(req, &dir, id, shared),
                None => error_response(500, "Agent exchange folder is unavailable."),
            }
        }
        ("POST", ["muse", "jobs", id, "result"]) => {
            if !authorized(req, shared) {
                return error_response(401, "Missing or invalid bridge token.");
            }
            match exchange() {
                Some(dir) => submit_result(req, &dir, id, shared),
                None => error_response(500, "Agent exchange folder is unavailable."),
            }
        }
        _ => error_response(404, "Unknown bridge endpoint."),
    }
}

fn ping(shared: &Arc<Mutex<BridgeState>>) -> Response {
    let (paired, agent_name) = shared.lock().map(|st| (st.token_hash.is_some(), st.agent_name.clone())).unwrap_or_default();
    json_response(
        200,
        json!({
            "ok": true,
            "service": "photojanmang-bridge",
            "version": 1,
            "port": BRIDGE_PORT,
            "paired": paired,
            "agentName": agent_name,
        }),
    )
}

fn pair(req: &Request, shared: &Arc<Mutex<BridgeState>>) -> Response {
    let body = body_json(req);
    let code = body.get("code").and_then(|v| v.as_str().map(str::to_owned).or_else(|| v.as_u64().map(|n| format!("{n:06}")))).unwrap_or_default();
    let agent_name = clean_agent_name(body.get("agent_name").or_else(|| body.get("agentName")).and_then(Value::as_str));
    let Ok(mut st) = shared.lock() else { return error_response(500, "Bridge state unavailable.") };
    if st.pair_expires_at_ms <= now_ms() {
        rotate_code(&mut st);
        return error_response(410, "Pairing code expired. Ask for the new code shown in PhotoJanMang.");
    }
    if code != st.pair_code {
        st.pair_attempts += 1;
        if st.pair_attempts >= PAIR_MAX_ATTEMPTS {
            rotate_code(&mut st);
            return error_response(429, "Too many wrong codes. A new code is shown in PhotoJanMang.");
        }
        return error_response(403, "Wrong pairing code.");
    }
    let token = hex(&random_bytes::<32>());
    let agent_id = format!("agent-{}", hex(&random_bytes::<6>()));
    st.agent_name = Some(agent_name.clone());
    st.agent_id = Some(agent_id.clone());
    st.token_hash = Some(token_hash(&token));
    st.paired_at_ms = now_ms();
    st.last_seen_at_ms = now_ms();
    // 코드는 한 번 쓰면 소멸한다. 다음 페어링은 화면의 새 코드로.
    rotate_code(&mut st);
    save(&st);
    json_response(
        200,
        json!({
            "ok": true,
            "paired": true,
            "agentId": agent_id,
            "agentName": agent_name,
            "token": token,
            "jobsUrl": "/muse/jobs",
        }),
    )
}

// ---------------------------------------------------------------- jobs

fn exchange() -> Option<PathBuf> {
    photocraft_engine::ai_queue::exchange_dir()
}

fn valid_job_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 120 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn read_json_file(path: &std::path::Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

fn write_json_file(path: &std::path::Path, value: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    let tmp = path.with_extension(format!("tmp-{}-{}", std::process::id(), hex(&random_bytes::<4>())));
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn job_summary(job: &crate::agent_status::AgentJobStatus) -> Value {
    json!({
        "id": job.id,
        "state": job.state,
        "progressPercent": job.percent(),
        "message": job.message,
        "error": job.error,
        "queuePosition": job.queue_position,
        "queueTotal": job.queue_total,
        "documentName": job.document_name,
        "wholeDocument": job.whole_document,
        "kind": job.kind,
        "createdAtMs": job.created_at_ms,
        "updatedAtMs": job.updated_at_ms,
    })
}

fn jobs(exchange: &std::path::Path) -> Response {
    let list: Vec<Value> = crate::agent_status::list_jobs_in(exchange).iter().map(job_summary).collect();
    json_response(200, json!({ "ok": true, "jobs": list }))
}

fn job_detail(exchange: &std::path::Path, id: &str) -> Response {
    if !valid_job_id(id) {
        return error_response(400, "Invalid job id.");
    }
    let inbox_dir = exchange.join("inbox").join(id);
    let Some(job) = read_json_file(&inbox_dir.join("job.json")) else { return error_response(404, "Job not found.") };
    let summary = crate::agent_status::list_jobs_in(exchange).iter().find(|j| j.id == id).map(job_summary);
    let files: Vec<String> = std::fs::read_dir(&inbox_dir)
        .map(|entries| entries.flatten().filter(|e| e.path().is_file()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    json_response(
        200,
        json!({
            "ok": true,
            "job": job,
            "status": summary,
            "files": files,
            "inboxDir": inbox_dir.to_string_lossy(),
            "outputDir": exchange.join("output").join(id).to_string_lossy(),
        }),
    )
}

fn job_file(exchange: &std::path::Path, id: &str, name: &str) -> Response {
    if !valid_job_id(id) {
        return error_response(400, "Invalid job id.");
    }
    // 지목 폴더 안의 알려진 파일만 내준다. 경로 조각은 거부한다.
    let allowed = name == "input.png"
        || name == "mask.png"
        || name == "job.json"
        || name == "speech.json"
        || name == "reference.json"
        || (name.starts_with("reference")
            && std::path::Path::new(name)
                .extension()
                .is_some_and(|ext| matches!(ext.to_string_lossy().to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp")));
    if !allowed || name.contains('/') || name.contains('\\') || name.contains("..") {
        return error_response(400, "File is not available through the bridge.");
    }
    let path = exchange.join("inbox").join(id).join(name);
    match std::fs::read(&path) {
        Ok(bytes) => {
            let content_type = if name.ends_with(".json") {
                "application/json"
            } else if name.ends_with(".jpg") || name.ends_with(".jpeg") {
                "image/jpeg"
            } else if name.ends_with(".webp") {
                "image/webp"
            } else {
                "image/png"
            };
            Response { status: 200, content_type, body: bytes }
        }
        Err(_) => error_response(404, "File not found."),
    }
}

fn agent_identity(shared: &Arc<Mutex<BridgeState>>) -> (String, String) {
    shared.lock().map(|st| (st.agent_id.clone().unwrap_or_default(), st.agent_name.clone().unwrap_or_else(|| "Agent".into()))).unwrap_or_default()
}

/// 지시를 지시 큐(instruction-queue.json)에 순서대로 기록한다.
/// 스크립트 claim과 같은 파일·같은 규격이다. 뒤 지시가 앞 지시를
/// 대체하지 않게, claim 순간 "이 지시 = 이 지목"을 남긴다.
fn enqueue_instruction(exchange: &std::path::Path, job_id: &str, instruction: &str, label: &str, retry: bool, agent_name: &str) -> Option<u64> {
    let path = exchange.join("instruction-queue.json");
    let mut queue = read_json_file(&path).unwrap_or_else(|| json!({"nextSeq": 1, "entries": []}));
    let entries = queue.get_mut("entries")?.as_array_mut()?;
    if let Some(existing) = entries.iter().find(|e| {
        e["jobId"].as_str() == Some(job_id) && e["instruction"].as_str() == Some(instruction) && matches!(e["state"].as_str(), Some("queued" | "working"))
    }) {
        return existing["seq"].as_u64();
    }
    let seq = queue["nextSeq"].as_u64().unwrap_or(1);
    queue["nextSeq"] = json!(seq + 1);
    if let Some(entries) = queue.get_mut("entries").and_then(Value::as_array_mut) {
        entries.push(json!({
            "seq": seq, "jobId": job_id, "instruction": instruction,
            "label": label, "retry": retry, "state": "queued",
            "agentName": agent_name, "enqueuedAtMs": now_ms(), "error": Value::Null,
        }));
    }
    write_json_file(&path, &queue).ok()?;
    Some(seq)
}

/// 작업을 집어간다. 지시를 받은 순간 claim하면 편집기 파란 체크가
/// 바로 풀리고 대기열이 queued로 바뀐다. 재처리 지시(done/imported/
/// failed)도 claim할 수 있다. 다른 에이전트가 리스를 쥐고 있으면
/// 409다. 같은 에이전트의 재claim은 리스 연장이다.
fn claim(req: &Request, exchange: &std::path::Path, id: &str, shared: &Arc<Mutex<BridgeState>>) -> Response {
    if !valid_job_id(id) {
        return error_response(400, "Invalid job id.");
    }
    let dir = exchange.join("inbox").join(id);
    let Some(mut job) = read_json_file(&dir.join("job.json")) else { return error_response(404, "Job not found.") };
    let state = crate::agent_status::job_state_in(exchange, id).unwrap_or_else(|| "marked".into());
    let (agent_id, agent_name) = agent_identity(shared);
    let body = body_json(req);
    let claimed_name = match body.get("agent_name").or_else(|| body.get("agentName")).and_then(Value::as_str) {
        Some(raw) if !raw.trim().is_empty() => clean_agent_name(Some(raw)),
        _ => agent_name,
    };
    let now = now_ms();
    let claimed_by = job.get("claimedBy").and_then(Value::as_str).unwrap_or_default().to_owned();
    let lease_until = job.get("claimLeaseExpiresAtMs").and_then(Value::as_u64).unwrap_or(0);
    if !claimed_by.is_empty() && claimed_by != agent_id && lease_until > now && matches!(state.as_str(), "queued" | "working") {
        return json_response(
            409,
            json!({ "ok": false, "error": "Job is already claimed by another agent.", "claimedByName": job.get("claimedByName"), "claimLeaseExpiresAtMs": lease_until }),
        );
    }
    if !matches!(state.as_str(), "marked" | "queued" | "working" | "done" | "imported" | "failed") {
        return json_response(409, json!({ "ok": false, "error": format!("Job is {state} and cannot be claimed."), "state": state }));
    }
    if dir.join("cancel.json").is_file() {
        return error_response(409, "Job was cancelled.");
    }
    // 지시 큐 기록: instruction과 짧은 label이 오면 큐에 남긴다.
    let instruction = body.get("instruction").and_then(Value::as_str).unwrap_or_default().trim().to_owned();
    let label = body.get("label").and_then(Value::as_str).unwrap_or_default().trim().to_owned();
    let retry = body.get("retry").and_then(Value::as_bool).unwrap_or(false);
    let queue_seq = if instruction.is_empty() {
        None
    } else if label.is_empty() {
        return error_response(400, "Claim with an instruction needs a short label for the layer name.");
    } else {
        enqueue_instruction(exchange, id, &instruction, &label, retry, &claimed_name)
    };
    if let Some(obj) = job.as_object_mut() {
        obj.insert("state".into(), json!("queued"));
        obj.insert("claimedBy".into(), json!(agent_id));
        obj.insert("claimedByName".into(), json!(claimed_name));
        obj.insert("claimedAtMs".into(), json!(now));
        obj.insert("claimLeaseExpiresAtMs".into(), json!(now + CLAIM_LEASE_MS));
        if !instruction.is_empty() {
            obj.insert("instruction".into(), json!(instruction));
            obj.insert("label".into(), json!(label));
        }
        if let Some(seq) = queue_seq {
            obj.insert("queueSeq".into(), json!(seq));
        }
        obj.remove("error");
    }
    if let Err(e) = write_json_file(&dir.join("job.json"), &job) {
        return error_response(500, &e);
    }
    let status =
        json!({ "id": id, "state": "queued", "progressPercent": 0, "message": format!("Claimed by {claimed_name}"), "error": Value::Null, "updatedAtMs": now });
    let _ = write_json_file(&dir.join("status.json"), &status);
    // output 쪽 옛 status(done 등)가 더 최근으로 읽히지 않게 같이 쓴다.
    let output_dir = exchange.join("output").join(id);
    if output_dir.is_dir() {
        let _ = write_json_file(&output_dir.join("status.json"), &status);
    }
    let _ = std::fs::remove_file(dir.join("retry.json"));
    json_response(
        200,
        json!({
            "ok": true,
            "job": job,
            "claimLeaseExpiresAtMs": now + CLAIM_LEASE_MS,
            "queueSeq": queue_seq,
            "inboxDir": dir.to_string_lossy(),
            "outputDir": exchange.join("output").join(id).to_string_lossy(),
        }),
    )
}

fn check_claim(job: &Value, agent_id: &str) -> bool {
    // claim 기록이 없는 옛 작업은 폴더 흐름으로 처리 중일 수 있어
    // 브릿지 상태 보고를 막지 않는다. 기록이 있으면 주인만 쓴다.
    match job.get("claimedBy").and_then(Value::as_str) {
        None | Some("") => true,
        Some(owner) => owner == agent_id,
    }
}

fn report_status(req: &Request, exchange: &std::path::Path, id: &str, shared: &Arc<Mutex<BridgeState>>) -> Response {
    if !valid_job_id(id) {
        return error_response(400, "Invalid job id.");
    }
    let dir = exchange.join("inbox").join(id);
    let Some(mut job) = read_json_file(&dir.join("job.json")) else { return error_response(404, "Job not found.") };
    let (agent_id, _) = agent_identity(shared);
    if !check_claim(&job, &agent_id) {
        return error_response(409, "Job is claimed by another agent.");
    }
    let body = body_json(req);
    let state = body.get("state").and_then(Value::as_str).unwrap_or("working").to_owned();
    if !matches!(state.as_str(), "queued" | "working" | "done" | "failed" | "cancelled") {
        return error_response(400, "state must be queued, working, done, failed or cancelled.");
    }
    let percent = body
        .get("progressPercent")
        .and_then(Value::as_f64)
        .or_else(|| body.get("percent").and_then(Value::as_f64))
        .unwrap_or(if state == "done" { 100.0 } else { 0.0 })
        .clamp(0.0, 100.0);
    let message = body.get("message").and_then(Value::as_str).map(|s| s.chars().take(300).collect::<String>());
    let error = body.get("error").and_then(Value::as_str).map(|s| s.chars().take(1000).collect::<String>());
    if state == "failed" && error.is_none() {
        return error_response(400, "A failed status needs an error reason.");
    }
    let now = now_ms();
    let status = json!({
        "id": id,
        "state": state,
        "progressPercent": percent,
        "message": message,
        "error": error,
        "updatedAtMs": now,
    });
    if let Err(e) = write_json_file(&dir.join("status.json"), &status) {
        return error_response(500, &e);
    }
    // output 쪽 status.json이 더 최근이면 편집기가 그쪽을 읽으므로,
    // 옛 output 상태가 새 보고를 가리지 않게 같은 내용을 맞춘다.
    let output_dir = exchange.join("output").join(id);
    if output_dir.is_dir() {
        let _ = write_json_file(&output_dir.join("status.json"), &status);
    }
    if let Some(obj) = job.as_object_mut() {
        obj.insert("state".into(), json!(state));
        obj.insert("updatedAtMs".into(), json!(now));
        // 진행 보고가 리스를 연장한다. 긴 생성 중에도 남이 못 집어간다.
        obj.insert("claimLeaseExpiresAtMs".into(), json!(now + CLAIM_LEASE_MS));
        match &error {
            Some(error) => {
                obj.insert("error".into(), json!(error));
            }
            None => {
                obj.remove("error");
            }
        }
    }
    let _ = write_json_file(&dir.join("job.json"), &job);
    json_response(200, json!({ "ok": true, "status": status }))
}

/// 결과 PNG를 base64로 받아 output 폴더에 쓴다. 메타는 job.json 값을
/// 이어받아 편집기 import 규격(documentName/bounds/wholeDocument 등)을
/// 채우고, 본문이 준 layerName/instruction 등이 있으면 덮는다.
fn submit_result(req: &Request, exchange: &std::path::Path, id: &str, shared: &Arc<Mutex<BridgeState>>) -> Response {
    if !valid_job_id(id) {
        return error_response(400, "Invalid job id.");
    }
    let dir = exchange.join("inbox").join(id);
    let Some(mut job) = read_json_file(&dir.join("job.json")) else { return error_response(404, "Job not found.") };
    let (agent_id, agent_name) = agent_identity(shared);
    if !check_claim(&job, &agent_id) {
        return error_response(409, "Job is claimed by another agent.");
    }
    let body = body_json(req);
    let Some(encoded) = body.get("resultPngBase64").or_else(|| body.get("pngBase64")).and_then(Value::as_str) else {
        return error_response(400, "resultPngBase64 is required.");
    };
    use base64::Engine as _;
    let Ok(png) = base64::engine::general_purpose::STANDARD.decode(encoded.trim()) else {
        return error_response(400, "resultPngBase64 is not valid base64.");
    };
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") {
        return error_response(400, "Result is not a PNG.");
    }
    let output_id = body.get("outputId").and_then(Value::as_str).filter(|s| valid_job_id(s)).unwrap_or(id).to_owned();
    let output_dir = exchange.join("output").join(&output_id);
    if let Err(e) = std::fs::create_dir_all(&output_dir) {
        return error_response(500, &e.to_string());
    }
    let now = now_ms();
    let attempt = body.get("attempt").and_then(Value::as_u64).or_else(|| job.get("attempt").and_then(Value::as_u64)).unwrap_or(1);
    let pick = |key: &str| body.get(key).cloned().or_else(|| job.get(key).cloned()).unwrap_or(Value::Null);
    let result = json!({
        "id": output_id,
        "sourceJobId": id,
        "state": "done",
        "documentName": pick("documentName"),
        "documentId": pick("documentId"),
        "documentPath": pick("documentPath"),
        "imageBackend": pick("imageBackend"),
        "bounds": pick("bounds"),
        "textBounds": pick("textBounds"),
        "documentBounds": pick("documentBounds"),
        "wholeDocument": pick("wholeDocument"),
        "contextBounds": body.get("contextBounds").cloned().or_else(|| job.get("contextBounds").cloned()).unwrap_or_else(|| pick("documentBounds")),
        "resultBounds": body.get("resultBounds").cloned().unwrap_or_else(|| pick("documentBounds")),
        "kind": pick("kind"),
        "characterSheet": pick("characterSheet"),
        "mode": pick("mode"),
        "instruction": pick("instruction"),
        "label": pick("label"),
        "layerName": body.get("layerName").and_then(Value::as_str)
            .map(|name| name.chars().take(24).collect::<String>())
            .map(Value::String)
            .unwrap_or_else(|| pick("label")),
        "seed": pick("seed"),
        "attempt": attempt,
        "replacePrevious": false,
        "agentName": agent_name,
        "createdAtMs": now,
    });
    // 결과 파일이 다 써진 뒤에 done 상태가 보이게 순서를 지킨다.
    let tmp_png = output_dir.join(format!("result.tmp-{}-{}.png", std::process::id(), hex(&random_bytes::<4>())));
    if let Err(e) = std::fs::write(&tmp_png, &png).and_then(|()| std::fs::rename(&tmp_png, output_dir.join("result.png"))) {
        return error_response(500, &e.to_string());
    }
    if let Err(e) = write_json_file(&output_dir.join("result.json"), &result) {
        return error_response(500, &e);
    }
    let status = json!({ "id": id, "state": "done", "progressPercent": 100, "message": "Done", "error": Value::Null, "updatedAtMs": now });
    let _ = write_json_file(&output_dir.join("status.json"), &status);
    let _ = write_json_file(&dir.join("status.json"), &status);
    if let Some(obj) = job.as_object_mut() {
        obj.insert("state".into(), json!("done"));
        obj.insert("outputId".into(), json!(output_id));
        obj.insert("finishedAtMs".into(), json!(now));
        obj.remove("error");
    }
    let _ = write_json_file(&dir.join("job.json"), &job);
    json_response(200, json!({ "ok": true, "id": output_id, "sourceJobId": id, "state": "done" }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_code_is_six_digits_and_token_hash_is_stable() {
        for _ in 0..50 {
            let code = new_pair_code();
            assert_eq!(code.len(), 6);
            assert!(code.bytes().all(|b| b.is_ascii_digit()));
        }
        assert_eq!(token_hash("abc"), token_hash("abc"));
        assert_ne!(token_hash("abc"), token_hash("abd"));
    }

    #[test]
    fn korean_agent_name_survives_pairing_and_mojibake_is_repaired() {
        assert_eq!(clean_agent_name(Some("일먕이")), "일먕이");
        // UTF-8 바이트가 latin-1 문자로 실려 온 경우.
        let broken: String = "일먕이".as_bytes().iter().map(|b| *b as char).collect();
        assert_eq!(broken.chars().count(), 9);
        assert_eq!(clean_agent_name(Some(&broken)), "일먕이");
        assert_eq!(clean_agent_name(Some("Codex")), "Codex");
        assert_eq!(clean_agent_name(None), "Agent");
    }

    #[test]
    fn job_ids_and_claim_ownership_are_checked() {
        assert!(valid_job_id("mark-1730000000000-1234"));
        assert!(!valid_job_id("../escape"));
        assert!(!valid_job_id("a/b"));
        assert!(!valid_job_id(""));
        assert!(check_claim(&json!({}), "agent-1"));
        assert!(check_claim(&json!({ "claimedBy": "agent-1" }), "agent-1"));
        assert!(!check_claim(&json!({ "claimedBy": "agent-2" }), "agent-1"));
    }
    fn request(method: &str, path: &str, token: Option<&str>, body: Value) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            authorization: token.map(|t| format!("Bearer {t}")),
            body: serde_json::to_vec(&body).unwrap_or_default(),
        }
    }

    fn response_json(response: &Response) -> Value {
        serde_json::from_slice(&response.body).unwrap_or(Value::Null)
    }

    #[test]
    fn pairing_claim_status_and_result_flow() {
        let root = std::env::temp_dir().join(format!("photojanmang-bridge-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let inbox = root.join("inbox").join("mark-1");
        assert!(std::fs::create_dir_all(&inbox).is_ok());
        assert!(std::fs::write(inbox.join("input.png"), b"\x89PNG\r\n\x1a\ninput").is_ok());
        assert!(
            write_json_file(
                &inbox.join("job.json"),
                &json!({ "id": "mark-1", "state": "marked", "documentName": "photo.jpg", "bounds": [0, 0, 10, 10], "wholeDocument": false, "createdAtMs": 1 }),
            )
            .is_ok()
        );

        let shared = Arc::new(Mutex::new(BridgeState { pair_code: "123456".into(), pair_expires_at_ms: now_ms() + 60_000, ..Default::default() }));
        // 틀린 코드는 거부되고, 맞는 코드는 한 번만 통한다.
        let wrong = pair(&request("POST", "/muse/pair", None, json!({ "code": "000000", "agent_name": "Tester" })), &shared);
        assert_eq!(wrong.status, 403);
        let paired = pair(&request("POST", "/muse/pair", None, json!({ "code": "123456", "agent_name": "Tester" })), &shared);
        assert_eq!(paired.status, 200);
        let token = response_json(&paired)["token"].as_str().unwrap_or_default().to_owned();
        assert!(!token.is_empty());
        let reused = pair(&request("POST", "/muse/pair", None, json!({ "code": "123456", "agent_name": "Tester" })), &shared);
        assert_ne!(reused.status, 200, "a pairing code works once");

        // 토큰 없이는 작업이 안 보인다.
        assert!(!authorized(&request("GET", "/muse/jobs", None, Value::Null), &shared));
        assert!(authorized(&request("GET", "/muse/jobs", Some(&token), Value::Null), &shared));
        let listed = response_json(&jobs(&root));
        assert_eq!(listed["jobs"][0]["id"], "mark-1");
        assert_eq!(job_file(&root, "mark-1", "../job.json").status, 400);
        assert_eq!(job_file(&root, "mark-1", "input.png").status, 200);

        // claim -> 상태 -> 결과 제출이 폴더 규격대로 남는다.
        let claimed = claim(&request("POST", "/muse/jobs/mark-1/claim", Some(&token), json!({})), &root, "mark-1", &shared);
        assert_eq!(claimed.status, 200);
        let working = report_status(
            &request("POST", "/muse/jobs/mark-1/status", Some(&token), json!({ "state": "working", "progressPercent": 42, "message": "Generating" })),
            &root,
            "mark-1",
            &shared,
        );
        assert_eq!(working.status, 200);
        assert_eq!(crate::agent_status::job_state_in(&root, "mark-1").as_deref(), Some("working"));

        use base64::Engine as _;
        let png = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nresult");
        let done = submit_result(
            &request("POST", "/muse/jobs/mark-1/result", Some(&token), json!({ "resultPngBase64": png, "layerName": "Tester edit" })),
            &root,
            "mark-1",
            &shared,
        );
        assert_eq!(done.status, 200);
        assert!(root.join("output").join("mark-1").join("result.png").is_file());
        let result = read_json_file(&root.join("output").join("mark-1").join("result.json")).unwrap_or(Value::Null);
        assert_eq!(result["state"], "done");
        assert_eq!(result["documentName"], "photo.jpg");
        assert_eq!(result["layerName"], "Tester edit");
        assert_eq!(crate::agent_status::job_state_in(&root, "mark-1").as_deref(), Some("done"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
