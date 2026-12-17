//! 생성 백엔드: ComfyUI 로컬 서버(기본 127.0.0.1:8188).
//! 생성은 Krea 2 Turbo, 수정은 MOSS-Image + Edit LoRA다.
//!
//! 워크플로는 ComfyUI 공식 템플릿 그래프를 API 형식으로 옮긴 것이다
//! (임의로 만들지 않았다):
//! - Krea-2 Turbo Text to Image: UNETLoader(krea2_turbo_fp8_scaled) +
//!   CLIPLoader(qwen3vl_4b_fp8_scaled, type krea2) + qwen_image_vae,
//!   KSampler 8 steps / CFG 1 / euler / simple. (docs.comfy.org Krea 2)
//! - MOSS-Image Image Edit LoRA: SFT INT8 + edit LoRA(강도 1) +
//!   TextEncodeMOSSImageEdit(edit_format Moss-Image-Edit, 양쪽 동일) +
//!   ImageScaleToTotalPixels 1MP + SkipLayerGuidanceDiT(layer 22) +
//!   KSampler 30 steps / CFG 4 / euler / normal.
//!   프롬프트는 "Change only X to Y. Keep ... unchanged." 형식.
//!
//! ComfyUI 통로는 R10 방식이다: POST /upload/image → POST /prompt →
//! GET /history/<id> 폴링 → GET /view 로 결과 PNG를 받는다.
//! 서버가 안 떠 있으면 기존 설치를 창 없이(CREATE_NO_WINDOW) 띄운다.

use std::time::Duration;

use crate::ai_settings::AiSettings;

pub struct GenerateRequest<'a> {
    pub prompt: &'a str,
    /// 수정할 전체 사진. 있으면 MOSS-Image Edit, 없으면 Krea 2 생성.
    pub image_png: Option<&'a [u8]>,
    /// 레퍼런스 이미지 (@image1). 수정에서는 두 번째 참조로 들어간다.
    pub reference_png: Option<&'a [u8]>,
    pub width: usize,
    pub height: usize,
    pub seed: u64,
    pub lora: &'a str,
    pub lora_strength: f32,
}

fn agent(timeout_secs: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(timeout_secs)))
        .build()
        .into()
}

fn base(settings: &AiSettings) -> String {
    format!("http://127.0.0.1:{}", settings.comfy_port)
}

/// ComfyUI가 떠 있는지 확인하고, 없으면 기존 설치를 창 없이 띄운다.
fn ensure_comfy_running(settings: &AiSettings) -> Result<(), String> {
    let health = format!("{}/system_stats", base(settings));
    if agent(5).get(&health).call().is_ok() {
        return Ok(());
    }
    let root = settings
        .resolved_comfy_root()
        .ok_or("기존 ComfyUI 설치를 찾지 못했어요. 에이전트에게 설치를 요청하세요.")?;
    let python = settings
        .resolved_comfy_python()
        .ok_or("ComfyUI Python(python_embeded)을 찾지 못했어요.")?;
    let mut command = std::process::Command::new(&python);
    command
        .args([
            "-I",
            "-W",
            "ignore::FutureWarning",
            "main.py",
            "--windows-standalone-build",
            "--use-sage-attention",
            "--listen",
            "127.0.0.1",
            "--port",
            &settings.comfy_port.to_string(),
        ])
        .current_dir(&root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.spawn().map_err(|e| format!("ComfyUI 실행 실패: {e}"))?;
    // 커스텀 노드가 많아 첫 기동에 수 분 걸릴 수 있다.
    for _ in 0..72 {
        std::thread::sleep(Duration::from_secs(5));
        if agent(5).get(&health).call().is_ok() {
            return Ok(());
        }
    }
    Err("ComfyUI가 시간 안에 준비되지 않았어요".into())
}

/// 이미지를 ComfyUI input 폴더에 올리고 LoadImage용 이름을 돌려준다.
fn upload_image(settings: &AiSettings, png: &[u8], filename: &str) -> Result<String, String> {
    let boundary = "photojanmang-boundary-7f3a";
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"{filename}\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(png);
    body.extend_from_slice(
        format!("\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"overwrite\"\r\n\r\ntrue\r\n--{boundary}--\r\n")
            .as_bytes(),
    );
    let url = format!("{}/upload/image", base(settings));
    let mut response = agent(120)
        .post(&url)
        .header("Content-Type", &format!("multipart/form-data; boundary={boundary}"))
        .config()
        .http_status_as_error(false)
        .build()
        .send(&body[..])
        .map_err(|e| format!("ComfyUI 업로드 실패: {e}"))?;
    let text = response.body_mut().read_to_string().map_err(|e| e.to_string())?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|_| format!("ComfyUI 업로드 응답 오류: {text}"))?;
    let name = value["name"].as_str().ok_or("ComfyUI 업로드 응답에 파일명이 없어요")?;
    let subfolder = value["subfolder"].as_str().unwrap_or_default();
    Ok(if subfolder.is_empty() { name.to_owned() } else { format!("{subfolder}/{name}") })
}

