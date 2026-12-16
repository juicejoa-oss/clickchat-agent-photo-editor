use super::{CMD, Result, server, Value, bad, json, network_error, read_json};
use std::time::Duration;

pub const NO_LORA: &str = "none";

pub struct Model {
    pub unet: String,
    pub lora: Option<String>,
    /// 모델 파라미터가 없으면 Muse 브리지 모드다. 브리지는 그래프에서
    /// 프롬프트와 업로드 이미지 파일명만 추출하므로 모델 검증이 필요 없다.
    pub bridge: bool,
}

impl Model {
    pub fn from_params(params: &Value) -> Result<Self> {
        // 모델 선택 UI는 없다. 모델이 지정되지 않으면 브리지용 최소 그래프를
        // 쓰고, 실제 ComfyUI 모델 그래프(Qwen 등)는 만들지 않는다.
        let specified = params["model"].as_str().filter(|name| supported_model(name));
        let unet = specified.unwrap_or("qwen-image-2.1-turbo-q4_k_m.gguf");
        let lora = params["lora"].as_str()
            .filter(|name| !is_21(unet) && !is_klein(unet) && *name != NO_LORA && is_2511_lora(name))
            .map(str::to_owned);
        Ok(Self { unet: unet.to_owned(), lora, bridge: specified.is_none() })
    }
}

/// Muse 브리지용 최소 그래프. 브리지는 LoadImage 노드의 파일명과
/// 가장 긴 prompt 문자열만 읽으므로 그 둘만 담으면 된다.
/// `meta`가 있으면 노드 "32"(MuseJobMeta)에 작업 맥락(전체 사진 크기,
/// 선택 영역 좌표, 축소 배율 등)을 담아 브리지가 request.json의
/// `context`로 옮긴다. ComfyUI 그래프가 아니므로 실제 ComfyUI에는
/// 보내지 않는다 (브리지 모드 전용).
pub fn bridge_graph(image: &str, prompt: &str, reference: Option<&str>, mask: Option<&str>, meta: Option<&Value>) -> Value {
    let mut graph = json!({
        "2": {"class_type": "LoadImage", "inputs": {"image": image}},
        "3": {"class_type": "CLIPTextEncode", "inputs": {"text": prompt, "prompt": prompt, "image": ["2", 0]}},
        "8": {"class_type": "PreviewImage", "inputs": {"images": ["2", 0]}}
    });
    if let Some(reference) = reference {
        graph["30"] = json!({"class_type": "LoadImage", "inputs": {"image": reference}});
        graph["3"]["inputs"]["reference_image"] = json!(["30", 0]);
    }
    if let Some(mask) = mask {
        graph["31"] = json!({"class_type": "LoadImage", "inputs": {"image": mask}});
        graph["3"]["inputs"]["mask_image"] = json!(["31", 0]);
    }
    if let Some(meta) = meta {
        graph["32"] = json!({"class_type": "MuseJobMeta", "inputs": meta});
    }
    graph
}

#[derive(Default)]
pub struct AiFillModels {
    pub unets: Vec<String>,
    pub loras: Vec<String>,
}

fn normalized(name: &str) -> String {
    name.to_ascii_lowercase().replace('_', "-")
}

pub fn is_21(name: &str) -> bool {
    normalized(name).contains("qwen-image-2.1")
}

pub fn is_klein(name: &str) -> bool {
    normalized(name).contains("flux-2-klein-4b")
}

fn supported_model(name: &str) -> bool {
    is_gguf(name) && (normalized(name).contains("qwen-image-edit-2511") || is_21(name) || is_klein(name))
}

fn is_2511_lora(name: &str) -> bool {
    normalized(name).contains("qwen-image-edit-2511-lightning")
}

fn choices(agent: &ureq::Agent, node: &str, key: &str) -> Result<Vec<String>> {
    let info = read_json(agent.get(format!("{}/object_info/{node}", server())).call().map_err(network_error)?)?;
    let definition = &info[node]["input"]["required"][key];
    let values = definition[0].as_array().or_else(|| definition[1]["options"].as_array());
    Ok(values.into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect())
}

/// Read loader choices from the running server so entries match its accepted filenames.
pub fn ai_fill_models() -> Result<AiFillModels> {
    let agent: ureq::Agent = ureq::Agent::config_builder().proxy(None).max_redirects(0).timeout_global(Some(Duration::from_secs(2))).build().into();
    let mut unets = choices(&agent, "UnetLoaderGGUF", "unet_name")?;
    unets.extend(choices(&agent, "GGUFLoaderKJ", "model_name").unwrap_or_default());
    unets.retain(|name| supported_model(name));
    unets.sort_unstable();
    unets.dedup();
    let loras = choices(&agent, "LoraLoaderModelOnly", "lora_name")?
        .into_iter().filter(|name| is_2511_lora(name)).collect();
    Ok(AiFillModels { unets, loras })
}

