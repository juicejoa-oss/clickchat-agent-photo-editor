//! 딸각 브리지 상태 칩: 편집기 왼쪽 아래에 작게 떠 있는 브리지/에이전트 상태.
//!
//! v0.1.12부터 편집기 안 채팅 패널은 없다. 지시와 맥락은 사용자가 에이전트와의
//! 메인 채팅에서 주고, 에이전트는 그때만 브리지 작업 큐를 처리한다
//! (실시간 감시·폴링 없음). 이 칩은 채팅 패널이 맡던 나머지, 즉 브리지
//! 시작/중지와 연결된 에이전트 표시·연결 끊기만 패널 밖으로 옮긴 것이다.
//!
//! 브리지는 편집기 시작 시 자동 시작된다. 단, 포트(8188)를 이미 누가
//! 쓰고 있으면(ComfyUI 등) 양보하고 띄우지 않는다. AI 지시를 큐에 넣을
//! 때도 `ensure_started`로 다시 확인한다.
//!
//! 프로토콜 (assets/bridge/bridge.py):
//!   GET  /muse/ping              연결 확인 (연결된 에이전트 정보 포함)
//!   POST /muse/agent/disconnect  연결 끊기

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
}

#[derive(Default)]
struct BridgeState {
    expanded: bool,
    /// None = 확인 중, Some(true) = 연결됨, Some(false) = 연결 안 됨.
    connected: Option<bool>,
    /// 브리지에 등록된 에이전트. None이면 연결된 에이전트가 없다.
    agent: Option<AgentInfo>,
    /// 자동 시작/시작 버튼이 실패한 이유 (Python 없음 등).
    start_error: Option<String>,
    last_ping: Option<Instant>,
    events: Option<Receiver<Event>>,
    sender: Option<Sender<Event>>,
}

fn state(ctx: &egui::Context) -> Arc<Mutex<BridgeState>> {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<BridgeState>>>(egui::Id::unique("ttalgak-bridge-status")).clone())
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
const BRIDGE_PY: &str = include_str!("../../../assets/bridge/bridge.py");

static BRIDGE_CHILD: Mutex<Option<std::process::Child>> = Mutex::new(None);
static BRIDGE_AUTOSTART_CHECKED: std::sync::Once = std::sync::Once::new();

fn bridge_dir() -> Option<std::path::PathBuf> {
    photocraft_engine::ai_queue::queue_dir()
        .and_then(|dir| dir.parent().map(|parent| parent.join("bridge")))
        .or_else(|| Some(std::env::temp_dir().join("clickchat-bridge")))
}

/// 이 편집기가 띄운 브리지가 아직 돌고 있는지.
fn bridge_child_running() -> bool {
    if let Ok(mut guard) = BRIDGE_CHILD.lock()
        && let Some(child) = guard.as_mut()
    {
        if child.try_wait().ok().flatten().is_none() {
            return true;
        }
        *guard = None;
    }
    false
}

/// 브리지를 콘솔 창 없이 백그라운드로 시작한다. 이미 돌고 있으면 아무것도 안 한다.
fn start_bridge() -> Result<(), String> {
    if bridge_child_running() {
        return Ok(());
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

fn stop_bridge() {
    if let Ok(mut guard) = BRIDGE_CHILD.lock()
        && let Some(mut child) = guard.take()
    {
        let _ = child.kill();
        let _ = child.wait();
    }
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

fn ping_now() -> Result<Option<AgentInfo>, ()> {
    let response = agent(Duration::from_secs(3)).get(format!("{}/muse/ping", server())).call().map_err(|_| ())?;
    let value = read_json(response).map_err(|_| ())?;
    Ok(parse_agent(&value))
}

fn ping(sender: Sender<Event>) {
    std::thread::spawn(move || {
        let _ = sender.send(match ping_now() {
            Ok(agent) => Event::Ping(true, agent),
            Err(()) => Event::Ping(false, None),
        });
    });
}

/// 브리지가 안 떠 있으면 띄운다. 포트를 이미 누가 쓰고 있으면(ComfyUI가
/// 같은 포트를 쓰는 경우 등) ping이 브리지 응답을 주지 않으므로, 그때는
/// 띄우지 않고 양보한다. 편집기 시작 시 한 번, AI 지시 등록 때마다 부른다.
pub fn ensure_started() {
    std::thread::spawn(|| {
        if ping_now().is_ok() || bridge_child_running() {
            return;
        }
        // ping 실패가 곧 포트 비어 있음은 아니다 (ComfyUI가 응답할 수도
        // 있다). 짧게 TCP 연결을 시도해 누가 듣고 있으면 양보한다.
        let port = std::env::var("MUSE_BRIDGE_PORT")
            .or_else(|_| std::env::var("PHOTOCRAFT_COMFY_PORT"))
            .ok()
            .and_then(|port| port.parse::<u16>().ok())
            .filter(|port| *port > 0)
            .unwrap_or(8188);
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        if std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok() {
            return;
        }
        let _ = start_bridge();
    });
}

/// 연결된 에이전트를 끊는다. 새 에이전트가 등록하면 그쪽으로 교체된다.
fn disconnect_agent(sender: Sender<Event>) {
    std::thread::spawn(move || {
        let _ = agent(Duration::from_secs(5)).post(format!("{}/muse/agent/disconnect", server())).send("");
        let _ = sender.send(Event::AgentDisconnected);
    });
}

fn drain_events(st: &mut BridgeState) {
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
                    st.start_error = None;
                }
            }
            Event::AgentDisconnected => {
                st.agent = None;
                st.last_ping = None;
            }
        }
    }
}