fn node(class_type: &str, inputs: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "class_type": class_type, "inputs": inputs })
}

/// Krea 2 Turbo 생성 그래프 (공식 템플릿).
fn krea_graph(settings: &AiSettings, request: &GenerateRequest<'_>) -> serde_json::Value {
    let mut graph = serde_json::json!({
        "1": node("UNETLoader", serde_json::json!({ "unet_name": settings.krea_model, "weight_dtype": "default" })),
        "2": node("CLIPLoader", serde_json::json!({ "clip_name": settings.krea_clip, "type": "krea2" })),
        "3": node("VAELoader", serde_json::json!({ "vae_name": settings.krea_vae })),
        "4": node("CLIPTextEncode", serde_json::json!({ "text": request.prompt, "clip": ["2", 0] })),
        "5": node("CLIPTextEncode", serde_json::json!({ "text": "", "clip": ["2", 0] })),
        "6": node("EmptySD3LatentImage", serde_json::json!({ "width": request.width, "height": request.height, "batch_size": 1 })),
        "8": node("VAEDecode", serde_json::json!({ "samples": ["7", 0], "vae": ["3", 0] })),
        "9": node("SaveImage", serde_json::json!({ "images": ["8", 0], "filename_prefix": "photojanmang" })),
    });
    let model_ref = if request.lora.trim().is_empty() {
        serde_json::json!(["1", 0])
    } else {
        graph["10"] = node(
            "LoraLoaderModelOnly",
            serde_json::json!({ "model": ["1", 0], "lora_name": request.lora.trim(), "strength_model": request.lora_strength }),
        );
        serde_json::json!(["10", 0])
    };
    graph["7"] = node(
        "KSampler",
        serde_json::json!({
            "model": model_ref, "seed": request.seed, "steps": 8, "cfg": 1.0,
            "sampler_name": "euler", "scheduler": "simple",
            "positive": ["4", 0], "negative": ["5", 0],
            "latent_image": ["6", 0], "denoise": 1.0
        }),
    );
    graph
}

/// MOSS-Image Edit 그래프 (공식 템플릿). 사진은 1MP로 줄여 참조로 넣고,
/// 출력 크기는 줄인 사진과 같다.
fn moss_graph(
    settings: &AiSettings,
    request: &GenerateRequest<'_>,
    image_name: &str,
    reference_name: Option<&str>,
) -> serde_json::Value {
    let encode = |prompt: &str| {
        let mut inputs = serde_json::json!({
            "clip": ["4", 0], "prompt": prompt, "edit_format": "Moss-Image-Edit",
            "images.image_0": ["7", 0], "image_strength": 1.0, "vae": ["5", 0]
        });
        if reference_name.is_some() {
            inputs["images.image_1"] = serde_json::json!(["15", 0]);
        }
        node("TextEncodeMOSSImageEdit", inputs)
    };
    let mut graph = serde_json::json!({
        "1": node("UNETLoader", serde_json::json!({ "unet_name": settings.moss_model, "weight_dtype": "default" })),
        "2": node("LoraLoaderModelOnly", serde_json::json!({ "model": ["1", 0], "lora_name": settings.moss_edit_lora, "strength_model": 1.0 })),
        "3": node("SkipLayerGuidanceDiT", serde_json::json!({
            "model": ["2", 0], "double_layers": "", "single_layers": "22",
            "scale": 3.0, "start_percent": 0.0, "end_percent": 1.0, "rescaling_scale": 0.0
        })),
        "4": node("CLIPLoader", serde_json::json!({ "clip_name": settings.moss_clip, "type": "moss_image" })),
        "5": node("VAELoader", serde_json::json!({ "vae_name": settings.moss_vae })),
        "6": node("LoadImage", serde_json::json!({ "image": image_name })),
        "7": node("ImageScaleToTotalPixels", serde_json::json!({ "image": ["6", 0], "upscale_method": "lanczos", "megapixels": 1.0, "resolution_steps": 16 })),
        "8": encode(request.prompt),
        "9": encode("nsfw, worst quality, bad anatomy, watermark, jpeg artifact"),
        "10": node("GetImageSize", serde_json::json!({ "image": ["7", 0] })),
        "11": node("EmptyFlux2LatentImage", serde_json::json!({ "width": ["10", 0], "height": ["10", 1], "batch_size": 1 })),
        "12": node("KSampler", serde_json::json!({
            "model": ["3", 0], "seed": request.seed, "steps": 30, "cfg": 4.0,
            "sampler_name": "euler", "scheduler": "normal",
            "positive": ["8", 0], "negative": ["9", 0],
            "latent_image": ["11", 0], "denoise": 1.0
        })),
        "13": node("VAEDecode", serde_json::json!({ "samples": ["12", 0], "vae": ["5", 0] })),
        "14": node("SaveImage", serde_json::json!({ "images": ["13", 0], "filename_prefix": "photojanmang" })),
    });
    if let Some(reference) = reference_name {
        graph["15"] = node("LoadImage", serde_json::json!({ "image": reference }));
    }
    graph
}

