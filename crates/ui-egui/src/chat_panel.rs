//! 딸각 뮤즈 채팅 패널: 편집기 오른쪽에 도킹되는 네이티브 채팅.
//!
//! 크롬 확장프로그램 사이드 패널처럼, 클릭 지목 지시와 Muse와의 대화가
//! 한 화면에 공존한다. 메시지는 로컬 Muse 브리지의 채팅 큐
//! (`POST /muse/chat`)에 들어가고, 답변은 폴링으로 받아 패널에 표시한다.
//! 브리지가 꺼져 있으면 연결 안 됨 상태를 보여준다.
//!
//! 프로토콜 (assets/bridge/bridge.py):
//!   GET  /muse/ping        연결 확인 (연결된 에이전트 정보 포함)
//!   POST /muse/chat        {"message", "context"} -> {"id", "state"}
//!   GET  /muse/chat/<id>   {"state": pending|done, "reply"}
//!   GET  /muse/agent       연결된 에이전트 조회
//!   POST /muse/agent/register    에이전트 등록 (새 에이전트 등록 = 교체)
//!   POST /muse/agent/disconnect  연결 끊기

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::PhotocraftApp;

#[derive(Clone, PartialEq)]
enum Role {
    User,
    Muse,
    System,
}

struct Message {
    role: Role,
    text: String,
}

/// 브리지에 등록된 에이전트 (큐를 처리하는 쪽).
#[derive(Clone)]
struct AgentInfo {
    name: String,
    /// 마지막 활동 시각 (unix 초). 오래됐으면 응답 없음으로 표시한다.
    last_seen: f64,
}

enum Event {
    Ping(bool, Option<AgentInfo>),
    AgentDisconnected,
    Reply(String),
    Failed(String),
}

#[derive(Default)]
struct ChatState {
    open: bool,
    input: String,
    messages: Vec<Message>,
    /// 답변을 기다리는 메시지 수.
    pending: usize,
    /// None = 확인 중, Some(true) = 연결됨, Some(false) = 연결 안 됨.
    connected: Option<bool>,
    /// 브리지에 등록된 에이전트. None이면 연결된 에이전트가 없다.
    agent: Option<AgentInfo>,
    /// 채팅 패널 전용 언어 (true=한국어). 앱 UI 언어와 독립적으로 저장된다.
    /// None이면 아직 파일에서 읽지 않은 상태.
    lang_ko: Option<bool>,
    last_ping: Option<Instant>,
    events: Option<Receiver<Event>>,
    sender: Option<Sender<Event>>,
}

fn state(ctx: &egui::Context) -> Arc<Mutex<ChatState>> {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<ChatState>>>(egui::Id::unique("ttalgak-chat")).clone())
}

fn server() -> String {
    let port = std::env::var("MUSE_BRIDGE_PORT")
        .or_else(|_| std::env::var("PHOTOCRAFT_COMFY_PORT"))
        .ok()
        .and_then(|port| port.parse::<u16>().ok())
        .filter(|port| *port > 0)
        .unwrap_or(8188);
    format!("http://127.0.0.1:{port}")
}

/// 내장 브리지 스크립트. 편집기가 창 없이 백그라운드로 실행한다.
#[cfg(not(target_arch = "wasm32"))]
const BRIDGE_PY: &str = include_str!("../../../assets/bridge/bridge.py");

#[cfg(not(target_arch = "wasm32"))]
static BRIDGE_CHILD: Mutex<Option<std::process::Child>> = Mutex::new(None);
#[cfg(not(target_arch = "wasm32"))]
static BRIDGE_AUTOSTART_CHECKED: std::sync::Once = std::sync::Once::new();

#[cfg(not(target_arch = "wasm32"))]
fn bridge_dir() -> Option<std::path::PathBuf> {
    photocraft_engine::ai_queue::queue_dir()
        .and_then(|dir| dir.parent().map(|parent| parent.join("bridge")))
        .or_else(|| Some(std::env::temp_dir().join("clickchat-bridge")))
}

