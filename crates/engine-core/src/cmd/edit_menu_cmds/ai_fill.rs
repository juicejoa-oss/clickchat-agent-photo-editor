//! AI 지시: ComfyUI + Krea 2(생성)·MOSS-Image Edit(수정).
//! 빈 캔버스일 때만 텍스트로 바로 생성하고, 사진이 있는 전체 문서 지시와
//! 선택 영역 수정은 전체 사진을 맥락으로 보내 편집한다. 선택 영역 결과는
//! 선택 안쪽만 새 레이어로 합성한다.

use super::{Document, EngineError, Layer, LayerContent, PixelFormat, Rect, Result, Session, Surface, Value, bad, json};
use base64::Engine as _;
use photocraft_algo::matting::gaussian_blur;

const CMD: &str = "edit.aiFill";

pub(super) fn available(s: &Session) -> std::result::Result<(), String> {
    let doc = &s.active().ok_or("Open a document first")?.doc;
    if doc.pixel_format().mode != PixelFormat::RGBA8.mode || doc.depth != PixelFormat::RGBA8.sample {
        return Err("Marking requires an 8-bit RGB document".into());
    }
    Ok(())
}

/// 생성형 확장·배경 제거·피사체 선택은 제거됐다.
pub(super) fn expand_available(_s: &Session) -> std::result::Result<(), String> {
    Err("Removed; mark the area and ask Muse instead".into())
}
pub(super) fn expand(_s: &mut Session, _params: &Value) -> Result<Value> {
    Err(bad("edit.aiExpand", "Removed; mark the area and ask Muse instead"))
}
pub(super) fn subject_available(_s: &Session) -> std::result::Result<(), String> {
    Err("Removed; mark the area and ask Muse instead".into())
}
pub(super) fn remove_background(_s: &mut Session, _params: &Value) -> Result<Value> {
    Err(bad("edit.aiRemoveBackground", "Removed; mark the area and ask Muse instead"))
}
pub(super) fn select_subject(_s: &mut Session, _params: &Value) -> Result<Value> {
    Err(bad("edit.aiSelectSubject", "Removed; mark the area and ask Muse instead"))
}

pub(super) fn fill(s: &mut Session, params: &Value) -> Result<Value> {
    let whole_document = params["wholeDocument"].as_bool() == Some(true);
    available(s).map_err(EngineError::Other)?;
    if !whole_document {
        let doc = &s.active().ok_or(EngineError::NoDocument)?.doc;
        if doc.selection.as_ref().is_none_or(|mask| mask.content_bounds().intersect(&doc.bounds()).is_empty()) {
            return Err(EngineError::Other("Select the area to edit first, or instruct on the whole canvas".into()));
        }
    }
    let mut settings = crate::ai_settings::load();
    if let Some(lora) = params["lora"].as_str() {
        settings.lora = if lora == "none" { String::new() } else { lora.to_owned() };
    }
    if let Some(strength) = params["loraStrength"].as_f64() {
        settings.lora_strength = strength as f32;
    }
    let prompt = params["prompt"]
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("Seamless continuation of the surrounding background, matching lighting and texture")
        .to_owned();
    let prompt = if prompt.eq_ignore_ascii_case("remove") {
        "Remove the main object in the selected area, including its shadow. Reconstruct the background behind it.".to_owned()
    } else {
        prompt
    };
    let reference = match params["referencePng"].as_str().filter(|value| !value.is_empty()) {
        Some(value) if value.len() <= 12 * 1024 * 1024 => {
            let bytes = base64::engine::general_purpose::STANDARD.decode(value).map_err(|_| bad(CMD, "Invalid reference image"))?;
            if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                return Err(bad(CMD, "Reference image must be a PNG"));
            }
            Some(bytes)
        }
        Some(_) => return Err(bad(CMD, "Reference image is too large")),
        None if prompt.contains("@image1") => return Err(bad(CMD, "Add a reference image to use @image1")),
        None => None,
    };
    let label = {
        let excerpt: String = prompt.chars().take(40).collect();
        if prompt.chars().count() > 40 { format!("AI 지시: {excerpt}…") } else { format!("AI 지시: {excerpt}") }
    };
    let softness = params["softness"].as_f64().unwrap_or(0.0);
    if !(0.0..=24.0).contains(&softness) {
        return Err(bad(CMD, "Result blur must be between 0 and 24 pixels"));
    }
    let max_side = if params["quality"].as_str() == Some("fast") { 1024.0 } else { 2048.0 };
    let doc = s.active().ok_or(EngineError::NoDocument)?.doc.clone();
    let doc = if whole_document && doc.selection.as_ref().is_none_or(|mask| mask.content_bounds().intersect(&doc.bounds()).is_empty()) {
        let mut owned = (*doc).clone();
        owned.selection = Some(Surface::with_default(PixelFormat::GRAY8, &[1.0]));
        std::sync::Arc::new(owned)
    } else {
        doc
    };
    let doc_id = doc.id;
    let apply_label = label.clone();
    let work_persist_id = crate::ai_queue::create(crate::ai_queue::NewAiJob {
        label: label.clone(),
        prompt: prompt.clone(),
        quality: params["quality"].as_str().map(str::to_owned),
        softness: Some(softness),
        document_name: doc.name.clone(),
        document_path: s.active().and_then(|st| st.path.clone()),
        document_id: doc_id.0,
        bounds: if whole_document {
            let b = doc.bounds();
            Some([b.x0, b.y0, b.x1, b.y1])
        } else {
            doc.selection.as_ref().map(|mask| mask.content_bounds().intersect(&doc.bounds())).filter(|b| !b.is_empty()).map(|b| [b.x0, b.y0, b.x1, b.y1])
        },
        reference_png: reference.clone(),
    });
    // 사진이 있는 전체 문서 지시는 편집이다. 텍스트 생성만 하면 사진이
    // 사라지고 지시문 글자만 그려진 포스터가 나온다. 빈 캔버스일 때만 생성.
    let blank_canvas = whole_document && is_blank_canvas(&doc);
    crate::jobs::run(
        s,
        &label,
        false,
        move |ctx| {
            if blank_canvas {
                return generate_fill(&doc, &settings, &prompt, reference.as_deref(), ctx, work_persist_id.as_deref());
            }
            let selection = doc.selection.as_ref().ok_or_else(|| bad(CMD, "No selection"))?;
            let bounds = selection.content_bounds().intersect(&doc.bounds());
            edit_fill(&doc, selection, bounds, whole_document, &settings, &prompt, reference.as_deref(), softness, max_side, ctx, work_persist_id.as_deref())
        },
        move |s, (rect, pixels)| {
            let index =
                s.documents().iter().position(|st| st.doc.id == doc_id).ok_or_else(|| bad(CMD, "The document was closed before the AI job finished"))?;
            let previous = s.active_index();
            s.set_active(index);
            let outcome = s.edit(&apply_label, |doc, active| {
                let mut layer = Layer::raster(doc.next_layer_name("AI 지시 결과"), PixelFormat::RGBA8);
                let surface = layer.surface_mut().ok_or_else(|| bad(CMD, "Could not create the result layer"))?;
                surface.write_region(rect, &pixels);
                surface.prune();
                let id = doc.insert_above(None, layer);
                *active = Some(id);
                Ok(id)
            });
            if let Some(previous) = previous {
                s.set_active(previous.min(s.documents().len().saturating_sub(1)));
            }
            Ok(json!({"layer": outcome?.0}))
        },
    )
}

fn context_size(doc_w: usize, doc_h: usize, max_side: f32) -> (usize, usize, usize, usize, f32) {
    let scale = (max_side / doc_w.max(doc_h) as f32).min(1.0);
    let sw = ((doc_w as f32 * scale).round() as usize).max(1);
    let sh = ((doc_h as f32 * scale).round() as usize).max(1);
    (sw, sh, sw.max(64).next_multiple_of(32), sh.max(64).next_multiple_of(32), scale)
}

/// 맥락본을 총 픽셀 수로 제한한다. 에이전트 지목 경로는 큰 사진도
/// 4MP까지 보내고(스크립트도 최대 4MP로 처리), 안 바뀐 부분은
/// Snapback + 바뀐 부분만 합성으로 원본 해상도를 지킨다.
fn context_size_mp(doc_w: usize, doc_h: usize, max_pixels: f64) -> (usize, usize, usize, usize, f32) {
    let scale = (max_pixels / (doc_w as f64 * doc_h as f64)).sqrt().min(1.0);
    let sw = ((doc_w as f64 * scale).round() as usize).max(1);
    let sh = ((doc_h as f64 * scale).round() as usize).max(1);
    (sw, sh, sw.max(64).next_multiple_of(32), sh.max(64).next_multiple_of(32), scale as f32)
}

