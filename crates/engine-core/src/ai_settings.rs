//! PhotoJanMang AI 설정: ComfyUI 연결과 Krea 2(생성)·MOSS-Image Edit(수정)
//! 모델 파일. 기존 ComfyUI·모델 설치를 먼저 감지해 중복 다운로드하지 않는다.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 생성 백엔드. ComfyUI + Krea 2 Turbo(생성) + MOSS-Image Edit LoRA(수정).
/// 옛 설정 파일의 다른 값(tela 등)은 ComfyUI로 읽는다.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    #[default]
    #[serde(other)]
    Comfy,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSettings {
    pub backend: BackendKind,
    /// ComfyUI 포트 (기본 8188).
    pub comfy_port: u16,
    /// ComfyUI 설치 폴더(Easy-Install 루트 또는 ComfyUI 폴더).
    /// 비어 있으면 기존 설치를 자동 감지한다.
    pub comfy_dir: String,
    /// 모델 폴더. 비어 있으면 기존 모델 폴더를 자동 감지한다.
    pub models_dir: String,
    /// Krea 2 생성 모델 (diffusion_models 하위 상대 경로).
    pub krea_model: String,
    pub krea_clip: String,
    pub krea_vae: String,
    /// MOSS-Image 수정 모델 세트.
    pub moss_model: String,
    pub moss_clip: String,
    pub moss_vae: String,
    pub moss_edit_lora: String,
    /// 생성(Krea 2)에 얹을 사용자 LoRA. 비어 있으면 없음.
    #[serde(alias = "minimax_lora")]
    pub lora: String,
    #[serde(alias = "minimax_lora_strength")]
    pub lora_strength: f32,
    pub seed: u64,
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            backend: BackendKind::Comfy,
            comfy_port: 8188,
            comfy_dir: String::new(),
            models_dir: String::new(),
            // ComfyUI 공식 Krea-2 Turbo 템플릿 파일 세트.
            krea_model: r"krea2\krea2_turbo_fp8_scaled.safetensors".into(),
            krea_clip: "qwen3vl_4b_fp8_scaled.safetensors".into(),
            krea_vae: "qwen_image_vae.safetensors".into(),
            // ComfyUI 공식 MOSS-Image Edit 템플릿 파일 세트 (기존 설치 파일명).
            moss_model: r"moss\moss-image-sft-dit-int8-convrot.safetensors".into(),
            moss_clip: r"moss\qwen3.5_9b_uncensored_int8_convrot.safetensors".into(),
            moss_vae: r"moss\flux2-vae.safetensors".into(),
            moss_edit_lora: r"moss\Edit\moss_image_edit_lora_rank_64_bf16.safetensors".into(),
            lora: String::new(),
            lora_strength: 1.0,
            seed: 0,
        }
    }
}

pub fn settings_path() -> Option<PathBuf> {
    crate::ai_queue::queue_dir().and_then(|dir| dir.parent().map(|parent| parent.join("ai-settings.json")))
}

/// 기존 ComfyUI 설치 후보 (중복 설치 방지: 있는 것을 먼저 쓴다).
pub const COMFY_CANDIDATES: &[&str] = &[
    r"D:\ComfyUI\ComfyUI-Easy-Install",
    r"D:\ComfyUI",
    r"D:\muse1\photojanmang\comfyui",
];
/// 기존 모델 폴더 후보.
pub const MODELS_CANDIDATES: &[&str] = &[r"D:\models", r"D:\muse1\photojanmang\models"];

impl AiSettings {
    /// ComfyUI 루트(main.py가 있는 폴더)를 찾는다. Easy-Install 구조면
    /// 하위 ComfyUI 폴더까지 내려간다.
    pub fn resolved_comfy_root(&self) -> Option<PathBuf> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if !self.comfy_dir.is_empty() {
            candidates.push(PathBuf::from(&self.comfy_dir));
        }
        candidates.extend(COMFY_CANDIDATES.iter().map(PathBuf::from));
        for base in candidates {
            if base.join("main.py").exists() {
                return Some(base);
            }
            let nested = base.join("ComfyUI");
            if nested.join("main.py").exists() {
                return Some(nested);
            }
        }
        None
    }
    /// ComfyUI를 띄울 Python. Easy-Install의 python_embeded를 먼저 쓴다.
    pub fn resolved_comfy_python(&self) -> Option<PathBuf> {
        let root = self.resolved_comfy_root()?;
        for candidate in [
            root.parent().map(|p| p.join("python_embeded").join("python.exe")),
            Some(root.join("python_embeded").join("python.exe")),
        ]
        .into_iter()
        .flatten()
        {
            if candidate.exists() {
                return Some(candidate);
            }
        }
        None
    }
    pub fn resolved_models_dir(&self) -> String {
        if !self.models_dir.is_empty() {
            return self.models_dir.clone();
        }
        MODELS_CANDIDATES
            .iter()
            .find(|c| std::path::Path::new(c).join("diffusion_models").exists())
            .map(|c| c.to_string())
            .unwrap_or_default()
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_comfy_krea_moss() {
        let s = AiSettings::default();
        assert_eq!(s.backend, BackendKind::Comfy);
        assert_eq!(s.comfy_port, 8188);
        assert!(s.krea_model.contains("krea2_turbo"));
        assert!(s.moss_edit_lora.contains("moss_image_edit_lora"));
    }

    #[test]
    fn old_tela_settings_read_as_comfy() {
        let s: AiSettings = serde_json::from_str(r#"{"backend":"tela","tela_port":8765,"minimax_lora":"x.safetensors"}"#).unwrap();
        assert_eq!(s.backend, BackendKind::Comfy);
        assert_eq!(s.comfy_port, 8188);
        assert_eq!(s.lora, "x.safetensors");
    }
}
