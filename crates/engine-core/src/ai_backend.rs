//! 생성 백엔드: tela(sfumato-ai/tela) 단일 바이너리의 OpenAI 호환 서버.
//! MiniMax-H3-Image만 쓴다. 기본 127.0.0.1:8765,
//! POST /v1/images/generations · POST /v1/images/edits (JSON, b64_json).

use base64::Engine as _;
use std::time::Duration;

use crate::ai_settings::{AiSettings, model_files};

pub struct GenerateRequest<'a> {
    pub prompt: &'a str,
    pub image_png: Option<&'a [u8]>,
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
    let files = model_files(settings.tier);
    let mut options: Vec<String> = Vec::new();
    if request.lora.trim().is_empty() {
        options.push("lora=none".into());
    } else {
        options.push(format!("lora={}:{}:branch", request.lora.trim(), request.lora_strength));
    }
    let mut body = serde_json::json!({
        "model": files.minimax_model,
        "prompt": request.prompt,
        "size": format!("{}x{}", request.width, request.height),
        "seed": request.seed,
        "response_format": "b64_json",
        "output_format": "png",
        "options": options,
    });
    let endpoint = if let Some(image) = request.image_png {
        body["image"] = serde_json::json!(data_uri(image));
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
    let mut response = agent
        .post(&url)
        .header("Content-Type", "application/json")
        .config()
        .http_status_as_error(false)
        .build()
        .send(body.to_string())
        .map_err(|e| {
            format!(
                "tela 서버(127.0.0.1:{})에 연결하지 못했어요: {e}. 에이전트에게 tela와 MiniMax 모델 설치·실행을 요청하세요.",
                settings.tela_port
            )
        })?;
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