/// 에이전트 결과(전체 사진 맥락본 크기)를 선택 영역 패치로 합성한다.
/// 알파는 원래 선택 커버리지 그대로라 선택/마스크 바깥 픽셀은 투명하게
/// 남아 원본이 그대로 보인다 (경계 밖으로 페더링이 번지지 않는다).
/// `planes`는 채널별 평면(각 `width * height`), 샘플링은 문서 좌표를
/// 맥락본 좌표로 매핑한다.
fn composite_patch(planes: &[Vec<f32>; 3], width: usize, sw: usize, sh: usize, doc_rect: Rect, patch: Rect, alpha: &[f32]) -> Vec<f32> {
    composite_patch_in(planes, width, sw, sh, doc_rect, patch, alpha)
}

/// 결과 이미지가 문서 전체가 아니라 `src_rect`(문서 좌표)에 대응할 때의 합성.
/// 아웃페인팅 결과는 넓어진 캔버스 전체가 결과라 src_rect가 문서보다 크다.
fn composite_patch_in(planes: &[Vec<f32>; 3], width: usize, sw: usize, sh: usize, src_rect: Rect, patch: Rect, alpha: &[f32]) -> Vec<f32> {
    let doc_rect = src_rect;
    let (dw, dh) = (doc_rect.width() as f32, doc_rect.height() as f32);
    let (pw, ph) = (patch.width() as usize, patch.height() as usize);
    let sample = |plane: &[f32], doc_x: i32, doc_y: i32| {
        let sx = (((doc_x - doc_rect.x0) as f32 + 0.5) * sw as f32 / dw - 0.5).clamp(0.0, (sw - 1) as f32);
        let sy = (((doc_y - doc_rect.y0) as f32 + 0.5) * sh as f32 / dh - 0.5).clamp(0.0, (sh - 1) as f32);
        let (x0, y0) = (sx as usize, sy as usize);
        let (x1, y1) = ((x0 + 1).min(sw - 1), (y0 + 1).min(sh - 1));
        let (dx, dy) = (sx - x0 as f32, sy - y0 as f32);
        let a = plane[y0 * width + x0] * (1.0 - dx) + plane[y0 * width + x1] * dx;
        let b = plane[y1 * width + x0] * (1.0 - dx) + plane[y1 * width + x1] * dx;
        a * (1.0 - dy) + b * dy
    };
    let mut pixels = vec![0.0; pw * ph * 4];
    for (i, pixel) in pixels.chunks_exact_mut(4).enumerate() {
        if alpha[i] > 0.0 {
            let doc_x = patch.x0 + (i % pw) as i32;
            let doc_y = patch.y0 + (i / pw) as i32;
            for channel in 0..3 {
                pixel[channel] = sample(&planes[channel], doc_x, doc_y).clamp(0.0, 1.0);
            }
            pixel[3] = alpha[i].clamp(0.0, 1.0);
        }
    }
    pixels
}

/// 브리지(사용자 본인의 에이전트) 경로: 선택 영역 크롭이 아니라 전체
/// 사진을 맥락으로 보낸다. 작업에는 전체 사진(input.png), 마스크
/// (mask.png, 흰색=바꿀 안쪽), 지시(prompt), 선택 영역 좌표·축소 배율
/// (context 메타데이터)이 함께 들어간다. 결과가 돌아오면 선택 안쪽만
/// 새 레이어 패치로 얹히고 바깥은 원본 그대로다.
///
/// 큰 사진 처리: 맥락본은 긴 변 `max_side`(자세히 2048, 빠르게 1024)까지
/// 축소하고, 렌더·마스크 읽기는 가로 띠 단위로 나눠 전체 해상도 버퍼를
/// 만들지 않는다. 선택 영역 자체가 16메가픽셀을 넘으면 패치를 만들 수
/// 없어 명시적으로 거부한다 (조용히 크롭으로 되돌아가지 않는다).
#[allow(clippy::too_many_arguments)]
fn edit_fill(
    doc: &Document,
    selection: &Surface,
    bounds: Rect,
    whole_document: bool,
    settings: &crate::ai_settings::AiSettings,
    prompt: &str,
    reference: Option<&[u8]>,
    softness: f64,
    max_side: f32,
    ctx: &crate::jobs::JobCtx,
    persist_id: Option<&str>,
) -> Result<(Rect, Vec<f32>)> {
    let doc_rect = doc.bounds();
    let (dw, dh) = (doc_rect.width() as usize, doc_rect.height() as usize);
    if dw == 0 || dh == 0 {
        return Err(bad(CMD, "The document is empty"));
    }
    let patch = if whole_document { doc_rect } else { bounds };
    if patch.width() == 0 || patch.height() == 0 {
        return Err(bad(CMD, "Select the area to fill first"));
    }
    if (patch.width() as u64) * (patch.height() as u64) > 16_000_000 {
        return Err(bad(CMD, "Select a smaller region for AI Fill (the selected region itself is over 16 megapixels)."));
    }
    let (sw, sh, width, height, scale) = context_size(dw, dh, max_side);
    // 전체 사진을 띠 단위로 렌더해 맥락본으로 평균 축소한다.
    let mut rgba = vec![0u8; width * height * 4];
    let mut mask_rgba = vec![0u8; width * height * 4];
    for pixel in mask_rgba.chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    // 출력 행 묶음 하나가 원본 256행을 넘지 않게 나눈다.
    let rows_per_chunk = (256 * sh / dh).clamp(1, sh);
    let mut out_y = 0;
    while out_y < sh {
        ctx.check()?;
        let chunk_end = (out_y + rows_per_chunk).min(sh);
        let src_y0 = (out_y * dh).div_ceil(sh);
        let src_y1 = (chunk_end * dh).div_ceil(sh).max(src_y0 + 1).min(dh);
        let band = Rect { x0: doc_rect.x0, y0: doc_rect.y0 + src_y0 as i32, x1: doc_rect.x1, y1: doc_rect.y0 + src_y1 as i32 };
        let image = photocraft_compose::render(doc, band);
        if image.px.len() != dw * (src_y1 - src_y0) {
            return Err(bad(CMD, "Could not render the document"));
        }
        let cover = if whole_document {
            vec![1.0; dw * (src_y1 - src_y0)]
        } else {
            crate::content_sampling::read_window_mask(selection, band, &|| ctx.cancelled()).ok_or(EngineError::Cancelled)?
        };
        for y in out_y..chunk_end {
            let y0 = (y * dh).div_ceil(sh);
            let y1 = (((y + 1) * dh).div_ceil(sh)).max(y0 + 1);
            for x in 0..width {
                let sx = x.min(sw - 1);
                let x0 = (sx * dw).div_ceil(sw);
                let x1 = (((sx + 1) * dw).div_ceil(sw)).max(x0 + 1);
                let mut rgb = [0.0; 3];
                let mut coverage = 0.0;
                for yy in y0..y1 {
                    for xx in x0..x1 {
                        let pixel = image.px[(yy - src_y0) * dw + xx];
                        for c in 0..3 {
                            rgb[c] += pixel[c] * pixel[3] + 0.5 * (1.0 - pixel[3]);
                        }
                        coverage += cover[(yy - src_y0) * dw + xx];
                    }
                }
                let count = ((x1 - x0) * (y1 - y0)) as f32;
                let i = (y * width + x) * 4;
                for c in 0..3 {
                    rgba[i + c] = (255.0 * (rgb[c] / count).clamp(0.0, 1.0)).round() as u8;
                }
                rgba[i + 3] = 255;
                if x < sw {
                    let byte = (255.0 * (coverage / count).clamp(0.0, 1.0)).round() as u8;
                    mask_rgba[i] = byte;
                    mask_rgba[i + 1] = byte;
                    mask_rgba[i + 2] = byte;
                }
            }
        }
        out_y = chunk_end;
    }
    // 32 배수 패딩 행은 마지막 내용 행을 복제한다 (열 패딩은 위에서 처리).
    for y in sh..height {
        let (src, dst) = ((sh - 1) * width * 4, y * width * 4);
        rgba.copy_within(src..src + width * 4, dst);
    }
    ctx.progress(0.15, "ComfyUI가 생성 중");
    let seed = if settings.seed != 0 {
        settings.seed
    } else {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_micros() as u64
    };
    let encoded = encode_rgba(width as u32, height as u32, &rgba)?;
    // MOSS-Image Edit 공식 프롬프트 형식: 바꿀 것만 적고 나머지는 유지하라고
    // 붙인다. "Change only X to Y. Keep ... unchanged." (ComfyUI 템플릿 문서)
    let instruction = if prompt.to_ascii_lowercase().contains("keep ") {
        prompt.to_owned()
    } else {
        format!("{prompt}. Keep the character, face, hair, pose, background and composition unchanged.")
    };
    let generated = crate::ai_backend::generate(
        settings,
        &crate::ai_backend::GenerateRequest {
            prompt: &instruction,
            image_png: Some(&encoded),
            reference_png: reference,
            width,
            height,
            seed,
            lora: &settings.lora,
            lora_strength: settings.lora_strength,
        },
    )
    .map_err(|e| bad(CMD, e))?;
    let decoder = png::Decoder::new(std::io::Cursor::new(generated));
    let mut reader = decoder.read_info().map_err(network_error)?;
    let info = reader.info();
    if info.bit_depth != png::BitDepth::Eight || !matches!(info.color_type, png::ColorType::Rgb | png::ColorType::Rgba) {
        return Err(bad(CMD, "The backend returned an unexpected image format"));
    }
    let (out_w, out_h) = (info.width as usize, info.height as usize);
    let mut bytes = vec![0; reader.output_buffer_size().ok_or_else(|| bad(CMD, "Invalid result buffer size"))?];
    let frame = reader.next_frame(&mut bytes).map_err(network_error)?;
    let stride = frame.color_type.samples();
    // 경계 부드럽게 기본값 0: 사용자가 올렸을 때만 결과 픽셀을 흐린다.
    // 알파(선택 커버리지)는 어느 경우에도 선택 밖으로 번지지 않는다.
    let mut planes: [Vec<f32>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for (channel, plane) in planes.iter_mut().enumerate() {
        ctx.check()?;
        let raw: Vec<f32> = bytes.chunks_exact(stride).map(|p| f32::from(p[channel]) / 255.0).collect();
        *plane = if softness > 0.0 { gaussian_blur(&raw, out_w, out_h, softness as f32 * scale) } else { raw };
    }
    // 변화 없는 결과를 성공으로 처리하지 않는다: 마스크 안쪽(전체 문서면
    // 전체)이 입력과 사실상 같으면 실패로 돌려 지시를 바꿔 재시도하게 한다.
    if out_w == width && out_h == height {
        let (mut diff_sum, mut changed, mut counted) = (0.0f64, 0u64, 0u64);
        for i in 0..width * height {
            if !whole_document && mask_rgba[i * 4] < 128 {
                continue;
            }
            counted += 1;
            let mut d = 0.0f32;
            for c in 0..3 {
                d = d.max((planes[c][i] - f32::from(rgba[i * 4 + c]) / 255.0).abs());
            }
            diff_sum += f64::from(d);
            if d > 8.0 / 255.0 {
                changed += 1;
            }
        }
        if counted > 0 && diff_sum / counted as f64 <= 1.0 / 255.0 && (changed as f64) < counted as f64 * 0.001 {
            return Err(bad(
                CMD,
                "ComfyUI 결과가 원본과 거의 같아 지시가 반영되지 않았어요. 바꿀 것을 영어로 적어 다시 시도해 주세요 (예: Add red-tinted sunglasses with a black frame over her eyes). 오른쪽 Muse 패널에 번역을 맡겨도 돼요.",
            ));
        }
    }
    let alpha = if whole_document {
        vec![1.0; patch.width() as usize * patch.height() as usize]
    } else {
        crate::content_sampling::read_window_mask(selection, patch, &|| ctx.cancelled()).ok_or(EngineError::Cancelled)?
    };
    let pixels = composite_patch(&planes, out_w, out_w, out_h, doc_rect, patch, &alpha);
    if let Some(persist_id) = persist_id {
        let patch_png: Vec<u8> = pixels.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8).collect();
        if let Ok(png) = encode_rgba(patch.width(), patch.height(), &patch_png) {
            crate::ai_queue::save_result_png(persist_id, &png, [patch.x0, patch.y0, patch.x1, patch.y1]);
        }
    }
    Ok((patch, pixels))
}