/// ComfyUI에 그래프를 넣고 결과 PNG를 받아온다.
pub fn generate(settings: &AiSettings, request: &GenerateRequest<'_>) -> Result<Vec<u8>, String> {
    ensure_comfy_running(settings)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let graph = if let Some(image) = request.image_png {
        let image_name = upload_image(settings, image, &format!("photojanmang-{stamp}.png"))?;
        let reference_name = match request.reference_png {
            Some(reference) => Some(upload_image(settings, reference, &format!("photojanmang-ref-{stamp}.png"))?),
            None => None,
        };
        moss_graph(settings, request, &image_name, reference_name.as_deref())
    } else {
        krea_graph(settings, request)
    };
    let body = serde_json::json!({ "prompt": graph, "client_id": "photojanmang" }).to_string();
    let mut response = agent(120)
        .post(&format!("{}/prompt", base(settings)))
        .header("Content-Type", "application/json")
        .config()
        .http_status_as_error(false)
        .build()
        .send(body.as_str())
        .map_err(|e| format!("ComfyUI 작업 등록 실패: {e}"))?;
    let text = response.body_mut().read_to_string().map_err(|e| e.to_string())?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|_| format!("ComfyUI 응답 오류: {text}"))?;
    let prompt_id = value["prompt_id"]
        .as_str()
        .ok_or_else(|| format!("ComfyUI가 작업을 거부했어요: {}", value["error"].to_string()))?
        .to_owned();
    // 완료까지 폴링한다 (모델 로딩 포함 수 분 걸릴 수 있다).
    for _ in 0..450 {
        std::thread::sleep(Duration::from_secs(2));
        let Ok(mut history) = agent(30).get(&format!("{}/history/{prompt_id}", base(settings))).call() else {
            continue;
        };
        let Ok(text) = history.body_mut().read_to_string() else { continue };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        let entry = &value[&prompt_id];
        if entry.is_null() {
            continue;
        }
        if entry["status"]["status_str"].as_str() == Some("error") {
            return Err(format!("ComfyUI 실행 오류: {}", entry["status"].to_string()));
        }
        if let Some(outputs) = entry["outputs"].as_object() {
            for output in outputs.values() {
                if let Some(images) = output["images"].as_array() {
                    if let Some(image) = images.first() {
                        let filename = image["filename"].as_str().unwrap_or_default();
                        let subfolder = image["subfolder"].as_str().unwrap_or_default();
                        let kind = image["type"].as_str().unwrap_or("output");
                        let url = format!(
                            "{}/view?filename={}&subfolder={}&type={}",
                            base(settings),
                            url_encode(filename),
                            url_encode(subfolder),
                            url_encode(kind)
                        );
                        let mut view = agent(120).get(&url).call().map_err(|e| format!("ComfyUI 결과 받기 실패: {e}"))?;
                        return view
                            .body_mut()
                            .with_config()
                            .limit(64 * 1024 * 1024)
                            .read_to_vec()
                            .map_err(|e| e.to_string());
                    }
                }
            }
        }
    }
    Err("ComfyUI 작업이 시간 안에 끝나지 않았어요".into())
}

fn url_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn krea_graph_uses_official_template_settings() {
        let settings = AiSettings::default();
        let graph = krea_graph(
            &settings,
            &GenerateRequest {
                prompt: "a red apple",
                image_png: None,
                reference_png: None,
                width: 1024,
                height: 1024,
                seed: 42,
                lora: "",
                lora_strength: 1.0,
            },
        );
        assert_eq!(graph["7"]["inputs"]["steps"], 8);
        assert_eq!(graph["7"]["inputs"]["cfg"], 1.0);
        assert_eq!(graph["2"]["inputs"]["type"], "krea2");
    }

    #[test]
    fn moss_graph_uses_official_edit_template_settings() {
        let settings = AiSettings::default();
        let graph = moss_graph(
            &settings,
            &GenerateRequest {
                prompt: "Change only the jacket to red. Keep everything else unchanged.",
                image_png: Some(&[]),
                reference_png: None,
                width: 1024,
                height: 1024,
                seed: 42,
                lora: "",
                lora_strength: 1.0,
            },
            "input.png",
            None,
        );
        assert_eq!(graph["12"]["inputs"]["steps"], 30);
        assert_eq!(graph["12"]["inputs"]["cfg"], 4.0);
        assert_eq!(graph["8"]["inputs"]["edit_format"], "Moss-Image-Edit");
        assert_eq!(graph["9"]["inputs"]["edit_format"], "Moss-Image-Edit");
        assert_eq!(graph["4"]["inputs"]["type"], "moss_image");
    }
}
