//! 생성 백엔드: tela(sfumato-ai/tela) 단일 바이너리의 OpenAI 호환 서버.
//! MiniMax-H3-Image만 쓴다. 기본 127.0.0.1:8765,
//! POST /v1/images/generations · POST /v1/images/edits (JSON, b64_json).
//!
//! 공식 문서(skills/tela/tasks/serve.md, tasks/minimax-h3/i2i.md) 기준:
//! - edits에 mask가 없으면 reference-conditioned edit라 프롬프트는 결과
//!   이미지를 묘사해야 하고, 짧은 지시는 원본 복사(copy-collapse)로 무너진다.
//! - image+mask를 보내면 image가 canvas로 승격돼 마스크 안쪽만 다시 그리는
//!   localized inpainting이 된다. 마스크는 RGB 휘도(흰색=다시 그림,
//!   검은색=픽셀 그대로 유지)이며 PNG 알파는 무시된다.
//! - denoise/mask_feather는 options의 "key=value" 문자열로 넘긴다.

use base64::Engine as _;
use std::time::Duration;

use crate::ai_settings::AiSettings;

pub struct GenerateRequest<'a> {
    pub prompt: &'a str,
    pub image_png: Option<&'a [u8]>,
    /// 선택 영역 마스크(흰색=다시 그림). 있으면 canvas inpainting이 된다.
    pub mask_png: Option<&'a [u8]>,
    pub reference_png: Option<&'a [u8]>,
    pub width: usize,
    pub height: usize,
    pub seed: u64,
    pub lora: &'a str,
    pub lora_strength: f32,
}

fn data_uri(png: &[u8]) -> String {
    format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png))
}

/// tela serve에 생성·수정을 요청하고 결과 PNG를 돌려준다.
/// tela가 안 떠 있으면 에이전트 설치·실행 안내를 담은 오류를 낸다.
pub fn generate(settings: &AiSettings, request: &GenerateRequest<'_>) -> Result<Vec<u8>, String> {
    let model_file = settings.resolved_model_file();
    let mut options: Vec<String> = Vec::new();
    if request.lora.trim().is_empty() {
        options.push("lora=none".into());
    } else {
        options.push(format!("lora={}:{}:branch", request.lora.trim(), request.lora_strength));
    }
    let mut body = serde_json::json!({
        "model": model_file,
        "prompt": request.prompt,
        "size": format!("{}x{}", request.width, request.height),
        "seed": request.seed,
        "response_format": "b64_json",
        "output_format": "png",
        "options": options,
    });
    let endpoint = if let Some(image) = request.image_png {
        body["image"] = serde_json::json!(data_uri(image));
        if let Some(mask) = request.mask_png {
            // 공식 inpainting 레시피: denoise 0.85, feather로 경계 블렌드.
            body["mask"] = serde_json::json!(data_uri(mask));
            body["mask_feather"] = serde_json::json!(12);
            if let Some(options) = body["options"].as_array_mut() {
                options.push(serde_json::json!("denoise=0.85"));
            }
        }
        if let Some(reference) = request.reference_png {
            body["refs"] = serde_json::json!([data_uri(reference)]);
        }
        "edits"
    } else {
        "generations"
    };
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(600)))
        .build()
        .into();
    let url = format!("http://127.0.0.1:{}/v1/images/{endpoint}", settings.tela_port);
    let send = |agent: &ureq::Agent| {
        agent.post(&url).header("Content-Type", "application/json").config()
            .http_status_as_error(false).build().send(body.to_string())
    };
    let mut response = match send(&agent) {
        Ok(response) => response,
        Err(first) => {
            // tela가 안 떠 있으면 창 없이(CREATE_NO_WINDOW) 직접 띄우고
            // 준비될 때까지 기다린 뒤 한 번 다시 시도한다.
            ensure_tela_running(settings).map_err(|e| {
                format!("tela 서버(127.0.0.1:{})에 연결하지 못했어요: {first}. 자동 실행도 실패했어요: {e}", settings.tela_port)
            })?;
            send(&agent).map_err(|e| format!("tela 서버에 연결하지 못했어요: {e}"))?
        }
    };
    let status = response.status().as_u16();
    let bytes = response
        .body_mut()
        .with_config()
        .limit(64 * 1024 * 1024)
        .read_to_vec()
        .map_err(|e| e.to_string())?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|_| format!("tela 응답을 읽지 못했어요 (HTTP {status})"))?;
    if status >= 400 {
        let message = value["error"]["message"].as_str().unwrap_or("unknown error");
        return Err(format!("tela 오류 (HTTP {status}): {message}"));
    }
    let b64 = value["data"][0]["b64_json"]
        .as_str()
        .ok_or("tela 응답에 이미지가 없어요")?;
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| format!("tela 결과 디코딩 실패: {e}"))
}

/// tela serve를 콘솔 창 없이 띄운다. 사용자 화면에 CMD 창이 뜨면 안 된다.
fn ensure_tela_running(settings: &AiSettings) -> Result<(), String> {
    let tela = settings.resolved_tela_path();
    if tela.is_empty() {
        return Err("기존 tela 설치를 찾지 못했어요. 에이전트에게 설치를 요청하세요.".into());
    }
    let models = settings.resolved_models_dir();
    let mut command = std::process::Command::new(&tela);
    command.args(["serve", "--listen", &format!("127.0.0.1:{}", settings.tela_port)]);
    if !models.is_empty() {
        let checkpoint = std::path::Path::new(&models).join("diffusion_models").join(settings.resolved_model_file());
        let vae = std::path::Path::new(&models).join("vae").join(&settings.image_vae);
        command.arg("--models").arg(&models).arg("--checkpoint").arg(checkpoint);
        if vae.exists() {
            command.arg("--image-vae").arg(vae);
        }
    }
    command.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.spawn().map_err(|e| e.to_string())?;
    // 모델 로딩에 수 분 걸릴 수 있다 (실측 약 225초).
    let agent: ureq::Agent = ureq::Agent::config_builder().proxy(None)
        .timeout_global(Some(Duration::from_secs(5))).build().into();
    let health = format!("http://127.0.0.1:{}/health", settings.tela_port);
    for _ in 0..72 {
        std::thread::sleep(Duration::from_secs(5));
        if let Ok(mut response) = agent.get(&health).call() {
            if let Ok(text) = response.body_mut().read_to_string() {
                if text.contains("\"ready\":true") {
                    return Ok(());
                }
            }
        }
    }
    Err("tela가 시간 안에 준비되지 않았어요".into())
}