/// 브리지/에이전트 상태 칩을 그린다. 편집기 시작 후 첫 프레임에 브리지
/// 자동 시작을 한 번 시도한다.
pub fn show(ui: &mut egui::Ui) {
    BRIDGE_AUTOSTART_CHECKED.call_once(ensure_started);
    let shared = state(ui.ctx());
    if let Ok(mut st) = shared.lock() {
        drain_events(&mut st);
        let ping_due = st.last_ping.is_none_or(|at| at.elapsed() > Duration::from_secs(5));
        if ping_due {
            st.last_ping = Some(Instant::now());
            if let Some(sender) = st.sender.clone() {
                ping(sender);
            }
        }
    }
    ui.ctx().request_repaint_after(Duration::from_secs(5));
    let ko = crate::i18n::current().code() == "ko";
    let t = |en: &'static str, ko_text: &'static str| if ko { ko_text } else { en };
    egui::Window::new(t("Bridge and agent status", "브리지·에이전트 상태"))
        .id(egui::Id::unique("ttalgak-bridge-status-window"))
        .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(16.0, -48.0))
        .resizable(false)
        .collapsible(false)
        .title_bar(false)
        .show(ui.ctx(), |ui| {
            let Ok(mut st) = shared.lock() else { return };
            let summary = match (st.connected, &st.agent) {
                (Some(true), Some(agent)) => format!("● {}: {} {}", t("Agent", "연결된 에이전트"), agent.name, if st.expanded { "▾" } else { "▸" }),
                (Some(true), None) => format!("● {} {}", t("Bridge on, no agent yet", "브리지 켜짐, 에이전트 없음"), if st.expanded { "▾" } else { "▸" }),
                (Some(false), _) => format!("○ {} {}", t("Bridge off", "브리지 꺼짐"), if st.expanded { "▾" } else { "▸" }),
                (None, _) => format!("○ {} {}", t("Checking bridge", "브리지 확인 중"), if st.expanded { "▾" } else { "▸" }),
            };
            if ui.small_button(summary).clicked() {
                st.expanded = !st.expanded;
                st.last_ping = None;
            }
            if !st.expanded {
                return;
            }
            ui.set_max_width(340.0);
            ui.label(
                t(
                    "Queue an AI instruction here, then tell your agent in your main chat with it. It processes the queue then; there is no live chat in the editor.",
                    "AI 지시를 큐에 넣은 뒤, 에이전트와의 메인 채팅에서 알려주세요. 그때 큐를 처리해요. 편집기 안 실시간 채팅은 없어요.",
                ),
            );
            ui.horizontal(|ui| {
                if st.connected == Some(true) {
                    ui.label(egui::RichText::new("●").color(ui.visuals().hyperlink_color));
                    ui.label(t("Bridge connected", "브리지 연결됨"));
                    if bridge_child_running() && ui.small_button(t("Stop bridge", "브리지 중지")).clicked() {
                        stop_bridge();
                        st.connected = Some(false);
                        st.agent = None;
                    }
                } else {
                    ui.label(egui::RichText::new("○").color(ui.visuals().error_fg_color));
                    ui.label(t("Bridge not connected", "브리지 연결 안 됨"));
                    if ui.small_button(t("Start bridge", "브리지 시작")).clicked() {
                        match start_bridge() {
                            Ok(()) => {
                                st.start_error = None;
                                st.last_ping = None;
                            }
                            Err(error) => st.start_error = Some(error),
                        }
                    }
                }
            });
            if st.connected == Some(false) {
                ui.label(t(
                    "The bridge starts automatically when the editor opens. If ComfyUI holds the same port, quit it first, then press Start bridge.",
                    "브리지는 편집기를 열 때 자동으로 시작돼요. ComfyUI가 같은 포트를 차지하고 있으면 먼저 종료한 뒤 브리지 시작을 눌러주세요.",
                ));
            }
            if let Some(error) = &st.start_error {
                ui.label(egui::RichText::new(error).color(ui.visuals().error_fg_color));
            }
            if st.connected == Some(true) {
                ui.horizontal(|ui| {
                    match st.agent.clone() {
                        Some(agent) => {
                            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
                            let stale = agent.last_seen > 0.0 && now - agent.last_seen > 600.0;
                            ui.label(egui::RichText::new("●").color(if stale { ui.visuals().warn_fg_color } else { ui.visuals().hyperlink_color }));
                            ui.label(format!(
                                "{}: {}{}",
                                t("Agent", "연결된 에이전트"),
                                agent.name,
                                if stale { t(" (no recent activity)", " (최근 활동 없음)") } else { "" }
                            ));
                            if ui.small_button(t("Disconnect", "연결 끊기")).clicked()
                                && let Some(sender) = st.sender.clone()
                            {
                                disconnect_agent(sender);
                            }
                        }
                        None => {
                            ui.label(egui::RichText::new("○").color(ui.visuals().weak_text_color()));
                            ui.label(t(
                                "No agent connected yet. It appears here once an agent registers with the bridge.",
                                "아직 연결된 에이전트가 없어요. 에이전트가 브리지에 등록하면 여기에 표시됩니다.",
                            ));
                        }
                    }
                });
            }
        });
}