/// 빈 캔버스 판정: 보이는 내용이 없거나(전부 투명) 한 가지 색으로만
/// 채워진 캔버스(새 문서의 흰 배경 등). 사진은 균일하지 않으므로 편집으로 간다.
fn is_blank_canvas(doc: &Document) -> bool {
    let rect = doc.bounds();
    let (dw, dh) = (rect.width(), rect.height());
    if dw <= 0 || dh <= 0 {
        return true;
    }
    let step_x = (dw / 512).max(1);
    let step_y = ((dh / 512).max(1)) as i32;
    let mut first: Option<[f32; 4]> = None;
    let mut y = rect.y0;
    while y < rect.y1 {
        let band = Rect { x0: rect.x0, y0: y, x1: rect.x1, y1: (y + step_y).min(rect.y1) };
        let image = photocraft_compose::render(doc, band);
        if image.px.len() != dw as usize * band.height() as usize {
            return false;
        }
        let mut x = 0usize;
        while x < dw as usize {
            let px = image.px[x];
            match first {
                None => first = Some(px),
                Some(f) if px.iter().zip(f).any(|(a, b)| (a - b).abs() > 1.0 / 255.0) => return false,
                _ => {}
            }
            x += step_x as usize;
        }
        y += step_y;
    }
    true
}

/// 빈 캔버스 생성: Krea 2 Turbo로 바로 생성해 문서 전체
/// 크기 레이어로 얹는다. 사진이 있는 문서는 여기로 오지 않는다.
fn generate_fill(
    doc: &Document,
    settings: &crate::ai_settings::AiSettings,
    prompt: &str,
    reference: Option<&[u8]>,
    ctx: &crate::jobs::JobCtx,
    persist_id: Option<&str>,
) -> Result<(Rect, Vec<f32>)> {
    let rect = doc.bounds();
    let (dw, dh) = (rect.width() as usize, rect.height() as usize);
    if dw == 0 || dh == 0 || dw * dh > 16_000_000 {
        return Err(bad(CMD, "Canvas size is not supported for generation (up to 16 megapixels)"));
    }
    // 모델 권장 범위(변당 1024~2048, 32 배수)로 맞춰 생성하고 문서 크기로 되돌린다.
    let scale = (1024.0 / dw.min(dh) as f32).max(1.0).min(2048.0 / dw.max(dh) as f32);
    let width = ((dw as f32 * scale).round() as usize).clamp(512, 2048).next_multiple_of(32);
    let height = ((dh as f32 * scale).round() as usize).clamp(512, 2048).next_multiple_of(32);
    let seed = if settings.seed != 0 {
        settings.seed
    } else {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_micros() as u64
    };
    ctx.progress(0.15, "ComfyUI가 생성 중");
    let generated = crate::ai_backend::generate(
        settings,
        &crate::ai_backend::GenerateRequest {
            prompt,
            image_png: None,
            reference_png: reference,
            width,
            height,
            seed,
            lora: &settings.lora,
            lora_strength: settings.lora_strength,
        },
    )
    .map_err(|e| bad(CMD, e))?;
    let decoder = png::Decoder::new(std::io::Cursor::new(generated));
    let mut reader = decoder.read_info().map_err(network_error)?;
    let info = reader.info();
    if info.bit_depth != png::BitDepth::Eight || !matches!(info.color_type, png::ColorType::Rgb | png::ColorType::Rgba) {
        return Err(bad(CMD, "ComfyUI returned an unexpected image format"));
    }
    let (out_w, out_h) = (info.width as usize, info.height as usize);
    let mut bytes = vec![0; reader.output_buffer_size().ok_or_else(|| bad(CMD, "Invalid result buffer size"))?];
    let frame = reader.next_frame(&mut bytes).map_err(network_error)?;
    let stride = frame.color_type.samples();
    let mut planes: [Vec<f32>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for (channel, plane) in planes.iter_mut().enumerate() {
        *plane = bytes.chunks_exact(stride).map(|p| f32::from(p[channel]) / 255.0).collect();
    }
    let alpha = vec![1.0; dw * dh];
    let pixels = composite_patch(&planes, out_w, out_w, out_h, rect, rect, &alpha);
    if let Some(persist_id) = persist_id {
        let png: Vec<u8> = pixels.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8).collect();
        if let Ok(png) = encode_rgba(dw as u32, dh as u32, &png) {
            crate::ai_queue::save_result_png(persist_id, &png, [rect.x0, rect.y0, rect.x1, rect.y1]);
        }
    }
    Ok((rect, pixels))
}

fn encode_rgba(w: u32, h: u32, data: &[u8]) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(network_error)?;
    writer.write_image_data(data).map_err(network_error)?;
    writer.finish().map_err(network_error)?;
    Ok(bytes)
}

fn network_error(error: impl std::fmt::Display) -> EngineError {
    bad(CMD, format!("ComfyUI: {error}"))
}

// ── 에이전트 교환: 편집기는 지목만, 지시는 에이전트에게 ─────────────────────
// 사용자는 영역을 클릭해 지목·체크만 한다. 지시 입력창·AI 설정은 편집기에
// 없다. 지목 체크를 누르면 전체 사진 맥락본(input.png)·마스크(mask.png)·
// job.json이 교환 폴더 inbox에 남고, 에이전트(뮤즈)가 메인 채팅 지시를 받아
// ComfyUI(Krea 2 생성·Ideogram 4.6 수정/아웃페인팅)로 처리해
// output/<id>/result.png를 넣으면 "결과 가져오기"가 지시 내용 이름의
// 새 레이어로 합성한다 (바뀐 부분만 얹어 원본 해상도를 지킨다).