/// 브리지를 콘솔 창 없이 백그라운드로 시작한다. 이미 돌고 있으면 아무것도 안 한다.
#[cfg(not(target_arch = "wasm32"))]
fn start_bridge() -> Result<(), String> {
    if let Ok(mut guard) = BRIDGE_CHILD.lock() {
        if let Some(child) = guard.as_mut() {
            if child.try_wait().ok().flatten().is_none() {
                return Ok(());
            }
            *guard = None;
        }
    }
    let dir = bridge_dir().ok_or("브리지 폴더를 찾을 수 없어요")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let script = dir.join("bridge.py");
    std::fs::write(&script, BRIDGE_PY).map_err(|e| e.to_string())?;
    let port = std::env::var("MUSE_BRIDGE_PORT").unwrap_or_else(|_| "8188".to_owned());
    // pythonw/pyw는 Windows에서 콘솔 창을 띄우지 않는다.
    let candidates: &[(&str, &[&str])] = if cfg!(windows) {
        &[("pythonw", &[]), ("pyw", &["-3"]), ("python", &[]), ("py", &["-3"])]
    } else {
        &[("python3", &[]), ("python", &[])]
    };
    let mut last_error = String::new();
    for (program, args) in candidates {
        let mut command = std::process::Command::new(program);
        command
            .args(*args)
            .arg(&script)
            .current_dir(&dir)
            .env("MUSE_BRIDGE_BACKEND", "folder")
            .env("MUSE_BRIDGE_HOST", "0.0.0.0")
            .env("MUSE_BRIDGE_PORT", &port)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        match command.spawn() {
            Ok(child) => {
                if let Ok(mut guard) = BRIDGE_CHILD.lock() {
                    *guard = Some(child);
                }
                return Ok(());
            }
            Err(error) => last_error = error.to_string(),
        }
    }
    Err(format!("Python을 찾을 수 없어 브리지를 시작하지 못했어요: {last_error}"))
}

#[cfg(not(target_arch = "wasm32"))]
fn stop_bridge() {
    if let Ok(mut guard) = BRIDGE_CHILD.lock()
        && let Some(mut child) = guard.take()
    {
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn bridge_autostart() -> bool {
    bridge_dir().is_some_and(|dir| dir.join("autostart.txt").exists())
}

#[cfg(not(target_arch = "wasm32"))]
fn set_bridge_autostart(on: bool) {
    if let Some(dir) = bridge_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let flag = dir.join("autostart.txt");
        if on {
            let _ = std::fs::write(flag, "1");
        } else {
            let _ = std::fs::remove_file(flag);
        }
    }
}


/// 채팅 패널 언어는 앱 UI 언어와 분리해 패널 안에서 고르고, 앱 데이터 폴더의
/// `chat-language.txt`("ko"/"en")에 따로 저장한다. 저장된 값이 없으면 처음에는
/// UI 언어를 따라간다.
fn chat_lang_ko(st: &mut ChatState) -> bool {
    if let Some(ko) = st.lang_ko {
        return ko;
    }
    let saved = load_chat_language();
    let ko = saved.unwrap_or_else(|| crate::i18n::current().code() == "ko");
    st.lang_ko = Some(ko);
    ko
}

#[cfg(not(target_arch = "wasm32"))]
fn load_chat_language() -> Option<bool> {
    let text = std::fs::read_to_string(bridge_dir()?.join("chat-language.txt")).ok()?;
    match text.trim() {
        "ko" => Some(true),
        "en" => Some(false),
        _ => None,
    }
}

#[cfg(target_arch = "wasm32")]
fn load_chat_language() -> Option<bool> {
    None
}

fn set_chat_language(st: &mut ChatState, ko: bool) {
    st.lang_ko = Some(ko);
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(dir) = bridge_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("chat-language.txt"), if ko { "ko" } else { "en" });
    }
}

/// 채팅 패널 전용 문자열 선택: 패널 언어 설정만 보고 고른다 (UI 언어와 무관).
fn ct<'a>(ko: bool, english: &'a str, korean: &'a str) -> &'a str {
    if ko { korean } else { english }
}

/// 자동 실행이 켜져 있으면 앱 시작 후 한 번 브리지를 띄운다.
#[cfg(not(target_arch = "wasm32"))]
fn maybe_autostart_bridge() {
    BRIDGE_AUTOSTART_CHECKED.call_once(|| {
        if bridge_autostart() {
            let _ = start_bridge();
        }
    });
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder().proxy(None).max_redirects(0).timeout_global(Some(timeout)).build().into()
}

