//! PhotoJanMang AI 설정: ComfyUI 연결, 모델 양자화 등급, LoRA.
//!
//! 기본값은 사양이 낮은 PC를 위한 **최소 양자화(minimal)** 다. 에이전트가
//! 붙어 있으므로, GPU 사양이 좋으면 에이전트가 상위 등급 모델을 내려받아
//! `ai-settings.json`의 등급을 올리는 업그레이드 구조를 쓴다
//! (`write_upgrade_request`가 그 요청 파일을 남긴다).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelTier {
    /// 최소 양자화: MiniMax W4A8/INT4. 기본값.
    Minimal,
    /// 균형: MiniMax INT8.
    Balanced,
    /// 품질: MiniMax BF16.
    Quality,
}

impl ModelTier {
    pub fn label(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Balanced => "balanced",
            Self::Quality => "quality",
        }
    }
    pub fn from_label(s: &str) -> Option<Self> {
        match s {
            "minimal" => Some(Self::Minimal),
            "balanced" => Some(Self::Balanced),
            "quality" => Some(Self::Quality),
            _ => None,
        }
    }
    /// VRAM(GB)에 맞는 권장 등급. 에이전트 업그레이드 판단 기준.
    pub fn recommended(vram_gb: f32) -> Self {
        if vram_gb >= 20.0 {
            Self::Quality
        } else if vram_gb >= 12.0 {
            Self::Balanced
        } else {
            Self::Minimal
        }
    }
}

/// 등급별 모델 파일 세트 (ComfyUI `models/` 하위 폴더 기준).
#[derive(Clone, Debug, Serialize)]
pub struct ModelFiles {
    /// MiniMax H3 Image (선택 모델, 사용자가 직접 내려받는다).
    pub minimax_model: &'static str,
    pub minimax_clip: &'static str,
    pub minimax_vae: &'static str,
}

pub fn model_files(tier: ModelTier) -> ModelFiles {
    // MiniMax-H3-Image 체크포인트 파일명.
    ModelFiles {
        minimax_model: match tier {
            ModelTier::Minimal => "minimax_h3_image_pruned_w4a8.safetensors",
            ModelTier::Balanced => "minimax_h3_image_pruned_int8_convrot.safetensors",
            ModelTier::Quality => "minimax_h3_image_pruned_bf16.safetensors",
        },
        minimax_clip: "qwen3vl_32b_minimax_h3_int8_convrot.safetensors",
        minimax_vae: "minimax_h3_image_vae_fp16.safetensors",
    }
}

/// 생성 백엔드. 방향 전환 검토 중이라 기본값은 미확정(Undecided)이다.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    Undecided,
    #[default]
    /// tela serve OpenAI 호환 API + MiniMax-H3-Image (검토 안).
    Tela,
    /// ComfyUI (보류 중, 기본값 아님).
    Comfy,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSettings {
    pub backend: BackendKind,
    /// tela serve 포트 (기본 8765).
    pub tela_port: u16,
    /// tela 실행 파일 경로 (사용자 지정).
    pub tela_path: String,
    /// 기존 ComfyUI 설치 폴더 (사용자 지정). 비어 있으면 미확인.
    /// 모델 양자화 등급. 기본 minimal.
    pub tier: ModelTier,
    pub minimax_lora: String,
    pub minimax_lora_strength: f32,
    pub seed: u64,
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            backend: BackendKind::Undecided,
            tela_port: 8765,
            tela_path: String::new(),
            tier: ModelTier::Minimal,
            minimax_lora: String::new(),
            minimax_lora_strength: 1.0,
            seed: 0,
        }
    }
}

pub fn settings_path() -> Option<PathBuf> {
    crate::ai_queue::queue_dir().and_then(|dir| dir.parent().map(|parent| parent.join("ai-settings.json")))
}

pub fn load() -> AiSettings {
    settings_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save(settings: &AiSettings) -> Result<(), String> {
    let path = settings_path().ok_or("설정 폴더를 찾을 수 없어요")?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| e.to_string())
}

/// 에이전트 업그레이드 요청을 남긴다. 에이전트(Muse)가 이 파일을 보고
/// GPU 사양에 맞는 등급의 모델을 ComfyUI `models/`에 내려받은 뒤
/// `ai-settings.json`의 `tier`를 올린다. 편집기는 다운로드하지 않는다.
pub fn write_upgrade_request(vram_gb: Option<f32>) -> Result<PathBuf, String> {
    let settings = load();
    let recommended = vram_gb.map(ModelTier::recommended).unwrap_or(ModelTier::Balanced);
    let files = model_files(recommended);
    let dir = crate::ai_queue::queue_dir().ok_or("작업 폴더를 찾을 수 없어요")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join("model-upgrade-request.json");
    let body = serde_json::json!({
        "kind": "model_upgrade",
        "current_tier": settings.tier.label(),
        "recommended_tier": recommended.label(),
        "vram_gb": vram_gb,
        "files": {
            "diffusion_models": [files.minimax_model],
            "text_encoders": [files.minimax_clip],
            "vae": [files.minimax_vae],
        },
        "tela": {
            "repo": "https://github.com/sfumato-ai/tela",
            "windows_install": "irm https://raw.githubusercontent.com/sfumato-ai/tela/main/install.ps1 | iex",
            "serve": format!("tela serve --checkpoint {} --quant dit={} --listen 127.0.0.1:8765", files.minimax_model, match recommended { ModelTier::Minimal => "int4", ModelTier::Balanced => "int8", ModelTier::Quality => "int8" }),
            "license": "BUSL-1.1 (free under $1M revenue/funding; hosted API or >=$1M production needs commercial license)",
        },
        "minimax_files": {
            "note": "MiniMax-H3-Image only. Agent downloads tela and models; minimal quantization by default.",
            "diffusion_models": [files.minimax_model],
            "text_encoders": [files.minimax_clip],
            "vae": [files.minimax_vae],
        },
        "instruction": "Install tela (Windows portable fatbin), download the MiniMax-H3-Image files for recommended_tier (minimal INT4/W4A8 by default), start tela serve on 127.0.0.1:8765, verify GET /health, then set tier in ai-settings.json. Keep minimal files as fallback.",
    });
    std::fs::write(&path, serde_json::to_string_pretty(&body).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_minimal_quantization() {
        assert_eq!(AiSettings::default().tier, ModelTier::Minimal);
        assert!(model_files(ModelTier::Minimal).minimax_model.contains("w4a8"));
    }

    #[test]
    fn tier_recommendation_follows_vram() {
        assert_eq!(ModelTier::recommended(8.0), ModelTier::Minimal);
        assert_eq!(ModelTier::recommended(16.0), ModelTier::Balanced);
        assert_eq!(ModelTier::recommended(24.0), ModelTier::Quality);
    }
}