fn render_context(doc: &Document, whole_document: bool) -> Result<(Vec<u8>, Vec<u8>, usize, usize, usize, usize)> {
    let doc_rect = doc.bounds();
    let (dw, dh) = (doc_rect.width() as usize, doc_rect.height() as usize);
    if dw == 0 || dh == 0 {
        return Err(bad(CMD, "The document is empty"));
    }
    let (sw, sh, width, height, _scale) = context_size_mp(dw, dh, 4_000_000.0);
    let mut rgba = vec![0u8; width * height * 4];
    let mut mask_rgba = vec![0u8; width * height * 4];
    for pixel in mask_rgba.chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    let rows_per_chunk = (256 * sh / dh).clamp(1, sh);
    let mut out_y = 0;
    while out_y < sh {
        let chunk_end = (out_y + rows_per_chunk).min(sh);
        let src_y0 = (out_y * dh).div_ceil(sh);
        let src_y1 = (chunk_end * dh).div_ceil(sh).max(src_y0 + 1).min(dh);
        let band = Rect { x0: doc_rect.x0, y0: doc_rect.y0 + src_y0 as i32, x1: doc_rect.x1, y1: doc_rect.y0 + src_y1 as i32 };
        let image = photocraft_compose::render(doc, band);
        if image.px.len() != dw * (src_y1 - src_y0) {
            return Err(bad(CMD, "Could not render the document"));
        }
        let cover = if whole_document {
            vec![1.0; dw * (src_y1 - src_y0)]
        } else {
            let selection = doc.selection.as_ref().ok_or_else(|| bad(CMD, "No selection"))?;
            crate::content_sampling::read_window_mask(selection, band, &|| false).ok_or(EngineError::Cancelled)?
        };
        for y in out_y..chunk_end {
            let y0 = (y * dh).div_ceil(sh);
            let y1 = (((y + 1) * dh).div_ceil(sh)).max(y0 + 1);
            for x in 0..width {
                let sx = x.min(sw - 1);
                let x0 = (sx * dw).div_ceil(sw);
                let x1 = (((sx + 1) * dw).div_ceil(sw)).max(x0 + 1);
                let mut rgb = [0.0; 3];
                let mut coverage = 0.0;
                for yy in y0..y1 {
                    for xx in x0..x1 {
                        let pixel = image.px[(yy - src_y0) * dw + xx];
                        for c in 0..3 {
                            rgb[c] += pixel[c] * pixel[3] + 0.5 * (1.0 - pixel[3]);
                        }
                        coverage += cover[(yy - src_y0) * dw + xx];
                    }
                }
                let count = ((x1 - x0) * (y1 - y0)) as f32;
                let i = (y * width + x) * 4;
                for c in 0..3 {
                    rgba[i + c] = (255.0 * (rgb[c] / count).clamp(0.0, 1.0)).round() as u8;
                }
                rgba[i + 3] = 255;
                if x < sw {
                    let byte = (255.0 * (coverage / count).clamp(0.0, 1.0)).round() as u8;
                    mask_rgba[i] = byte;
                    mask_rgba[i + 1] = byte;
                    mask_rgba[i + 2] = byte;
                }
            }
        }
        out_y = chunk_end;
    }
    for y in sh..height {
        let (src, dst) = ((sh - 1) * width * 4, y * width * 4);
        rgba.copy_within(src..src + width * 4, dst);
    }
    Ok((encode_rgba(width as u32, height as u32, &rgba)?, encode_rgba(width as u32, height as u32, &mask_rgba)?, width, height, sw, sh))
}

/// 결과 레이어 이름: 스크립트가 넣은 layerName, 없으면 지시 내용에서 만든다.
fn result_layer_name(meta: &Value) -> String {
    let raw = ["layerName", "instruction", "prompt"].iter().find_map(|key| meta[*key].as_str().filter(|v| !v.trim().is_empty())).unwrap_or("뮤즈 결과");
    let text = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > 48 { format!("{}…", text.chars().take(47).collect::<String>().trim_end()) } else { text }
}

/// 에이전트 결과 레이어 표시. 같은 지목을 재처리하면 이전 중간 결과
/// 레이어를 새 결과로 교체해 레이어가 쌓이지 않게 한다. 레이어 XMP에
/// 지목 id를 남기므로 저장·다시 열기 뒤에도 같은 작업인지 알 수 있다.
const RESULT_XMP_NS: &str = "urn:photojanmang:result";

fn result_layer_xmp(source_job: &str) -> std::sync::Arc<str> {
    let escaped = source_job.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:photojanmang=\"{RESULT_XMP_NS}\" photojanmang:sourceJobId=\"{escaped}\"/></rdf:RDF></x:xmpmeta>"
    )
    .into()
}

fn layer_source_job(layer: &Layer) -> Option<String> {
    let xmp = layer.xmp.as_deref()?;
    if !xmp.contains(RESULT_XMP_NS) {
        return None;
    }
    let rest = xmp.split("photojanmang:sourceJobId=\"").nth(1)?;
    let raw = rest.split('"').next()?;
    Some(raw.replace("&quot;", "\"").replace("&gt;", ">").replace("&lt;", "<").replace("&amp;", "&"))
}

/// 결과 레이어 이름의 바탕 이름. 편집기가 붙인 번호(" 1"), 재시도 번호
/// (" (2)"), 최종 표시(" (최종)")를 떼어 같은 작업의 옛 레이어를 찾는다.
fn base_result_name(name: &str) -> &str {
    let mut base = name.trim();
    loop {
        let stripped = if let Some(b) = base.strip_suffix(" (최종)").or_else(|| base.strip_suffix(" (final)")) {
            b
        } else if base.ends_with(')') {
            match base.rfind(" (") {
                Some(i) if base[i + 2..base.len() - 1].bytes().all(|c| c.is_ascii_digit()) && i + 2 < base.len() - 1 => &base[..i],
                _ => base,
            }
        } else if let Some((b, n)) = base.rsplit_once(' ') {
            if !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) { b } else { base }
        } else {
            base
        };
        if stripped == base {
            return base;
        }
        base = stripped.trim_end();
    }
}

/// 새 결과가 교체해야 할 이전 레이어인가. 표시가 있는 레이어는 같은
/// 지목이면 교체한다(복사본은 이름에 copy가 붙어 남는다). 표시가 없는
/// 옛 빌드 레이어는 재처리임이 명시된 경우에만 같은 바탕 이름으로 찾는다.
fn is_superseded_result(layer: &Layer, source_job: &str, base_name: &str, replace_legacy: bool) -> bool {
    if !matches!(layer.content, LayerContent::Raster(_)) {
        return false;
    }
    if layer_source_job(layer).as_deref() == Some(source_job) {
        return !layer.name.ends_with(" copy") && !layer.name.rsplit_once(" copy ").is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()));
    }
    replace_legacy && layer.xmp.is_none() && base_result_name(&layer.name) == base_name
}

