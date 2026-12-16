use super::{Document, EngineError, Layer, PixelFormat, Rect, Result, Session, Surface, Value, bad, json};
use base64::Engine as _;
use photocraft_algo::matting::gaussian_blur;
use std::time::{Duration, Instant};

mod expand;
mod qwen;
mod klein;
pub(super) use expand::{available as expand_available, expand};
mod subject;
pub use qwen::{AiFillModels, ai_fill_models};
pub(super) use subject::{available as subject_available, remove_background, select_subject};

const CMD: &str = "edit.aiFill";
const REMOVE_PROMPT: &str = "Erase the highlighted object completely, including its outline and shadow. Continue the existing surface, lines, texture and lighting from just outside the selection. Leave the area empty of objects or decoration. Do not replace it with another object.";
fn server() -> &'static str {
    static SERVER: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SERVER.get_or_init(|| {
        let port = std::env::var("MUSE_BRIDGE_PORT").or_else(|_| std::env::var("PHOTOCRAFT_COMFY_PORT")).ok()
            .and_then(|port| port.parse::<u16>().ok()).filter(|port| *port > 0).unwrap_or(8188);
        format!("http://127.0.0.1:{port}")
    })
}

fn max_input_side(params: &Value, bridge: bool) -> f32 {
    // 브리지(Muse)는 전체 사진을 맥락으로 보고 편집하므로 더 큰 입력이
    // 품질에 직결된다. 큰 사진은 이 긴 변까지 축소해 보내고, 좌표 매핑은
    // 작업 메타데이터(context)로 함께 전달한다 (크롭으로 되돌아가지 않는다).
    if bridge {
        return match params["quality"].as_str() {
            Some("fast") => 1024.0,
            _ => 2048.0,
        };
    }
    match params["quality"].as_str() {
        Some("fast") => 640.0,
        Some("detail") => 768.0,
        _ if std::env::var_os("PHOTOCRAFT_COMFY_FAST").is_some() => 640.0,
        _ => 768.0,
    }
}

pub(super) fn available(s: &Session) -> std::result::Result<(), String> {
    let doc = &s.active().ok_or("Open a document first")?.doc;
    if doc.pixel_format().mode != PixelFormat::RGBA8.mode || doc.depth != PixelFormat::RGBA8.sample {
        return Err("AI Fill currently requires an 8-bit RGB document".into());
    }
    if doc.selection.as_ref().is_none_or(|mask| mask.content_bounds().intersect(&doc.bounds()).is_empty()) {
        return Err("Select the area to fill first".into());
    }
    Ok(())
}