fn read_json(mut response: ureq::http::Response<ureq::Body>) -> Result<serde_json::Value, String> {
    let bytes = response.body_mut().with_config().limit(1024 * 1024).read_to_vec().map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

fn parse_agent(value: &serde_json::Value) -> Option<AgentInfo> {
    let agent = value.get("agent")?;
    let name = agent.get("name")?.as_str()?.trim().to_owned();
    if name.is_empty() {
        return None;
    }
    Some(AgentInfo { name, last_seen: agent.get("last_seen").and_then(|v| v.as_f64()).unwrap_or(0.0) })
}

fn ping(sender: Sender<Event>) {
    std::thread::spawn(move || {
        let result = agent(Duration::from_secs(3))
            .get(format!("{}/muse/ping", server()))
            .call()
            .map_err(|e| e.to_string())
            .and_then(read_json);
        let _ = sender.send(match result {
            Ok(value) => Event::Ping(true, parse_agent(&value)),
            Err(_) => Event::Ping(false, None),
        });
    });
}

/// 연결된 에이전트를 끊는다. 새 에이전트가 등록하면 그쪽으로 교체된다.
fn disconnect_agent(sender: Sender<Event>) {
    std::thread::spawn(move || {
        let _ = agent(Duration::from_secs(5)).post(format!("{}/muse/agent/disconnect", server())).send("");
        let _ = sender.send(Event::AgentDisconnected);
    });
}

/// 메시지를 브리지 채팅 큐에 넣고 답변이 올 때까지 폴링한다 (백그라운드 스레드).
fn send_message(sender: Sender<Event>, message: String, context: serde_json::Value) {
    std::thread::spawn(move || {
        let result = (|| -> Result<String, String> {
            let body = serde_json::json!({"message": message, "context": context});
            let queued = read_json(
                agent(Duration::from_secs(10))
                    .post(format!("{}/muse/chat", server()))
                    .header("Content-Type", "application/json")
                    .send(body.to_string())
                    .map_err(|e| e.to_string())?,
            )?;
            let id = queued["id"].as_str().filter(|id| !id.is_empty()).ok_or("브리지가 작업 id를 돌려주지 않았어요")?.to_owned();
            let deadline = Instant::now() + Duration::from_secs(1800);
            loop {
                if Instant::now() > deadline {
                    return Err("30분 안에 답변이 오지 않았어요. Muse가 큐를 확인하고 있는지 봐주세요.".to_owned());
                }
                std::thread::sleep(Duration::from_secs(2));
                let status = read_json(agent(Duration::from_secs(10)).get(format!("{}/muse/chat/{id}", server())).call().map_err(|e| e.to_string())?)?;
                if status["state"].as_str() == Some("done") {
                    return Ok(status["reply"].as_str().unwrap_or_default().to_owned());
                }
            }
        })();
        let _ = sender.send(match result {
            Ok(reply) => Event::Reply(reply),
            Err(error) => Event::Failed(error),
        });
    });
}

/// 현재 문서·선택 영역 맥락. 메시지와 함께 브리지로 간다.
fn context(app: &PhotocraftApp) -> serde_json::Value {
    match app.session.active() {
        Some(st) => {
            let doc = &st.doc;
            let selection = doc.selection.as_ref().map(|mask| mask.content_bounds().intersect(&doc.bounds())).filter(|b| !b.is_empty());
            serde_json::json!({
                "document": doc.name,
                "width": doc.size.width,
                "height": doc.size.height,
                "has_selection": selection.is_some(),
                "selection_bounds": selection.map(|b| serde_json::json!({
                    "x": b.x0, "y": b.y0, "width": b.width(), "height": b.height(),
                })),
            })
        }
        None => serde_json::json!({"document": null, "has_selection": false}),
    }
}

fn drain_events(st: &mut ChatState) {
    if st.events.is_none() {
        let (sender, receiver) = channel();
        st.sender = Some(sender);
        st.events = Some(receiver);
    }
    let mut drained = Vec::new();
    if let Some(events) = &st.events {
        while let Ok(event) = events.try_recv() {
            drained.push(event);
        }
    }
    for event in drained {
        match event {
            Event::Ping(ok, agent) => {
                st.connected = Some(ok);
                if ok {
                    st.agent = agent;
                }
            }
            Event::AgentDisconnected => {
                st.agent = None;
                st.last_ping = None;
            }
            Event::Reply(reply) => {
                st.pending = st.pending.saturating_sub(1);
                st.connected = Some(true);
                st.messages.push(Message { role: Role::Muse, text: reply });
            }
            Event::Failed(error) => {
                st.pending = st.pending.saturating_sub(1);
                st.messages.push(Message { role: Role::System, text: format!("전송 실패: {error}\n브리지가 켜져 있는지 확인해주세요.") });
            }
        }
    }
}

/// 패널이 닫혀 있을 때 오른쪽 가장자리에 뜨는 토글 버튼.
pub fn toggle_button(ui: &mut egui::Ui) {
    #[cfg(not(target_arch = "wasm32"))]
    maybe_autostart_bridge();
    let shared = state(ui.ctx());
    let (open, ko) = shared.lock().map(|mut st| (st.open, chat_lang_ko(&mut st))).unwrap_or((false, true));
    if open {
        return;
    }
    egui::Window::new(ct(ko, "Open Muse chat", "뮤즈 채팅 열기"))
        .id(egui::Id::unique("ttalgak-chat-toggle"))
        .anchor(egui::Align2::RIGHT_CENTER, egui::vec2(-8.0, 0.0))
        .title_bar(false)
        .resizable(false)
        .show(ui.ctx(), |ui| {
            let button = egui::Button::new(egui::RichText::new(ct(ko, "💬\nMuse chat", "💬\n뮤즈 채팅")).size(16.0).strong())
                .min_size(egui::vec2(72.0, 96.0))
                .fill(ui.visuals().selection.bg_fill);
            if ui.add(button).clicked()
                && let Ok(mut st) = shared.lock()
            {
                st.open = true;
                st.last_ping = None;
            }
        });
}

/// 본문 레이아웃 안에 오른쪽 도킹 패널을 그린다. 열려 있을 때만 캔버스를 밀어낸다.
pub fn show_body(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let shared = state(ui.ctx());
    let open = shared.lock().map(|st| st.open).unwrap_or(false);
    if !open {
        return;
    }
    // 이벤트 수신과 연결 확인은 패널이 열려 있는 동안만 돈다.
    if let Ok(mut st) = shared.lock() {
        drain_events(&mut st);
        let ping_due = st.last_ping.is_none_or(|at| at.elapsed() > Duration::from_secs(5));
        if ping_due {
            st.last_ping = Some(Instant::now());
            if let Some(sender) = st.sender.clone() {
                ping(sender);
            }
        }
        if st.pending > 0 || st.connected.is_none() {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
    }
    let context = context(app);
    let has_selection = context["has_selection"].as_bool() == Some(true);
    let mut queue_prompt: Option<String> = None;
    egui::Panel::right("ttalgak-chat-panel").resizable(true).default_size(320.0).size_range(240.0..=560.0).show(ui, |ui| {
        let Ok(mut st) = shared.lock() else { return };
        let ko = chat_lang_ko(&mut st);
        ui.horizontal(|ui| {
            ui.heading(ct(ko, "Muse chat", "뮤즈 채팅"));
            let (dot, label) = match st.connected {
                Some(true) => ("●", ct(ko, "Bridge connected", "브리지 연결됨")),
                Some(false) => ("●", ct(ko, "Bridge not connected", "브리지 연결 안 됨")),
                None => ("○", ct(ko, "Checking connection", "연결 확인 중")),
            };
            let color = match st.connected {
                Some(true) => ui.visuals().hyperlink_color,
                Some(false) => ui.visuals().error_fg_color,
                None => ui.visuals().weak_text_color(),
            };
            ui.label(egui::RichText::new(dot).color(color));
            ui.label(label);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(ct(ko, "Close", "닫기")).clicked() {
                    st.open = false;
                }
            });
        });
        // 패널 전용 언어 선택: 앱 UI 언어와 독립적으로 저장된다.
        ui.horizontal(|ui| {
            ui.label(ct(ko, "Chat language", "채팅 언어"));
            if ui.selectable_label(ko, "한국어").clicked() && !ko {
                set_chat_language(&mut st, true);
            }
            if ui.selectable_label(!ko, "English").clicked() && ko {
                set_chat_language(&mut st, false);
            }
        });
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut autostart = bridge_autostart();
            ui.horizontal(|ui| {
                if st.connected == Some(true) {
                    if ui.small_button(ct(ko, "Stop bridge", "브리지 중지")).clicked() {
                        stop_bridge();
                        st.connected = Some(false);
                    }
                } else if ui.small_button(ct(ko, "Start bridge", "브리지 시작")).clicked() {
                    match start_bridge() {
                        Ok(()) => {
                            st.last_ping = None;
                            st.messages.push(Message {
                                role: Role::System,
                                text: ct(ko, "Bridge started in the background. It will connect shortly.", "브리지를 백그라운드로 시작했어요. 잠시 후 자동으로 연결됩니다.").to_owned(),
                            });
                        }
                        Err(error) => {
                            st.messages.push(Message { role: Role::System, text: error });
                        }
                    }
                }
                if ui.checkbox(&mut autostart, ct(ko, "Auto-start", "자동 실행")).changed() {
                    set_bridge_autostart(autostart);
                }
            });
        }
        // 연결된 에이전트 표시와 연결 끊기. 다른 에이전트로 바꾸려면 새
        // 에이전트가 브리지에 등록하면 자동으로 교체된다.
        if st.connected == Some(true) {
            ui.horizontal(|ui| {
                match st.agent.clone() {
                    Some(agent) => {
                        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
                        let stale = agent.last_seen > 0.0 && now - agent.last_seen > 600.0;
                        ui.label(egui::RichText::new("●").color(if stale { ui.visuals().warn_fg_color } else { ui.visuals().hyperlink_color }));
                        ui.label(format!("{}: {}{}", ct(ko, "Agent", "연결된 에이전트"), agent.name, if stale { ct(ko, " (no recent activity)", " (최근 활동 없음)") } else { "" }));
                        if ui.small_button(ct(ko, "Disconnect", "연결 끊기")).clicked()
                            && let Some(sender) = st.sender.clone()
                        {
                            disconnect_agent(sender);
                            st.messages.push(Message {
                                role: Role::System,
                                text: ct(ko, "Agent disconnected. When another agent registers with the bridge it takes over automatically.", "에이전트 연결을 끊었어요. 다른 에이전트가 브리지에 등록하면 자동으로 그쪽으로 바뀝니다.").to_owned(),
                            });
                        }
                    }
                    None => {
                        ui.label(egui::RichText::new("○").color(ui.visuals().weak_text_color()));
                        ui.label(ct(ko, "No agent connected yet. It appears here once an agent registers with the bridge.", "아직 연결된 에이전트가 없어요. 에이전트가 브리지에 등록하면 여기에 표시됩니다."));
                    }
                }
            });
        }
        if st.connected == Some(false) {
            ui.label(egui::RichText::new(ct(ko, "The bridge is off.", "브리지가 꺼져 있어요.")).color(ui.visuals().error_fg_color).strong());
            ui.label(ct(ko, "Press Start bridge above to run it in the background, no window.", "위의 브리지 시작 버튼을 누르면 창 없이 백그라운드로 실행돼요."));
            ui.label(ct(ko, "If ComfyUI is running it holds the same port; quit it first.", "ComfyUI가 켜져 있으면 같은 포트를 차지하니 먼저 종료해주세요."));
            ui.label(ct(ko, "This panel connects automatically once the bridge is up.", "브리지가 켜지면 이 패널이 자동으로 연결됩니다."));
        }
        ui.separator();
        let input_height = 76.0;
        let messages_height = (ui.available_height() - input_height).max(80.0);
        egui::ScrollArea::vertical().max_height(messages_height).stick_to_bottom(true).show(ui, |ui| {
            if st.messages.is_empty() {
                ui.label(ct(ko, "Ask anything about the photo, or give an instruction. A selection is sent along.", "사진에 대해 무엇이든 물어보거나 지시해보세요. 선택한 영역이 있으면 함께 전달돼요."));
            }
            for message in &st.messages {
                let (who, fill) = match message.role {
                    Role::User => (ct(ko, "Me", "나"), ui.visuals().selection.bg_fill),
                    Role::Muse => (ct(ko, "Muse", "뮤즈"), ui.visuals().faint_bg_color),
                    Role::System => (ct(ko, "Note", "안내"), ui.visuals().warn_fg_color.gamma_multiply(0.25)),
                };
                ui.label(egui::RichText::new(who).strong().small());
                egui::Frame::new().fill(fill).corner_radius(6.0).inner_margin(8.0).show(ui, |ui| {
                    ui.label(&message.text);
                });
                ui.add_space(6.0);
            }
            if st.pending > 0 {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("{} ({})", ct(ko, "Muse is replying…", "뮤즈가 답변 중이에요…"), st.pending));
                });
            }
        });
        ui.separator();
        let mut send = false;
        let mut queue = false;
        ui.horizontal(|ui| {
            let edit = egui::TextEdit::multiline(&mut st.input)
                .hint_text(ct(ko, "Type a message (Enter to send, Shift+Enter for a new line)", "메시지를 입력하세요 (Enter 전송, Shift+Enter 줄바꿈)"))
                .desired_rows(2)
                .desired_width(ui.available_width() - 64.0);
            let response = ui.add(edit);
            let enter = ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
            if response.has_focus() && enter {
                send = true;
            }
            if ui.button(ct(ko, "Send", "전송")).clicked() {
                send = true;
            }
        });
        // 채팅 지시를 바로 AI 작업 큐에 넣는다. 선택 영역이 있으면 그 영역,
        // 없으면 전체 문서를 대상으로 한다.
        if ui.button(if has_selection { ct(ko, "Queue as AI job (selection)", "AI 작업으로 넣기 (선택 영역)") } else { ct(ko, "Queue as AI job (whole photo)", "AI 작업으로 넣기 (전체 사진)") }).clicked() {
            queue = true;
        }
        if send {
            let message = st.input.trim().to_owned();
            if !message.is_empty() {
                st.input.clear();
                st.messages.push(Message { role: Role::User, text: message.clone() });
                st.pending += 1;
                if let Some(sender) = st.sender.clone() {
                    send_message(sender, message, context.clone());
                }
            }
        }
        if queue {
            let message = st.input.trim().to_owned();
            if !message.is_empty() {
                st.input.clear();
                st.messages.push(Message { role: Role::User, text: message.clone() });
                st.messages.push(Message {
                    role: Role::System,
                    text: ct(ko, "Queued as an AI job. The result lands as a new layer.", "AI 작업 큐에 넣었어요. 완료되면 새 레이어로 얹힙니다.").to_owned(),
                });
                queue_prompt = Some(message);
            }
        }
    });
    if let Some(prompt) = queue_prompt {
        let params = serde_json::json!({"prompt": prompt, "wholeDocument": !has_selection});
        if let Err(error) = crate::menus::invoke(app, ui.ctx(), "edit.aiFill", params) {
            if let Ok(mut st) = shared.lock() {
                st.messages.push(Message { role: Role::System, text: format!("작업 큐에 넣지 못했어요: {error}") });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use egui::accesskit::Role;
    use egui_kittest::kittest::Queryable;
    use serde_json::json;

    use super::state;
    use crate::PhotocraftApp;
    use crate::input::shortcut_dispatch::tests::{app_harness, tap};

    /// Typing in the chat panel must not run editing shortcuts: Backspace deletes a character,
    /// not the selected pixels or the layer, and a tool letter types instead of switching tools.
    #[test]
    fn chat_input_keeps_editing_shortcuts_out() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        app.run("file.new", json!({"width": 400, "height": 300, "background": "white"})).unwrap();
        app.run("layer.new.layer", json!({"name": "Layer 1"})).unwrap();
        app.run("edit.fill", json!({"color": "#ff0000"})).unwrap();
        app.run("select.rect", json!({"x": 100, "y": 100, "width": 100, "height": 100})).unwrap();
        let tool_before = app.ui.tool;
        let mut h = app_harness(app);
        {
            let shared = state(&h.ctx);
            let mut st = shared.lock().unwrap();
            st.open = true;
            st.input = "abc".to_owned();
        }
        h.run_steps(4);
        h.get_by_role(Role::TextInput).click();
        h.run_steps(3);
        assert!(h.ctx.text_edit_focused(), "the chat input has focus");
        tap(&mut h, egui::Key::Backspace, egui::Modifiers::NONE);
        {
            let shared = state(&h.ctx);
            assert_eq!(shared.lock().unwrap().input, "ab", "Backspace deleted a character");
        }
        let st = h.state().session.active().unwrap();
        assert!(st.doc.selection.is_some(), "the selection survives typing");
        assert!(st.doc.walk().iter().any(|(_, _, l)| l.name == "Layer 1"), "the layer survives typing");
        tap(&mut h, egui::Key::B, egui::Modifiers::NONE);
        assert_eq!(h.state().ui.tool, tool_before, "a tool letter types instead of switching tools");
    }
}