fn is_gguf(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("gguf"))
}

pub fn supports_kj(agent: &ureq::Agent, unet: &str) -> bool {
    is_gguf(unet) && choices(agent, "GGUFLoaderKJ", "model_name").is_ok_and(|names| names.iter().any(|name| name == unet))
}

pub fn graph(image: &str, unet: &str, lora: Option<&str>, prompt: &str, seed: u64, use_kj: bool) -> Value {
    let loader = if use_kj {
        json!({"class_type": "GGUFLoaderKJ", "inputs": {
            "model_name": unet, "extra_model_name": "none", "dequant_dtype": "default", "patch_dtype": "default",
            "patch_on_device": false, "enable_fp16_accumulation": false, "attention_override": "none"
        }})
    } else {
        json!({"class_type": "UnetLoaderGGUF", "inputs": {"unet_name": unet}})
    };
    let lightning = lora.is_some_and(|name| {
        let name = name.to_ascii_lowercase();
        name.contains("lightning") && (name.contains("4step") || name.contains("4-step"))
    });
    let (steps, cfg) = if lightning { (4, 1.0) } else { (40, 4.0) };
    let instruction = format!(
        "Edit only the object or area indicated by the translucent magenta highlight. Remove all traces of the highlight and keep the surrounding scene, framing, lighting and texture. Edit request: {prompt}"
    );
    let model_node = if lora.is_some() { "13" } else { "1" };
    let negative = if lightning { "14" } else { "15" };
    let mut graph = json!({
        "1": loader,
        "2": {"class_type": "LoadImage", "inputs": {"image": image}},
        "3": {"class_type": "TextEncodeQwenImageEditPlus", "inputs": {"clip": ["9", 0], "image1": ["2", 0], "prompt": instruction}},
        "5": {"class_type": "VAEEncode", "inputs": {"pixels": ["2", 0], "vae": ["10", 0]}},
        "6": {"class_type": "KSampler", "inputs": {"model": ["12", 0], "positive": ["14", 0], "negative": [negative, 0], "latent_image": ["5", 0], "seed": seed, "steps": steps, "cfg": cfg, "sampler_name": "euler", "scheduler": "simple", "denoise": 1.0}},
        "7": {"class_type": "VAEDecode", "inputs": {"samples": ["6", 0], "vae": ["10", 0]}},
        "8": {"class_type": "PreviewImage", "inputs": {"images": ["7", 0]}},
        "9": {"class_type": "CLIPLoader", "inputs": {"clip_name": "qwen_2.5_vl_7b_fp8_scaled.safetensors", "type": "qwen_image", "device": "default"}},
        "10": {"class_type": "VAELoader", "inputs": {"vae_name": "qwen_image_vae.safetensors"}},
        "12": {"class_type": "ModelSamplingAuraFlow", "inputs": {"model": [model_node, 0], "shift": 3.1}},
        "14": {"class_type": "FluxKontextMultiReferenceLatentMethod", "inputs": {"conditioning": ["16", 0], "reference_latents_method": "index_timestep_zero"}},
        "16": {"class_type": "ReferenceLatent", "inputs": {"conditioning": ["3", 0], "latent": ["5", 0]}}
    });
    if !lightning {
        graph["4"] = json!({"class_type": "TextEncodeQwenImageEditPlus", "inputs": {"clip": ["9", 0], "image1": ["2", 0], "prompt": ""}});
        graph["15"] = json!({"class_type": "FluxKontextMultiReferenceLatentMethod", "inputs": {"conditioning": ["17", 0], "reference_latents_method": "index_timestep_zero"}});
        graph["17"] = json!({"class_type": "ReferenceLatent", "inputs": {"conditioning": ["4", 0], "latent": ["5", 0]}});
    }
    if let Some(lora) = lora {
        graph["13"] = json!({"class_type": "LoraLoaderModelOnly", "inputs": {"model": ["1", 0], "lora_name": lora, "strength_model": 1.0}});
    }
    graph
}