pub(super) fn fill(s: &mut Session, params: &Value) -> Result<Value> {
    // 선택 없이 전체 문서를 대상으로 할 수도 있다 (wholeDocument).
    let whole_document = params["wholeDocument"].as_bool() == Some(true);
    if !whole_document {
        available(s).map_err(EngineError::Other)?;
    } else {
        let doc = &s.active().ok_or(EngineError::NoDocument)?.doc;
        if doc.pixel_format().mode != PixelFormat::RGBA8.mode || doc.depth != PixelFormat::RGBA8.sample {
            return Err(EngineError::Other("AI Fill currently requires an 8-bit RGB document".into()));
        }
    }
    let model = qwen::Model::from_params(params)?;
    let klein_model = qwen::is_klein(&model.unet);
    let clean_reference = model.bridge || qwen::is_21(&model.unet) || klein_model;
    let prompt = params["prompt"]
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("Seamless continuation of the surrounding background, matching lighting and texture")
        .to_owned();
    let prompt = if prompt.eq_ignore_ascii_case("remove") {
        if clean_reference {
            "Remove the main object in the center of the image, including its shadow. Reconstruct the background behind it and preserve the surrounding scene.".to_owned()
        } else {
            REMOVE_PROMPT.to_owned()
        }
    } else {
        prompt
    };
    if !model.bridge && !qwen::is_21(&model.unet) && params["referencePng"].as_str().is_some_and(|value| !value.is_empty()) {
        return Err(bad(CMD, "Reference images are only available for Qwen Image 2.1"));
    }
    let reference = match params["referencePng"].as_str().filter(|value| !value.is_empty()) {
        Some(value) if value.len() <= 12 * 1024 * 1024 => {
            let bytes = base64::engine::general_purpose::STANDARD.decode(value)
                .map_err(|_| bad(CMD, "Invalid reference image"))?;
            if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                return Err(bad(CMD, "Reference image must be a PNG"));
            }
            Some(bytes)
        }
        Some(_) => return Err(bad(CMD, "Reference image is too large")),
        None if prompt.contains("@image1") => return Err(bad(CMD, "Add a reference image to use @image1")),
        None => None,
    };
    // 작업 큐 목록에 지시 내용이 보이도록 라벨에 지시를 담는다.
    let label = {
        let excerpt: String = prompt.chars().take(40).collect();
        if prompt.chars().count() > 40 { format!("AI 지시: {excerpt}…") } else { format!("AI 지시: {excerpt}") }
    };
    let softness = params["softness"].as_f64().unwrap_or(0.0);
    if !(0.0..=24.0).contains(&softness) {
        return Err(bad(CMD, "Result blur must be between 0 and 24 pixels"));
    }
    let max_side = max_input_side(params, model.bridge);
    let doc = s.active().ok_or(EngineError::NoDocument)?.doc.clone();
    let doc = if whole_document && doc.selection.as_ref().is_none_or(|mask| mask.content_bounds().intersect(&doc.bounds()).is_empty()) {
        let mut owned = (*doc).clone();
        owned.selection = Some(Surface::with_default(PixelFormat::GRAY8, &[1.0]));
        std::sync::Arc::new(owned)
    } else { doc };
    let doc_id = doc.id;
    let apply_label = label.clone();
    // 영속 작업 큐: 앱을 껐다 켜도 지시와 결과가 남도록 작업 폴더에 기록한다.
    // 기록 실패는 생성을 막지 않는다 (id가 None이면 그냥 진행).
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
            doc.selection
                .as_ref()
                .map(|mask| mask.content_bounds().intersect(&doc.bounds()))
                .filter(|b| !b.is_empty())
                .map(|b| [b.x0, b.y0, b.x1, b.y1])
        },
        reference_png: reference.clone(),
    });
    // 비동기 큐: 문서를 잠그지 않는다. 사용자는 완료를 기다리지 않고 다음 영역을
    // 선택해 또 지시할 수 있고, 결과는 캡처한 문서에 새 레이어로 얹힌다.
    crate::jobs::run(
        s,
        &label,
        false,
        move |ctx| {
            let selection = doc.selection.as_ref().ok_or_else(|| bad(CMD, "No selection"))?;
            let bounds = selection.content_bounds().intersect(&doc.bounds());
            // 브리지(에이전트) 경로는 ComfyUI 경로와 분리한다: 전체 사진을
            // 맥락으로 보내고, 결과는 선택 안쪽만 새 레이어로 얹는다.
            // ComfyUI 모델 경로는 기존 크롭+맥락 방식을 그대로 유지한다.
            if model.bridge {
                return bridge_fill(&doc, selection, bounds, whole_document, &prompt, reference.as_deref(), softness, max_side, ctx, work_persist_id.as_deref());
            }
            // Five percent on each edge adds about ten percent across the selection.
            let grow = (bounds.width().min(bounds.height()) as usize).div_ceil(20).max(1);
            let rect = {
                let context = (bounds.width().max(bounds.height()) as usize / 4).clamp(32, 128);
                bounds.inflate((grow + context) as i32).intersect(&doc.bounds())
            };
            let (w, h) = crate::content_sampling::window_size(rect)?;
            if w.saturating_mul(h) > 16_000_000 {
                return Err(bad(CMD, "Select a smaller region for AI Fill (up to 16 megapixels with context)."));
            }
            let scale = (max_side / w.max(h) as f32).min(1.0);
            let sw = ((w as f32 * scale).round() as usize).max(1);
            let sh = ((h as f32 * scale).round() as usize).max(1);
            let alignment = if clean_reference { 32 } else { 16 };
            let width = sw.max(64).next_multiple_of(alignment);
            let height = sh.max(64).next_multiple_of(alignment);
            let cover = crate::content_sampling::read_window_mask(selection, rect, &|| ctx.cancelled()).ok_or(EngineError::Cancelled)?;
            let (cover, alpha) = if klein_model {
                let radius = (grow * 2).clamp(8, 80).min((bounds.width().min(bounds.height()) as usize / 4).max(8));
                klein_feather_selection(&cover, w, h, radius)
            } else {
                feather_selection(&cover, w, h, grow)
            };
            let image = photocraft_compose::render(&doc, rect);
            if image.px.len() != w * h {
                return Err(bad(CMD, "Could not render the selected region"));
            }
            let (cw, ch) = (w, h);
            let mut mask = vec![false; sw * sh];
            for (i, coverage) in cover.iter().enumerate() {
                if !clean_reference && *coverage > 0.0 {
                    let x = (i % w) * sw / cw;
                    let y = (i / w) * sh / ch;
                    mask[y * sw + x] = true;
                }
            }
            let mut rgba = Vec::with_capacity(width * height * 4);
            for y in 0..height {
                ctx.check()?;
                let sy = y.min(sh - 1);
                let y0 = (sy * ch).div_ceil(sh);
                let y1 = (((sy + 1) * ch).div_ceil(sh)).max(y0 + 1);
                for x in 0..width {
                    let sx = x.min(sw - 1);
                    let x0 = (sx * cw).div_ceil(sw);
                    let x1 = (((sx + 1) * cw).div_ceil(sw)).max(x0 + 1);
                    let mut rgb = [0.0; 3];
                    for yy in y0..y1 {
                        for xx in x0..x1 {
                            let pixel = image.px[yy * cw + xx];
                            for c in 0..3 {
                                rgb[c] += pixel[c] * pixel[3] + 0.5 * (1.0 - pixel[3]);
                            }
                        }
                    }
                    let count = ((x1 - x0) * (y1 - y0)) as f32;
                    let marked = x < sw && y < sh && mask[y * sw + x];
                    let rgb = rgb.map(|v| (v / count).clamp(0.0, 1.0));
                    let tint = [1.0, 0.0, 1.0];
                    for (channel, value) in rgb.into_iter().enumerate() {
                        let value = if marked { 0.65 * value + 0.35 * tint[channel] } else { value };
                        rgba.push((255.0 * value).round() as u8);
                    }
                    rgba.push(255);
                }
            }
            ctx.progress(0.15, "Muse가 생성 중");
            let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_micros() as u64;
            let encoded = encode_rgba(width as u32, height as u32, &rgba)?;
            if let Some(persist_id) = &work_persist_id {
                crate::ai_queue::save_input_png(persist_id, &encoded);
            }
            let generated = if let Some(reference) = &reference {
                run_comfy(&encoded, seed, ctx, work_persist_id.as_deref(), false, |agent, image| {
                    let reference_name = upload_image(agent, reference, &format!("photocraft-reference-{seed}.png"), seed)?;
                    ctx.check()?;
                    let prompt = prompt.replace("@image1", "<image2>");
                    let mut graph = qwen::graph_21(agent, image, &model.unet, &prompt, seed)?;
                    graph["3"]["inputs"]["images.image_2"] = json!(["30",0]);
                    graph["30"] = json!({"class_type":"LoadImage","inputs":{"image":reference_name}});
                    Ok(graph)
                })?
            } else if klein_model {
                run_comfy(&encoded, seed, ctx, work_persist_id.as_deref(), false, |_, image| {
                    Ok(klein::graph(image, &model.unet, &prompt, seed, [width, height], None))
                })?
            } else {
                generate(&encoded, &model, &prompt, seed, ctx, work_persist_id.as_deref(), None)?
            };
            let decoder = png::Decoder::new(std::io::Cursor::new(generated));
            let mut reader = decoder.read_info().map_err(network_error)?;
            let info = reader.info();
            if info.width != width as u32
                || info.height != height as u32
                || info.bit_depth != png::BitDepth::Eight
                || !matches!(info.color_type, png::ColorType::Rgb | png::ColorType::Rgba)
            {
                return Err(bad(CMD, "ComfyUI returned an unexpected image size or format"));
            }
            let mut bytes = vec![0; reader.output_buffer_size().ok_or_else(|| bad(CMD, "Invalid result buffer size"))?];
            let frame = reader.next_frame(&mut bytes).map_err(network_error)?;
            let stride = frame.color_type.samples();
            let margin = gaussian_blur(&cover, w, h, 8.0);
            let sample = |source: &[f32], x: usize, y: usize| {
                let sx = (((x as f32 + 0.5) * sw as f32 / cw as f32) - 0.5).clamp(0.0, (sw - 1) as f32);
                let sy = (((y as f32 + 0.5) * sh as f32 / ch as f32) - 0.5).clamp(0.0, (sh - 1) as f32);
                let (x0, y0) = (sx as usize, sy as usize);
                let (x1, y1) = ((x0 + 1).min(sw - 1), (y0 + 1).min(sh - 1));
                let dx = sx - x0 as f32;
                let dy = sy - y0 as f32;
                let a = source[y0 * width + x0] * (1.0 - dx) + source[y0 * width + x1] * dx;
                let b = source[y1 * width + x0] * (1.0 - dx) + source[y1 * width + x1] * dx;
                a * (1.0 - dy) + b * dy
            };
            let mut pixels = vec![0.0; w * h * 4];
            for channel in 0..3 {
                ctx.check()?;
                let plane: Vec<f32> = bytes.chunks_exact(stride).map(|p| f32::from(p[channel]) / 255.0).collect();
                // Estimate VAE/generation color drift in the unselected boundary ring.
                let mut total = 0.0;
                let mut weight = 0.0;
                for (i, (coverage, near)) in cover.iter().zip(&margin).enumerate() {
                    let x = i % w;
                    let y = i / w;
                    let source = image.px[y * cw + x];
                    if *coverage == 0.0 && *near > 0.02 && source[3] > 0.95 {
                        total += *near * (source[channel] - sample(&plane, x, y));
                        weight += *near;
                    }
                }
                let correction = if weight >= 4.0 { (total / weight).clamp(-0.12, 0.12) } else { 0.0 };
                let blurred = gaussian_blur(&plane, width, height, softness as f32 * scale);
                for (i, pixel) in pixels.chunks_exact_mut(4).enumerate() {
                    if alpha[i] > 0.0 {
                        let x = i % w;
                        let y = i / w;
                        pixel[channel] = (sample(&blurred, x, y) + correction).clamp(0.0, 1.0);
                        pixel[3] = alpha[i];
                    }
                }
            }
            ctx.check()?;
            // 문서가 닫혀 레이어로 얹지 못해도 결과는 작업 폴더에 남는다.
            if let Some(persist_id) = &work_persist_id {
                let patch: Vec<u8> = pixels.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8).collect();
                if let Ok(png) = encode_rgba(w as u32, h as u32, &patch) {
                    crate::ai_queue::save_result_png(persist_id, &png, [rect.x0, rect.y0, rect.x1, rect.y1]);
                }
            }
            Ok((rect, pixels))
        },
        move |s, (rect, pixels)| {
            // 작업 중 다른 문서로 옮겨갔어도 결과는 지시한 문서에 얹힌다.
            let index = s.documents().iter().position(|st| st.doc.id == doc_id)
                .ok_or_else(|| bad(CMD, "The document was closed before the AI job finished"))?;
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

/// 브리지(에이전트) 작업의 전체 사진 맥락 크기. 큰 사진은 긴 변을
/// `max_side`까지 축소한 맥락본으로 보내고(크롭하지 않는다), 선택 영역
/// 좌표와 축소 배율을 메타데이터로 함께 넘겨 에이전트와 편집기가 같은
/// 좌표계를 쓴다. 반환값: (내용 너비, 내용 높이, PNG 너비, PNG 높이, 배율).
/// PNG는 32의 배수로 맞추고 남는 오른쪽/아래는 가장자리 픽셀 복제다.
fn bridge_context_size(doc_w: usize, doc_h: usize, max_side: f32) -> (usize, usize, usize, usize, f32) {
    let scale = (max_side / doc_w.max(doc_h) as f32).min(1.0);
    let sw = ((doc_w as f32 * scale).round() as usize).max(1);
    let sh = ((doc_h as f32 * scale).round() as usize).max(1);
    (sw, sh, sw.max(64).next_multiple_of(32), sh.max(64).next_multiple_of(32), scale)
}

/// 에이전트 결과(전체 사진 맥락본 크기)를 선택 영역 패치로 합성한다.
/// 알파는 원래 선택 커버리지 그대로라 선택/마스크 바깥 픽셀은 투명하게
/// 남아 원본이 그대로 보인다 (경계 밖으로 페더링이 번지지 않는다).
/// `planes`는 채널별 평면(각 `width * height`), 샘플링은 문서 좌표를
/// 맥락본 좌표로 매핑한다.
fn composite_bridge_patch(
    planes: &[Vec<f32>; 3],
    width: usize,
    sw: usize,
    sh: usize,
    doc_rect: Rect,
    patch: Rect,
    alpha: &[f32],
) -> Vec<f32> {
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
fn bridge_fill(
    doc: &Document,
    selection: &Surface,
    bounds: Rect,
    whole_document: bool,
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
    let (sw, sh, width, height, scale) = bridge_context_size(dw, dh, max_side);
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
    ctx.progress(0.15, "Muse가 생성 중");
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_micros() as u64;
    let encoded = encode_rgba(width as u32, height as u32, &rgba)?;
    let mask_png = encode_rgba(width as u32, height as u32, &mask_rgba)?;
    if let Some(persist_id) = persist_id {
        crate::ai_queue::save_input_png(persist_id, &encoded);
    }
    let meta = json!({
        "kind": "whole_photo",
        "document": {"width": dw, "height": dh},
        "input": {"width": width, "height": height, "content_width": sw, "content_height": sh, "scale": scale},
        "selection_bounds": {"x": patch.x0 - doc_rect.x0, "y": patch.y0 - doc_rect.y0, "width": patch.width(), "height": patch.height()},
        "selection_bounds_in_input": {
            "x": (patch.x0 - doc_rect.x0) as f32 * sw as f32 / dw as f32,
            "y": (patch.y0 - doc_rect.y0) as f32 * sh as f32 / dh as f32,
            "width": patch.width() as f32 * sw as f32 / dw as f32,
            "height": patch.height() as f32 * sh as f32 / dh as f32,
        },
        "whole_document": whole_document,
    });
    let generated = run_comfy(&encoded, seed, ctx, persist_id, true, |agent, image| {
        let mask_name = upload_image(agent, &mask_png, &format!("photocraft-mask-{seed}.png"), seed)?;
        let reference_name = match reference {
            Some(reference) => Some(upload_image(agent, reference, &format!("photocraft-reference-{seed}.png"), seed)?),
            None => None,
        };
        ctx.check()?;
        Ok(qwen::bridge_graph(image, prompt, reference_name.as_deref(), Some(&mask_name), Some(&meta)))
    })?;
    let decoder = png::Decoder::new(std::io::Cursor::new(generated));
    let mut reader = decoder.read_info().map_err(network_error)?;
    let info = reader.info();
    if info.width != width as u32
        || info.height != height as u32
        || info.bit_depth != png::BitDepth::Eight
        || !matches!(info.color_type, png::ColorType::Rgb | png::ColorType::Rgba)
    {
        return Err(bad(CMD, "The agent returned an unexpected image size or format (it must match the whole-photo input size)"));
    }
    let mut bytes = vec![0; reader.output_buffer_size().ok_or_else(|| bad(CMD, "Invalid result buffer size"))?];
    let frame = reader.next_frame(&mut bytes).map_err(network_error)?;
    let stride = frame.color_type.samples();
    // 경계 부드럽게 기본값 0: 사용자가 올렸을 때만 결과 픽셀을 흐린다.
    // 알파(선택 커버리지)는 어느 경우에도 선택 밖으로 번지지 않는다.
    let mut planes: [Vec<f32>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for (channel, plane) in planes.iter_mut().enumerate() {
        ctx.check()?;
        let raw: Vec<f32> = bytes.chunks_exact(stride).map(|p| f32::from(p[channel]) / 255.0).collect();
        *plane = if softness > 0.0 { gaussian_blur(&raw, width, height, softness as f32 * scale) } else { raw };
    }
    let alpha = if whole_document {
        vec![1.0; patch.width() as usize * patch.height() as usize]
    } else {
        crate::content_sampling::read_window_mask(selection, patch, &|| ctx.cancelled()).ok_or(EngineError::Cancelled)?
    };
    let pixels = composite_bridge_patch(&planes, width, sw, sh, doc_rect, patch, &alpha);
    if let Some(persist_id) = persist_id {
        let patch_png: Vec<u8> = pixels.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8).collect();
        if let Ok(png) = encode_rgba(patch.width(), patch.height(), &patch_png) {
            crate::ai_queue::save_result_png(persist_id, &png, [patch.x0, patch.y0, patch.x1, patch.y1]);
        }
    }
    Ok((patch, pixels))
}

fn feather_selection(coverage: &[f32], width: usize, height: usize, grow: usize) -> (Vec<f32>, Vec<f32>) {
    let selected: Vec<bool> = coverage.iter().map(|value| *value > 0.0).collect();
    let expanded = photocraft_algo::remove::dilate(width, height, &selected, grow);
    let mask: Vec<f32> = expanded.into_iter().map(|inside| if inside { 1.0 } else { 0.0 }).collect();
    let sigma = (grow as f32 / 2.0).clamp(0.75, 12.0);
    let soft = gaussian_blur(&mask, width, height, sigma);
    let alpha = mask.iter().zip(soft).zip(coverage).map(|((mask, soft), original)| mask.min(soft).max(*original)).collect();
    (mask, alpha)
}

fn klein_feather_selection(coverage: &[f32], width: usize, height: usize, radius: usize) -> (Vec<f32>, Vec<f32>) {
    let selected: Vec<bool> = coverage.iter().map(|value| *value > 0.0).collect();
    let mask: Vec<f32> = photocraft_algo::remove::dilate(width, height, &selected, radius)
        .into_iter().map(|inside| if inside { 1.0 } else { 0.0 }).collect();
    let selected: Vec<f32> = selected.into_iter().map(|inside| if inside { 1.0 } else { 0.0 }).collect();
    // Blur the selection itself so the exterior fades towards zero before the hard support limit.
    let soft = gaussian_blur(&selected, width, height, (radius as f32 / 3.0).max(0.75));
    let alpha = mask.iter().zip(soft).zip(coverage).map(|((mask, soft), original)| {
        let ramp = ((soft * 2.0 - 0.01) / 0.99).clamp(0.0, 1.0);
        (mask * ramp * ramp * (3.0 - 2.0 * ramp)).max(*original)
    }).collect();
    (mask, alpha)
}

#[cfg(test)]
fn masked_patch(bytes: &[u8], cover: &[f32], width: usize, padded_width: usize, stride: usize) -> Vec<f32> {
    let mut pixels = Vec::with_capacity(cover.len() * 4);
    for (y, row) in cover.chunks_exact(width).enumerate() {
        for (x, alpha) in row.iter().enumerate() {
            let i = (y * padded_width + x) * stride;
            if *alpha == 0.0 {
                pixels.extend([0.0; 4]);
            } else {
                pixels.extend(bytes[i..i + 3].iter().map(|v| f32::from(*v) / 255.0));
                pixels.push(*alpha);
            }
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lasso_feathers_into_the_grown_region_without_revealing_the_crop() {
        let mut cover = vec![0.0; 15 * 15];
        cover[7 * 15 + 7] = 1.0;
        let (mask, alpha) = feather_selection(&cover, 15, 15, 2);
        assert_eq!(alpha[7 * 15 + 7], 1.0);
        assert_eq!(mask[7 * 15 + 9], 1.0);
        assert!(alpha[7 * 15 + 9] > 0.0 && alpha[7 * 15 + 9] < 1.0);
        assert_eq!(alpha[7 * 15 + 10], 0.0);
    }

#[test]
    fn bridge_context_keeps_the_whole_photo_and_scales_large_ones() {
        // 작은 사진은 원본 크기 그대로, 큰 사진은 긴 변까지 축소하되
        // 가로세로 비율과 전체 범위를 유지한다 (크롭이 아니다).
        assert_eq!(bridge_context_size(800, 600, 2048.0), (800, 600, 800, 608, 1.0));
        let (sw, sh, width, height, scale) = bridge_context_size(6000, 4000, 2048.0);
        assert_eq!((sw, sh), (2048, 1365));
        assert!(width >= sw && height >= sh && width % 32 == 0 && height % 32 == 0);
        assert!((scale - 2048.0 / 6000.0).abs() < 0.001);
    }

    #[test]
    fn bridge_patch_changes_only_inside_the_selection() {
        // 전체 사진 4x4, 선택은 가운데 2x2 중 왼쪽 열만. 결과 평면이
        // 전부 빨강이어도 선택 밖 패치 픽셀은 투명하게 남아야 한다.
        let doc_rect = Rect { x0: 0, y0: 0, x1: 4, y1: 4 };
        let patch = Rect { x0: 1, y0: 1, x1: 3, y1: 3 };
        let planes = [vec![1.0; 16], vec![0.0; 16], vec![0.0; 16]];
        let alpha = vec![1.0, 0.0, 0.5, 0.0];
        let pixels = composite_bridge_patch(&planes, 4, 4, 4, doc_rect, patch, &alpha);
        assert_eq!(&pixels[0..4], &[1.0, 0.0, 0.0, 1.0]);
        assert_eq!(&pixels[4..8], &[0.0, 0.0, 0.0, 0.0], "outside the selection stays transparent");
        assert_eq!(&pixels[8..12], &[1.0, 0.0, 0.0, 0.5], "partial coverage keeps its alpha");
        assert_eq!(&pixels[12..16], &[0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn generated_patch_preserves_selection_coverage_and_ignores_padding() {
        let rgb = [255, 0, 0, 0, 255, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0];
        let patch = masked_patch(&rgb, &[0.0, 0.5, 1.0, 0.0], 2, 3, 3);
        assert_eq!(patch, [0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.5, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
    }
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
    bad(CMD, format!("Local ComfyUI: {error}"))
}

fn read_json(mut response: ureq::http::Response<ureq::Body>) -> Result<Value> {
    let bytes = response.body_mut().with_config().limit(2 * 1024 * 1024).read_to_vec().map_err(network_error)?;
    serde_json::from_slice(&bytes).map_err(network_error)
}

fn generate(png: &[u8], model: &qwen::Model, prompt: &str, seed: u64, ctx: &crate::jobs::JobCtx, persist_id: Option<&str>, mask_png: Option<&[u8]>) -> Result<Vec<u8>> {
    run_comfy(png, seed, ctx, persist_id, model.bridge, |agent, name| {
        if model.bridge {
            let mask_name = match mask_png {
                Some(mask) => Some(upload_image(agent, mask, &format!("photocraft-mask-{seed}.png"), seed)?),
                None => None,
            };
            Ok(qwen::bridge_graph(name, prompt, None, mask_name.as_deref(), None))
        } else if qwen::is_21(&model.unet) {
            qwen::graph_21(agent, name, &model.unet, prompt, seed)
        } else {
            Ok(qwen::graph(name, &model.unet, model.lora.as_deref(), prompt, seed, qwen::supports_kj(agent, &model.unet)))
        }
    })
}

fn upload_image(agent: &ureq::Agent, png: &[u8], filename: &str, seed: u64) -> Result<String> {
    let boundary = format!("PhotoCraftFill{seed:016x}");
    let mut body =
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"{filename}\"\r\nContent-Type: image/png\r\n\r\n").into_bytes();
    body.extend_from_slice(png);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let upload = read_json(
        agent
            .post(format!("{}/upload/image", server()))
            .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
            .send(body.as_slice())
            .map_err(network_error)?,
    )?;
    upload["name"].as_str().map(str::to_owned).ok_or_else(|| bad(CMD, "ComfyUI did not return the uploaded filename"))
}

fn run_comfy(png: &[u8], seed: u64, ctx: &crate::jobs::JobCtx, persist_id: Option<&str>, wait_for_bridge: bool, build_graph: impl FnOnce(&ureq::Agent, &str) -> Result<Value>) -> Result<Vec<u8>> {
    let agent: ureq::Agent = ureq::Agent::config_builder().proxy(None).max_redirects(0).timeout_global(Some(Duration::from_secs(15))).build().into();
    // 브리지는 편집기 시작/AI 지시 등록 때 자동 시작되므로, 막 켜지는 중이면
    // 업로드가 잠깐 실패할 수 있다. 브리지 경로에서만 짧게 기다려 재시도한다.
    let name = {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match upload_image(&agent, png, &format!("photocraft-fill-{seed}.png"), seed) {
                Ok(name) => break name,
                Err(error) if wait_for_bridge && Instant::now() < deadline => {
                    ctx.check()?;
                    ctx.progress(0.1, "Muse 브리지 연결 대기 중");
                    let _ = error;
                    std::thread::sleep(Duration::from_millis(500));
                }
                Err(error) => return Err(error),
            }
        }
    };
    ctx.check()?;
    let graph = build_graph(&agent, &name)?;
    let graph = json!({"prompt": graph});
    let queued = read_json(
        agent
            .post(format!("{}/prompt", server()))
            .config()
            .http_status_as_error(false)
            .build()
            .header("Content-Type", "application/json")
            .send(graph.to_string())
            .map_err(network_error)?,
    )?;
    let id = queued["prompt_id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
        .ok_or_else(|| bad(CMD, format!("ComfyUI rejected the generation workflow: {}", queued["node_errors"])))?;
    if let Some(persist_id) = persist_id {
        crate::ai_queue::set_bridge_job_id(persist_id, id);
    }
    let mut last_queue_check = None;
    let mut missing = 0;
    loop {
        if ctx.cancelled() {
            cancel_prompt(&agent, id);
            return Err(EngineError::Cancelled);
        }
        let history = match agent.get(format!("{}/history/{id}", server())).call() {
            Ok(response) => read_json(response)?,
            Err(_) => {
                ctx.progress(0.2, "Muse 브리지 재연결 중");
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        if let Some(record) = history.get(id) {
            let image = &record["outputs"]["8"]["images"][0];
            let filename = image["filename"].as_str().ok_or_else(|| {
                let message = record["status"]["messages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|event| event[0] == "execution_error")
                    .and_then(|event| event[1]["exception_message"].as_str());
                bad(CMD, message.unwrap_or("Generation failed. Check the ComfyUI console for details."))
            })?;
            return agent
                .get(format!("{}/view", server()))
                .query("filename", filename)
                .query("subfolder", image["subfolder"].as_str().unwrap_or(""))
                .query("type", image["type"].as_str().unwrap_or("temp"))
                .call()
                .map_err(network_error)?
                .body_mut()
                .with_config()
                .limit(16 * 1024 * 1024)
                .read_to_vec()
                .map_err(network_error);
        }
        if last_queue_check.is_none_or(|last: Instant| last.elapsed() >= Duration::from_secs(3)) {
            last_queue_check = Some(Instant::now());
            if let Ok(queue) = get_queue(&agent)
                && queue["queue_running"].is_array()
                && queue["queue_pending"].is_array()
            {
                if in_queue(&queue, "queue_running", id) {
                    missing = 0;
                    ctx.progress(0.35, "Muse가 생성 중");
                } else if in_queue(&queue, "queue_pending", id) {
                    missing = 0;
                    ctx.progress(0.2, "Muse 대기 중");
                } else {
                    // History and queue are separate reads; check again across the completion race.
                    missing += 1;
                    if missing >= 2 {
                        return Err(bad(CMD, "The ComfyUI job disappeared from the queue and history."));
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn get_queue(agent: &ureq::Agent) -> Result<Value> {
    read_json(agent.get(format!("{}/queue", server())).call().map_err(network_error)?)
}

fn in_queue(queue: &Value, key: &str, id: &str) -> bool {
    queue[key].as_array().is_some_and(|items| items.iter().any(|item| item[1].as_str() == Some(id)))
}

fn cancel_prompt(agent: &ureq::Agent, id: &str) {
    if agent.post(format!("{}/api/jobs/{id}/cancel", server())).send_empty().is_ok() {
        return;
    }
    // Older servers can at least delete the pending job by ID.
    let _ = agent.post(format!("{}/queue", server())).header("Content-Type", "application/json").send(json!({"delete": [id]}).to_string());
}