/// 원본과 결과의 픽셀 차이 -> 합성 알파. 안 바뀐 부분은 투명해져 원본
/// 해상도가 그대로 보이고, 바뀐 부분만 결과 레이어에 남는다.
fn diff_alpha(diff: f32) -> f32 {
    let (lo, hi) = (18.0 / 255.0, 48.0 / 255.0);
    let t = ((diff - lo) / (hi - lo)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn keep_changed_only(pixels: &mut [f32], doc: &Document, patch: Rect) {
    let (pw, ph) = (patch.width() as usize, patch.height() as usize);
    let mut y = 0;
    while y < ph {
        let rows = (ph - y).min(256);
        let band = Rect { x0: patch.x0, y0: patch.y0 + y as i32, x1: patch.x1, y1: patch.y0 + (y + rows) as i32 };
        let image = photocraft_compose::render(doc, band);
        if image.px.len() != pw * rows {
            return;
        }
        for row in 0..rows {
            for x in 0..pw {
                let original = image.px[row * pw + x];
                let i = ((y + row) * pw + x) * 4;
                let mut diff = 0.0f32;
                for c in 0..3 {
                    // 맥락본과 같은 회색 합성 기준으로 비교한다.
                    let orig = original[c] * original[3] + 0.5 * (1.0 - original[3]);
                    diff = diff.max((pixels[i + c] - orig).abs());
                }
                pixels[i + 3] = diff_alpha(diff);
            }
        }
        y += rows;
    }
}

/// 개인화 파일 템플릿. 편집기가 없을 때만 만들고, 있으면 절대 덮지 않는다.
/// 머리말이 안전 규칙(개인화로 못 바꾸는 것)과 정리 안내를 들고 있어,
/// 어떤 에이전트가 읽어도 같은 규칙으로 동작한다.
fn personal_skill_template() -> String {
    let version = crate::build_info::CLICKCHAT_VERSION.unwrap_or("unknown");
    format!(
        "# PhotoJanMang personal agent skill\n\
         \n\
         Last checked against PhotoJanMang {version}. When the version changes,\n\
         your agent should compare this file against the base skill once.\n\
         \n\
         This file is yours. The editor created it once and never overwrites it;\n\
         updates replace the base skill, not this file. Your agent reads it on\n\
         every job (its path is in job.json as `personalSkillPath`).\n\
         \n\
         ## Safety rules personalization cannot change\n\
         \n\
         These come from the base skill and always win over anything written\n\
         below:\n\
         \n\
         - Pixels outside the mask stay exactly as the original; alpha outside\n\
           the selection is always 0.\n\
         - Reference roles stay distinct: the photo itself is image1, panel\n\
           references follow after it.\n\
         - Text is typeset exactly as the user wrote it, never reworded.\n\
         - Results go on a new layer; the original layer is never edited in\n\
           place, and Ctrl+Z always works.\n\
         - Never declare a job done without checking the result first.\n\
         \n\
         ## What personalization may decide\n\
         \n\
         Style and defaults below win over the base skill:\n\
         \n\
         - Favourite styles, colours and text styles; channel/project rules.\n\
         - Preferred default model, retry count, stricter checking criteria.\n\
         - Phrases you use often; character and outfit consistency notes.\n\
         - The language and shape of reports back to you.\n\
         \n\
         ## Keeping this file tidy\n\
         \n\
         This file grows as your agent learns your style, and your agent reads\n\
         it on every job. When it gets long (roughly 200 lines or more), ask\n\
         your agent to tidy it: merge duplicates and drop entries a newer\n\
         entry replaced. Tidying must never delete a rule marked [pinned],\n\
         kept exactly as written, or a decision you have not reversed. Before\n\
         tidying, the agent saves a dated backup copy next to this file and\n\
         shows you what it removed. Backups are not read on ordinary jobs;\n\
         only this file is.\n\
         \n\
         ## Your style and defaults\n\
         \n\
         <!-- Your agent appends dated entries here. Mark a rule [pinned] to\n\
              keep it through every tidy-up. -->\n"
    )
}

/// 개인화 파일 경로와 템플릿 보장. `%LOCALAPPDATA%\PhotoJanMang\` 아래가
/// 정본이고(웹뷰 데이터와 같은 자리), 없으면 템플릿을 만든다. 이미 있으면
/// 절대 덮지 않는다 (`create_new`). 경로를 못 정하면 None.
pub(crate) fn ensure_personal_skill() -> Option<std::path::PathBuf> {
    let path = if let Some(p) = std::env::var_os("PHOTOJANMANG_PERSONAL_SKILL_PATH").filter(|p| !p.is_empty()) {
        std::path::PathBuf::from(p)
    } else if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|p| !p.is_empty()) {
        std::path::PathBuf::from(local).join("PhotoJanMang").join("AGENT_SKILL_PERSONAL.md")
    } else if let Some(home) = std::env::var_os("HOME").filter(|p| !p.is_empty()) {
        std::path::PathBuf::from(home).join(".local").join("share").join("PhotoJanMang").join("AGENT_SKILL_PERSONAL.md")
    } else {
        return None;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // create_new: 있으면 실패하고 기존 내용을 그대로 둔다.
    if let Ok(mut file) = std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
        use std::io::Write as _;
        let _ = file.write_all(personal_skill_template().as_bytes());
    }
    Some(path)
}

/// 지목 체크: 선택 영역(없으면 전체 문서)을 에이전트 inbox에 남긴다.
/// 지시는 여기서 받지 않는다. 에이전트에게 채팅으로 넣는다.
pub(super) fn mark_for_agent(s: &mut Session, params: &Value) -> Result<Value> {
    available(s).map_err(EngineError::Other)?;
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let doc = &st.doc;
    let bounds = doc.selection.as_ref().map(|m| m.content_bounds().intersect(&doc.bounds())).filter(|b| !b.is_empty());
    let whole_document = bounds.is_none();
    let patch = bounds.unwrap_or_else(|| doc.bounds());
    let exchange = crate::ai_queue::exchange_dir().ok_or_else(|| bad(CMD, "Agent exchange folder is unavailable"))?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let now_ms = now.as_millis() as u64;
    // 더블클릭 중복 방지: 같은 문서·같은 영역 지목이 방금 만들어졌으면
    // 새 지목을 쌓지 않고 기존 것을 돌려준다. 지시 짝짓기가 밀리지 않게.
    if let Ok(entries) = std::fs::read_dir(exchange.join("inbox")) {
        for entry in entries.flatten() {
            let Ok(text) = std::fs::read_to_string(entry.path().join("job.json")) else { continue };
            let Ok(job) = serde_json::from_str::<Value>(&text) else { continue };
            let same = job["kind"].as_str() == params["kind"].as_str()
                && job["documentId"].as_u64() == Some(doc.id.0)
                && job["bounds"].as_array().is_some_and(|a| {
                    a.len() == 4
                        && a[0].as_i64() == Some(i64::from(patch.x0))
                        && a[1].as_i64() == Some(i64::from(patch.y0))
                        && a[2].as_i64() == Some(i64::from(patch.x1))
                        && a[3].as_i64() == Some(i64::from(patch.y1))
                })
                && matches!(job["state"].as_str(), Some("marked" | "working"))
                && now_ms.saturating_sub(job["createdAtMs"].as_u64().unwrap_or(0)) < 2000;
            if same {
                let id = job["id"].as_str().unwrap_or_default().to_owned();
                return Ok(json!({"jobId": id, "state": job["state"], "wholeDocument": whole_document,
                                 "duplicate": true, "path": entry.path().to_string_lossy()}));
            }
        }
    }
    // 참조이미지 1개: base64(referencePng) 또는 파일 경로(referencePath).
    // 스크립트가 picture 2(images.image2)로 연결한다.
    let reference: Option<Vec<u8>> = match params["referencePng"].as_str().filter(|v| !v.is_empty()) {
        Some(value) if value.len() <= 12 * 1024 * 1024 => {
            Some(base64::engine::general_purpose::STANDARD.decode(value).map_err(|_| bad(CMD, "Invalid reference image"))?)
        }
        Some(_) => return Err(bad(CMD, "Reference image is too large")),
        None => match params["referencePath"].as_str().filter(|v| !v.is_empty()) {
            Some(path) => Some(std::fs::read(path).map_err(|e| bad(CMD, format!("Could not read reference image: {e}")))?),
            None => None,
        },
    };
    if let Some(bytes) = &reference
        && !bytes.starts_with(b"\x89PNG\r\n\x1a\n")
    {
        return Err(bad(CMD, "Reference image must be a PNG"));
    }
    let (input_png, mask_png, width, height, content_width, content_height) = render_context(doc, whole_document)?;
    let id = format!("mark-{}-{}", now.as_millis(), std::process::id());
    let dir = exchange.join("inbox").join(&id);
    std::fs::create_dir_all(&dir).map_err(|e| bad(CMD, format!("Could not create mark folder: {e}")))?;
    std::fs::write(dir.join("input.png"), &input_png).map_err(|e| bad(CMD, e.to_string()))?;
    std::fs::write(dir.join("mask.png"), &mask_png).map_err(|e| bad(CMD, e.to_string()))?;
    if let Some(bytes) = &reference {
        std::fs::write(dir.join("reference.png"), bytes).map_err(|e| bad(CMD, e.to_string()))?;
    }
    let mut job = json!({
        "id": id,
        "state": "marked",
        "documentName": doc.name,
        "documentPath": st.path,
        "documentId": doc.id.0,
        "bounds": [patch.x0, patch.y0, patch.x1, patch.y1],
        "documentBounds": [doc.bounds().x0, doc.bounds().y0, doc.bounds().x1, doc.bounds().y1],
        "wholeDocument": whole_document,
        "blankCanvas": whole_document && is_blank_canvas(doc),
        "referenceFile": if reference.is_some() { json!("reference.png") } else { Value::Null },
        // 에이전트 이름은 본문 필드로 (한국어 이름은 HTTP 헤더에 못 넣는다).
        "agentName": params["agentName"].as_str().unwrap_or("일먕이"),
        "agent_name": params["agentName"].as_str().unwrap_or("일먕이"),
        "panelLanguage": params["panelLanguage"].as_str().unwrap_or("ko"),
        "panel_language": params["panelLanguage"].as_str().unwrap_or("ko"),
        "contextWidth": width,
        "contextHeight": height,
        "contextContentWidth": content_width,
        "contextContentHeight": content_height,
        "createdAtMs": now_ms,
        // 개인화 파일 경로: 에이전트가 추측 없이 읽는다. 없으면 편집기가
        // 템플릿을 만들어 두고, 있으면 절대 덮지 않는다.
        "personalSkillPath": ensure_personal_skill().map(|p| p.to_string_lossy().into_owned()),
        // 이미지 생성 백엔드: comfyui(기본) | agent(Agent image).
        // agent면 에이전트가 자기 이미지 도구로 만들고, ComfyUI 스크립트는
        // 이 작업을 로컬 모델로 처리하면 안 된다.
        "imageBackend": params["imageBackend"].as_str().filter(|b| matches!(*b, "comfyui" | "agent")).unwrap_or("comfyui"),
    });
    if let Some(kind) = params["kind"].as_str().filter(|k| !k.is_empty()) {
        job["kind"] = json!(kind);
    }
    // 캐릭터시트 지목: 선택 영역이 있으면 그 영역이 인물 입력이고
    // (inputScope=selection, 스크립트가 input.png에서 잘라 쓴다),
    // 없으면 문서 전체가 인물 입력이다. input.png 자체는 기존 Mark와
    // 같은 전체 맥락본이다.
    if params["kind"].as_str() == Some("character_sheet") {
        let sheet = &params["characterSheet"];
        let size = sheet["size"].as_u64().filter(|n| matches!(n, 4 | 8 | 16)).unwrap_or(16);
        let body = sheet["body"].as_str().filter(|b| matches!(*b, "short" | "regular" | "tall")).unwrap_or("regular");
        let close_ups = sheet["closeUps"].as_bool() == Some(true);
        job["characterSheet"] = json!({
            "size": size,
            "body": body,
            "headToToe": sheet["headToToe"].as_bool() == Some(true),
            "closeUps": close_ups,
            // 표정은 클로즈업 행에서만 의미가 있다. Close-ups를 끈 뒤
            // Expressions 체크만 남아 job에 실리는 일을 막는다.
            "expressions": close_ups && sheet["expressions"].as_bool() == Some(true),
            "inputScope": if whole_document { "wholeDocument" } else { "selection" },
        });
    }
    // 회전·확장 아웃페인팅 지목: 모드·회전각·패딩을 그대로 넘긴다.
    if let Some(mode) = params["mode"].as_str().filter(|m| !m.is_empty()) {
        job["mode"] = json!(mode);
    }
    if let Some(degrees) = params["rotateDegrees"].as_f64() {
        job["rotateDegrees"] = json!(degrees);
    }
    let pad_value = |key: &str| params["pad"][key].as_i64().or_else(|| params[&format!("pad{}", key[..1].to_uppercase() + &key[1..])].as_i64());
    if ["left", "top", "right", "bottom"].iter().any(|k| pad_value(k).is_some()) {
        job["pad"] = json!({
            "left": pad_value("left").unwrap_or(0).max(0),
            "top": pad_value("top").unwrap_or(0).max(0),
            "right": pad_value("right").unwrap_or(0).max(0),
            "bottom": pad_value("bottom").unwrap_or(0).max(0),
        });
        if job["mode"].is_null() {
            job["mode"] = json!("outpaint");
        }
    }
    std::fs::write(dir.join("job.json"), serde_json::to_string_pretty(&job).unwrap_or_default()).map_err(|e| bad(CMD, e.to_string()))?;
    Ok(json!({"jobId": id, "state": "marked", "wholeDocument": whole_document,
              "referenceFile": job["referenceFile"], "path": dir.to_string_lossy()}))
}

fn decode_png(bytes: &[u8]) -> Result<(usize, usize, Vec<[f32; 3]>)> {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().map_err(network_error)?;
    let info = reader.info();
    if info.bit_depth != png::BitDepth::Eight || !matches!(info.color_type, png::ColorType::Rgb | png::ColorType::Rgba) {
        return Err(bad(CMD, "Result image must be an 8-bit RGB/RGBA PNG"));
    }
    let (w, h) = (info.width as usize, info.height as usize);
    let mut raw = vec![0; reader.output_buffer_size().ok_or_else(|| bad(CMD, "Invalid result buffer size"))?];
    let frame = reader.next_frame(&mut raw).map_err(network_error)?;
    let stride = frame.color_type.samples();
    let pixels = raw.chunks_exact(stride).map(|p| [f32::from(p[0]) / 255.0, f32::from(p[1]) / 255.0, f32::from(p[2]) / 255.0]).collect();
    Ok((w, h, pixels))
}

fn meta_rect(meta: &Value, key: &str) -> Option<Rect> {
    let a = meta[key].as_array()?;
    Some(Rect { x0: a.first()?.as_i64()? as i32, y0: a.get(1)?.as_i64()? as i32, x1: a.get(2)?.as_i64()? as i32, y1: a.get(3)?.as_i64()? as i32 })
}

/// 선택 지목 결과인가. 옛 스크립트는 선택이 있어도 wholeDocument를
/// true로 강제해 선택 밖 얼굴이 차이 알파 반투명으로 겹쳤다. bounds가
/// 문서보다 작으면 플래그와 무관하게 선택 결과로 본다.
fn is_selection_result(mode: &str, bounds: Option<Rect>, doc_rect: Rect) -> bool {
    matches!(mode, "edit" | "speech" | "text" | "")
        && bounds.is_some_and(|b| {
            let inside = b.intersect(&doc_rect);
            !inside.is_empty() && inside != doc_rect
        })
}

/// 결과 가져오기는 활성 문서 기준이 아니다. 캐릭터시트는 새 문서로
/// 열리고, 일반 결과는 원본 문서 탭이 열려 있으면 그 탭에 들어간다.
/// 사용자가 다음 파일로 넘어가 있어도 결과가 도착해야 한다.
pub(super) fn import_available(_s: &Session) -> std::result::Result<(), String> {
    Ok(())
}

/// 결과 가져오기: 에이전트가 output에 넣은 결과를 선택 안쪽만 새 레이어로
/// 합성한다. 마스크 밖 픽셀은 원본 그대로다 (경계 부드럽게 기본 0).
pub(super) fn import_agent_result(s: &mut Session, _params: &Value) -> Result<Value> {
    let exchange = crate::ai_queue::exchange_dir().ok_or_else(|| bad(CMD, "Agent exchange folder is unavailable"))?;
    let previous_active = s.active_index();
    // 결과는 만든 순서대로 가져온다 (재시도 후보 폴더명 정렬에 기대지 않는다).
    let mut candidates: Vec<(u64, String, std::path::PathBuf, Value)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(exchange.join("output")) {
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.join("result.png").is_file() {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(dir.join("result.json")) else { continue };
            let Ok(meta) = serde_json::from_str::<Value>(&text) else { continue };
            if meta["state"].as_str() == Some("imported") {
                continue;
            }
            // 아직 처리 중이거나 실패한 후보는 가져오지 않는다.
            if let Ok(status_text) = std::fs::read_to_string(dir.join("status.json"))
                && let Ok(status) = serde_json::from_str::<Value>(&status_text)
                && matches!(status["state"].as_str(), Some("queued" | "working" | "failed"))
            {
                continue;
            }
            let id = meta["id"].as_str().map(str::to_owned).unwrap_or_else(|| dir.file_name().unwrap_or_default().to_string_lossy().into_owned());
            let created = meta["createdAtMs"].as_u64().unwrap_or_else(|| {
                std::fs::metadata(dir.join("result.json"))
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0)
            });
            candidates.push((created, id, dir, meta));
        }
    }
    candidates.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    for (_, id, dir, meta) in candidates {
        let whole_document = meta["wholeDocument"].as_bool() == Some(true);
        let mode = meta["mode"].as_str().unwrap_or("").to_owned();
        let mode = mode.as_str();
        let is_sheet = meta["kind"].as_str() == Some("character_sheet") || mode == "character_sheet";
        // 일반 결과의 대상 문서: documentId 우선, 없으면 문서명+경로.
        // 대상 탭이 닫혀 있으면 가져오지 않고 done으로 남긴다 (엉뚱한
        // 문서에 얹지 않는다). 캐릭터시트는 새 문서라 대상이 필요 없다.
        let target_index = if is_sheet {
            None
        } else {
            let by_id = meta["documentId"].as_u64().and_then(|doc_id| s.documents().iter().position(|st| st.doc.id.0 == doc_id));
            let by_name = meta["documentName"].as_str().filter(|n| !n.is_empty()).and_then(|name| {
                let path = meta["documentPath"].as_str().filter(|p| !p.is_empty());
                s.documents().iter().position(|st| st.doc.name == name && path.is_none_or(|p| st.path.as_deref() == Some(p)))
            });
            match by_id.or(by_name) {
                Some(index) => Some(index),
                None => continue,
            }
        };
        if let Some(index) = target_index {
            s.set_active(index);
        }
        let bounds = meta_rect(&meta, "bounds");
        // 텍스트 위치 영역: 편집 영역과 따로 지정됐으면 합성 패치는
        // 둘의 합집합이다. 안 그러면 선택 밖 빈 배경에 그려진 글자가
        // 합성에서 잘린다.
        let text_bounds = meta_rect(&meta, "textBounds").map(|b| b.intersect(&s.active().map(|st| st.doc.bounds()).unwrap_or(b))).filter(|b| !b.is_empty());
        let result_bounds = meta_rect(&meta, "resultBounds").or_else(|| meta_rect(&meta, "contextBounds"));
        let result_bytes = std::fs::read(dir.join("result.png")).map_err(|e| bad(CMD, e.to_string()))?;
        let (out_w, out_h, rgb) = decode_png(&result_bytes)?;
        // 캐릭터시트는 원본 문서와 크기가 다르다. 레이어로 억지로 얹으면
        // 잘리거나 축소돼 망가지므로, 결과 크기 그대로 새 문서로 연다.
        if meta["kind"].as_str() == Some("character_sheet") || mode == "character_sheet" {
            let source_job = meta["sourceJobId"].as_str().unwrap_or(&id).to_owned();
            let doc_name = {
                let base = meta["documentName"].as_str().filter(|n| !n.is_empty()).unwrap_or("Character");
                let stem = base.rsplit_once('.').map(|(stem, _)| stem).filter(|stem| !stem.is_empty()).unwrap_or(base);
                format!("{stem} character sheet")
            };
            let mut doc = Document::new(
                &doc_name,
                photocraft_geom::Size::new(out_w as u32, out_h as u32),
                photocraft_color::ColorMode::Rgb,
                photocraft_color::SampleType::U8,
            );
            let mut pixels = vec![0.0f32; out_w * out_h * 4];
            for (i, px) in rgb.iter().enumerate() {
                pixels[i * 4] = px[0];
                pixels[i * 4 + 1] = px[1];
                pixels[i * 4 + 2] = px[2];
                pixels[i * 4 + 3] = 1.0;
            }
            let mut layer = Layer::raster("Character sheet", PixelFormat::RGBA8);
            layer.xmp = Some(result_layer_xmp(&source_job));
            let surface = layer.surface_mut().ok_or_else(|| bad(CMD, "Could not create the character sheet layer"))?;
            surface.write_region(Rect { x0: 0, y0: 0, x1: out_w as i32, y1: out_h as i32 }, &pixels);
            surface.prune();
            doc.insert_above(None, layer);
            let index = s.add_document(doc, None);
            // 원본 탭을 보고 있었으면 새 시트로 넘어가고, 다른 파일
            // 작업 중이었으면 그 탭으로 돌아간다 (시트 탭은 열려 있다).
            let source_active = previous_active.is_some_and(|prev| {
                s.documents().get(prev).is_some_and(|st| {
                    meta["documentId"].as_u64().is_some_and(|doc_id| st.doc.id.0 == doc_id)
                        || meta["documentName"].as_str().is_some_and(|name| st.doc.name == name)
                })
            });
            if !source_active
                && let Some(prev) = previous_active
            {
                s.set_active(prev);
            }
            let mut meta = meta;
            meta["state"] = json!("imported");
            let _ = std::fs::write(dir.join("result.json"), serde_json::to_string_pretty(&meta).unwrap_or_default());
            let inbox_job = exchange.join("inbox").join(&source_job).join("job.json");
            if let Ok(text) = std::fs::read_to_string(&inbox_job)
                && let Ok(mut job) = serde_json::from_str::<Value>(&text)
                && job["outputId"].as_str().is_none_or(|output| output == id)
            {
                job["state"] = json!("imported");
                let _ = std::fs::write(&inbox_job, serde_json::to_string_pretty(&job).unwrap_or_default());
            }
            return Ok(json!({"imported": 1, "jobId": id, "sourceJobId": source_job,
                             "kind": "character_sheet", "openedDocument": index,
                             "documentName": doc_name,
                             "width": out_w, "height": out_h,
                             "seed": meta["seed"], "attempt": meta["attempt"]}));
        }
        let doc = s.active().ok_or(EngineError::NoDocument)?.doc.clone();
        let doc_rect = doc.bounds();
        let selection_result = is_selection_result(mode, bounds, doc_rect);
        // 아웃페인팅 결과는 넓어진 캔버스 전체가 결과라 bounds가 문서를
        // 넘어설 수 있다. 선택 결과는 선택 bounds 안쪽만 패치로 잡아
        // 선택 밖 픽셀이 레이어에 아예 들어가지 않는다.
        let patch = if mode == "outpaint" {
            bounds.unwrap_or(doc_rect)
        } else if selection_result {
            let edit_patch = bounds.unwrap_or(doc_rect).intersect(&doc_rect);
            match text_bounds {
                Some(text) => Rect {
                    x0: edit_patch.x0.min(text.x0),
                    y0: edit_patch.y0.min(text.y0),
                    x1: edit_patch.x1.max(text.x1),
                    y1: edit_patch.y1.max(text.y1),
                },
                None => edit_patch,
            }
        } else if whole_document {
            doc_rect
        } else {
            bounds.unwrap_or(doc_rect).intersect(&doc_rect)
        };
        if patch.is_empty() {
            if let Some(prev) = previous_active {
                s.set_active(prev);
            }
            continue;
        }
        let source_job = meta["sourceJobId"].as_str().unwrap_or(&id).to_owned();
        // 알파: 전체 문서 편집은 바뀐 부분만(원본 해상도 유지), 선택 영역
        // 결과는 지목 당시 마스크 그대로, 생성·아웃페인팅은 전체를 쓴다.
        // 선택 결과는 마스크 알파만 쓴다. 차이 알파(keep_changed_only)를
        // 겹치면 선택 안쪽도 반투명해지고, 선택 밖은 패치가 없어 투명하다.
        let alpha = if !selection_result && (whole_document || mode == "outpaint") {
            vec![1.0; patch.width() as usize * patch.height() as usize]
        } else if let Ok(mask_bytes) = std::fs::read(exchange.join("inbox").join(&source_job).join("mask.png"))
            && let Ok((mw, mh, mask)) = decode_png(&mask_bytes)
        {
            let (pw, ph) = (patch.width() as usize, patch.height() as usize);
            let mut alpha = vec![0.0; pw * ph];
            for y in 0..ph {
                for x in 0..pw {
                    let doc_x = patch.x0 + x as i32;
                    let doc_y = patch.y0 + y as i32;
                    let mx = (((doc_x - doc_rect.x0) as f64 + 0.5) * mw as f64 / doc_rect.width() as f64).clamp(0.0, (mw - 1) as f64) as usize;
                    let my = (((doc_y - doc_rect.y0) as f64 + 0.5) * mh as f64 / doc_rect.height() as f64).clamp(0.0, (mh - 1) as f64) as usize;
                    alpha[y * pw + x] = mask[my * mw + mx][0];
                }
            }
            alpha
        } else {
            vec![1.0; patch.width() as usize * patch.height() as usize]
        };
        let mut alpha = alpha;
        if selection_result && let Some(text) = text_bounds {
            let pw = patch.width() as usize;
            for y in 0..patch.height() as usize {
                for x in 0..pw {
                    let (doc_x, doc_y) = (patch.x0 + x as i32, patch.y0 + y as i32);
                    if doc_x >= text.x0 && doc_x < text.x1 && doc_y >= text.y0 && doc_y < text.y1 {
                        alpha[y * pw + x] = 1.0;
                    }
                }
            }
        }
        let planes: [Vec<f32>; 3] = [rgb.iter().map(|p| p[0]).collect(), rgb.iter().map(|p| p[1]).collect(), rgb.iter().map(|p| p[2]).collect()];
        // 결과 이미지는 맥락 크롭(contextBounds)에 대응한다. 옛 결과는
        // 문서 전체에 대응하므로 resultBounds가 없으면 문서로 본다.
        let src_rect = if mode == "outpaint" { patch } else { result_bounds.unwrap_or(doc_rect) };
        let mut pixels = composite_patch_in(&planes, out_w, out_w, out_h, src_rect, patch, &alpha);
        let layer_name = result_layer_name(&meta);
        let base_name = base_result_name(&layer_name).to_owned();
        // 재처리(시도 2회 이상 또는 명시 표시)면 표시 없는 옛 중간
        // 레이어도 같은 바탕 이름으로 정리한다.
        let replace_legacy = meta["replacePrevious"].as_bool() == Some(true) || meta["attempt"].as_u64().is_some_and(|a| a > 1);
        let superseded: Vec<_> = doc
            .walk()
            .into_iter()
            .filter(|(_, _, layer)| is_superseded_result(layer, &source_job, &base_name, replace_legacy))
            .map(|(_, _, layer)| layer.id)
            .collect();
        if whole_document && !selection_result && mode != "outpaint" && meta["blankCanvas"].as_bool() != Some(true) {
            // 교체될 중간 레이어를 뺀 문서와 비교해야 한다. 중간 레이어가
            // 있는 문서와 비교하면 새 결과에서 중간과 같은 부분(의상 등)이
            // 투명해지고, 중간을 걷어낸 뒤 원본이 드러난다.
            let mut base_doc = (*doc).clone();
            for old_id in &superseded {
                base_doc.remove(*old_id);
            }
            keep_changed_only(&mut pixels, &base_doc, patch);
        }
        let edit_label = layer_name.clone();
        let outcome = s.edit(&edit_label, |doc, active| {
            // 같은 지목의 이전 결과 레이어를 먼저 걷어낸다. 새 레이어와
            // 한 번의 실행 취소 단위로 묶이므로 Ctrl+Z면 이전 상태로 돌아간다.
            let replaced = superseded.len();
            for old_id in &superseded {
                doc.remove(*old_id);
            }
            // 이름이 비어 있으면 지시 이름 그대로 쓴다 ("… 1"이 쌓이지 않게).
            let name_taken = doc.walk().into_iter().any(|(_, _, layer)| layer.name == layer_name);
            let mut layer = Layer::raster(if name_taken { doc.next_layer_name(&layer_name) } else { layer_name.clone() }, PixelFormat::RGBA8);
            layer.xmp = Some(result_layer_xmp(&source_job));
            let surface = layer.surface_mut().ok_or_else(|| bad(CMD, "Could not create the result layer"))?;
            surface.write_region(patch, &pixels);
            surface.prune();
            let layer_id = doc.insert_above(None, layer);
            *active = Some(layer_id);
            // 수정이 적용되면 선택 영역은 자동으로 해제한다.
            doc.selection = None;
            // 오른쪽·아래로 넓어진 아웃페인팅은 캔버스도 그만큼 넓힌다.
            // 왼쪽·위 확장은 레이어가 음수 좌표에 남는다 (기존 레이어를
            // 전부 미는 것은 캔버스 크기 명령의 몫이라 여기서 하지 않는다).
            if patch.x0 >= 0 && patch.y0 >= 0 {
                let (w, h) = (doc.size.width.max(patch.x1.max(0) as u32), doc.size.height.max(patch.y1.max(0) as u32));
                doc.size = photocraft_geom::Size::new(w, h);
            }
            Ok((layer_id, replaced))
        })?;
        // 같은 결과를 두 번 가져오지 않게 표시한다.
        let mut meta = meta;
        meta["state"] = json!("imported");
        let _ = std::fs::write(dir.join("result.json"), serde_json::to_string_pretty(&meta).unwrap_or_default());
        let inbox_job = exchange.join("inbox").join(&source_job).join("job.json");
        if let Ok(text) = std::fs::read_to_string(&inbox_job)
            && let Ok(mut job) = serde_json::from_str::<Value>(&text)
            && job["outputId"].as_str().is_none_or(|output| output == id)
        {
            job["state"] = json!("imported");
            let _ = std::fs::write(&inbox_job, serde_json::to_string_pretty(&job).unwrap_or_default());
        }
        let target_name = s.active().map(|st| st.doc.name.clone()).unwrap_or_default();
        if let Some(prev) = previous_active
            && Some(prev) != target_index
        {
            s.set_active(prev);
        }
        return Ok(json!({"imported": 1, "jobId": id, "sourceJobId": source_job,
                         "documentName": target_name,
                         "layer": outcome.0.0, "replacedLayers": outcome.1,
                         "layerName": result_layer_name(&meta),
                         "seed": meta["seed"], "attempt": meta["attempt"]}));
    }
    Err(EngineError::Other("가져올 뮤즈 결과가 없어요. 지목 체크 후 뮤즈에게 지시를 넣어 주세요.".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_keeps_the_whole_photo_and_scales_large_ones() {
        assert_eq!(context_size(800, 600, 2048.0), (800, 600, 800, 608, 1.0));
        let (sw, sh, width, height, scale) = context_size(6000, 4000, 2048.0);
        assert_eq!((sw, sh), (2048, 1365));
        assert!(width >= sw && height >= sh && width % 32 == 0 && height % 32 == 0);
        assert!((scale - 2048.0 / 6000.0).abs() < 0.001);
    }

    #[test]
    fn blank_canvas_generates_but_a_photo_edits() {
        use photocraft_color::{ColorMode, SampleType};
        use photocraft_geom::Size;
        // 빈 문서(레이어 없음)와 흰 배경만 있는 문서는 생성 경로다.
        let mut doc = Document::new("blank", Size::new(64, 64), ColorMode::Rgb, SampleType::U8);
        assert!(is_blank_canvas(&doc));
        let mut layer = Layer::raster("Background", PixelFormat::RGBA8);
        layer.surface_mut().unwrap().write_region(doc.bounds(), &vec![1.0; 64 * 64 * 4]);
        doc.insert_above(None, layer);
        assert!(is_blank_canvas(&doc), "흰 배경만 있으면 빈 캔버스");
        // 사진처럼 색이 섞이면 전체 문서 지시도 편집 경로로 가야 한다.
        let mut layer = Layer::raster("Photo", PixelFormat::RGBA8);
        let mut px = vec![0.0; 64 * 64 * 4];
        for (i, p) in px.chunks_exact_mut(4).enumerate() {
            p[0] = (i % 64) as f32 / 63.0;
            p[3] = 1.0;
        }
        layer.surface_mut().unwrap().write_region(doc.bounds(), &px);
        doc.insert_above(None, layer);
        assert!(!is_blank_canvas(&doc), "사진이 있으면 편집 경로");
    }

    #[test]
    fn context_caps_large_photos_at_four_megapixels() {
        let (sw, sh, _, _, _) = context_size_mp(6000, 4000, 4_000_000.0);
        assert!(sw * sh <= 4_100_000, "{sw}x{sh} should stay near 4MP");
        assert!(sw > 2048, "large photos keep more than the old 2048 cap");
        assert_eq!(context_size_mp(800, 600, 4_000_000.0).0, 800);
    }

    #[test]
    fn result_layer_name_uses_the_instruction() {
        assert_eq!(result_layer_name(&json!({"layerName": "선글라스 씌워줘"})), "선글라스 씌워줘");
        assert_eq!(result_layer_name(&json!({"instruction": "배경  지워줘"})), "배경 지워줘");
        assert_eq!(result_layer_name(&json!({})), "뮤즈 결과");
        let long = result_layer_name(&json!({"instruction": "가".repeat(80)}));
        assert!(long.chars().count() <= 48 && long.ends_with('…'));
    }

    #[test]
    fn reprocessing_replaces_the_previous_result_layer() {
        let mut old = Layer::raster("의상 교체 1", PixelFormat::RGBA8);
        old.xmp = Some(result_layer_xmp("mark-1"));
        assert_eq!(layer_source_job(&old).as_deref(), Some("mark-1"));
        assert!(is_superseded_result(&old, "mark-1", "의상 교체", false));
        assert!(!is_superseded_result(&old, "mark-2", "의상 교체", false), "다른 지목 결과는 남는다");
        // 복사본은 사용자가 따로 둔 것이므로 교체 대상이 아니다.
        let mut copy = old.clone();
        copy.name = "의상 교체 1 copy".into();
        assert!(!is_superseded_result(&copy, "mark-1", "의상 교체", false));
        // 표시 없는 옛 빌드 레이어는 재처리일 때만 같은 바탕 이름으로 정리한다.
        let legacy = Layer::raster("의상 교체 (2) 1", PixelFormat::RGBA8);
        assert!(!is_superseded_result(&legacy, "mark-1", "의상 교체", false));
        assert!(is_superseded_result(&legacy, "mark-1", "의상 교체", true));
        let legacy_final = Layer::raster("의상 교체 (최종) 1", PixelFormat::RGBA8);
        assert!(is_superseded_result(&legacy_final, "mark-1", "의상 교체", true));
        let other = Layer::raster("선글라스 1", PixelFormat::RGBA8);
        assert!(!is_superseded_result(&other, "mark-1", "의상 교체", true));
    }

    #[test]
    fn diff_alpha_keeps_only_changed_pixels() {
        assert_eq!(diff_alpha(0.0), 0.0);
        assert_eq!(diff_alpha(10.0 / 255.0), 0.0);
        assert_eq!(diff_alpha(1.0), 1.0);
        let mid = diff_alpha(33.0 / 255.0);
        assert!(mid > 0.2 && mid < 0.8);
    }

    #[test]
    fn selection_bounds_win_over_a_forced_whole_document_flag() {
        let doc_rect = Rect { x0: 0, y0: 0, x1: 2048, y1: 2048 };
        let coat = Rect { x0: 281, y0: 611, x1: 1713, y1: 2048 };
        assert!(is_selection_result("edit", Some(coat), doc_rect));
        assert!(is_selection_result("speech", Some(coat), doc_rect));
        assert!(is_selection_result("text", Some(coat), doc_rect));
        assert!(!is_selection_result("edit", Some(doc_rect), doc_rect));
        assert!(!is_selection_result("outpaint", Some(coat), doc_rect));
        assert!(!is_selection_result("edit", None, doc_rect));
    }

    #[test]
    fn patch_changes_only_inside_the_selection() {
        let doc_rect = Rect { x0: 0, y0: 0, x1: 4, y1: 4 };
        let patch = Rect { x0: 1, y0: 1, x1: 3, y1: 3 };
        let planes = [vec![1.0; 16], vec![0.0; 16], vec![0.0; 16]];
        let alpha = vec![1.0, 0.0, 0.5, 0.0];
        let pixels = composite_patch(&planes, 4, 4, 4, doc_rect, patch, &alpha);
        assert_eq!(&pixels[0..4], &[1.0, 0.0, 0.0, 1.0]);
        assert_eq!(&pixels[4..8], &[0.0, 0.0, 0.0, 0.0]);
        assert_eq!(&pixels[8..12], &[1.0, 0.0, 0.0, 0.5]);
    }
}