pub fn graph_21(agent: &ureq::Agent, image: &str, unet: &str, prompt: &str, seed: u64) -> Result<Value> {
    let encoders = choices(agent, "CLIPLoader", "clip_name")?;
    let clip = ["qwen3vl_8b_w4a8.safetensors", "qwen3vl_8b_int8_convrot.safetensors", "qwen3vl_8b_fp8_scaled.safetensors"]
        .iter().find_map(|file| encoders.iter().find(|name| name.rsplit(['/', '\\']).next() == Some(*file)))
        .ok_or_else(|| bad(CMD, "Install the Qwen Image 2.1 Qwen3-VL text encoder"))?;
    let mut graph = json!({
        "1": {"class_type": "UnetLoaderGGUF", "inputs": {"unet_name": unet}},
        "2": {"class_type": "LoadImage", "inputs": {"image": image}},
        "3": {"class_type": "TextEncodeQwenImage21", "inputs": {"clip": ["9", 0], "prompt": prompt, "negative_prompt": "", "resolution": 0, "images.image_1": ["2", 0], "vae": ["10", 0]}},
        "6": {"class_type": "KSampler", "inputs": {"model": ["11", 0], "positive": ["3", 0], "negative": ["3", 1], "latent_image": ["3", 2], "seed": seed, "steps": 25, "cfg": 1.0, "sampler_name": "euler", "scheduler": "simple", "denoise": 1.0}},
        "7": {"class_type": "VAEDecode", "inputs": {"samples": ["6", 0], "vae": ["10", 0]}},
        "8": {"class_type": "PreviewImage", "inputs": {"images": ["7", 0]}},
        "9": {"class_type": "CLIPLoader", "inputs": {"clip_name": clip, "type": "qwen_image", "device": "default"}},
        "10": {"class_type": "VAELoader", "inputs": {"vae_name": "qwen_image_2.1_vae_bf16.safetensors"}},
        "11": {"class_type": "QwenImage21Cache", "inputs": {"model": ["1", 0], "device": "auto", "dtype": "int8"}}
    });
    if normalized(unet).contains("-turbo-") {
        graph["6"] = json!({"class_type": "SamplerCustom", "inputs": {
            "model": ["11", 0], "positive": ["3", 0], "negative": ["3", 1], "latent_image": ["3", 2],
            "noise_seed": seed, "add_noise": true, "cfg": 1.0, "sampler": ["12", 0], "sigmas": ["13", 0]
        }});
        graph["12"] = json!({"class_type": "KSamplerSelect", "inputs": {"sampler_name": "euler"}});
        graph["13"] = json!({"class_type": "ManualSigmas", "inputs": {
            "sigmas": "1.0, 0.978453, 0.95418, 0.926626, 0.89508, 0.845148, 0.704534, 0.414568, 0.0"
        }});
    }
    Ok(graph)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lightning_gguf_encodes_one_marked_reference_once() {
        let unet = "unet/qwen-image-edit-2511-Q3_K_M.gguf";
        let lora = "qwen/Qwen-Image-Edit-2511-Lightning-4steps-V1.0-bf16.safetensors";
        let graph = graph("input.png", unet, Some(lora), "Replace the chair", 11, false);
        assert_eq!(graph["1"]["class_type"], "UnetLoaderGGUF");
        assert_eq!(graph["1"]["inputs"]["unet_name"], unet);
        assert_eq!(graph["13"]["inputs"]["lora_name"], lora);
        assert_eq!(graph["12"]["inputs"]["model"], json!(["13", 0]));
        assert_eq!(graph["6"]["inputs"]["steps"], 4);
        assert_eq!(graph["3"]["inputs"]["image1"], json!(["2", 0]));
        assert!(graph["3"]["inputs"].get("image2").is_none());
        assert!(graph["3"]["inputs"].get("vae").is_none());
        assert_eq!(graph["16"]["inputs"]["latent"], graph["6"]["inputs"]["latent_image"]);
        assert!(graph.get("4").is_none());
        assert_eq!(graph["6"]["inputs"]["positive"], graph["6"]["inputs"]["negative"]);
    }

    #[test]
    fn restrict_models_and_keep_lightning_on_2511() {
        // 모델이 없거나 지원되지 않으면 브리지 모드로 떨어진다.
        assert!(Model::from_params(&json!({"checkpoint": "old-inpaint.safetensors"})).unwrap().bridge);
        assert!(Model::from_params(&json!({"model": "other.gguf"})).unwrap().bridge);
        assert!(Model::from_params(&json!({})).unwrap().bridge);
        let model = Model::from_params(&json!({
            "model": "Qwen-Image-2.1-Q8.gguf",
            "lora": "Qwen-Image-Edit-2511-Lightning-4steps-V1.0-bf16.safetensors"
        })).unwrap();
        assert!(model.lora.is_none());
        assert!(!model.bridge);
        let graph = bridge_graph("input.png", "Add a pearl necklace", Some("ref.png"), Some("mask.png"), Some(&json!({"kind": "whole_photo"})));
        assert_eq!(graph["2"]["inputs"]["image"], "input.png");
        assert_eq!(graph["30"]["inputs"]["image"], "ref.png");
        assert_eq!(graph["31"]["inputs"]["image"], "mask.png");
        assert_eq!(graph["3"]["inputs"]["prompt"], "Add a pearl necklace");
        assert_eq!(graph["32"]["class_type"], "MuseJobMeta");
        assert_eq!(graph["32"]["inputs"]["kind"], "whole_photo");
    }
}
