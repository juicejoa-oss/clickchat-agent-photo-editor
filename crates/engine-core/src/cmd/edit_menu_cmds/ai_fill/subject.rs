use super::{EngineError, Layer, PixelFormat, Result, server, Session, Value, encode_rgba, json, network_error, read_json, run_comfy};
use photocraft_doc::LayerMask;
use photocraft_raster::Surface;

const MODEL: &str = "BiRefNet_lite";

pub(in super::super) fn available(s: &Session) -> std::result::Result<(), String> {
    let state = s.active().ok_or("Open an image first")?;
    if state.doc.pixel_format() != PixelFormat::RGBA8 {
        return Err("BiRefNet requires an 8-bit RGB document".into());
    }
    if !state.doc.layers.iter().any(|layer| layer.visible) {
        return Err("Show an image layer first".into());
    }
    Ok(())
}

pub(in super::super) fn remove_background(s: &mut Session, _: &Value) -> Result<Value> {
    segment(s, true)
}

pub(in super::super) fn select_subject(s: &mut Session, _: &Value) -> Result<Value> {
    segment(s, false)
}

fn segment(s: &mut Session, cutout: bool) -> Result<Value> {
    available(s).map_err(EngineError::Other)?;
    let doc = s.active().ok_or(EngineError::NoDocument)?.doc.clone();
    let label = if cutout { "Remove Background" } else { "Select Subject (BiRefNet)" };
    crate::jobs::run(
        s,
        label,
        true,
        move |ctx| {
            let rect = doc.bounds();
            let (width, height) = crate::content_sampling::window_size(rect)?;
            if width.saturating_mul(height) > 16_000_000 {
                return Err(EngineError::Other("BiRefNet currently supports images up to 16 megapixels".into()));
            }
            let source = photocraft_compose::render(&doc, rect);
            let scale = (1024.0 / width.max(height) as f32).min(1.0);
            let w = (width as f32 * scale).round().max(1.0) as usize;
            let h = (height as f32 * scale).round().max(1.0) as usize;
            let mut input = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                ctx.check()?;
                for x in 0..w {
                    let pixel = source.px[(y * height / h) * width + x * width / w];
                    input.extend(pixel[..3].iter().map(|v| ((v * pixel[3] + 0.5 * (1.0 - pixel[3])).clamp(0.0, 1.0) * 255.0).round() as u8));
                    input.push(255);
                }
            }
            ctx.progress(0.15, "Finding foreground with BiRefNet Lite");
            let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_micros() as u64;
            let upload = encode_rgba(w as u32, h as u32, &input)?;
            let mask = run_comfy(&upload, seed, ctx, None, false, |agent, name| {
                let info = read_json(agent.get(format!("{}/object_info/BiRefNetRMBG", server())).call().map_err(network_error)?)?;
                let options = &info["BiRefNetRMBG"]["input"]["required"]["model"];
                if !options[0].as_array().or_else(|| options[1]["options"].as_array()).is_some_and(|choices| choices.iter().any(|v| v.as_str() == Some(MODEL)))
                {
                    return Err(EngineError::Other("ComfyUI needs the ComfyUI-RMBG BiRefNet node with BiRefNet Lite.".into()));
                }
                Ok(graph(name))
            })?;
            let values = decode_mask(&mask, w, h)?;
            let mut cover = Vec::with_capacity(width * height);
            for y in 0..height {
                ctx.check()?;
                for x in 0..width {
                    let value = sample_mask(&values, (w, h), (width, height), (x, y));
                    cover.push(if cutout { value } else { value * source.px[y * width + x][3] });
                }
            }
            if !cover.iter().any(|v| *v >= 1.0 / 255.0) {
                return Err(EngineError::Other("BiRefNet Lite found no foreground".into()));
            }
            let pixels: Option<Vec<f32>> = cutout.then(|| source.px.iter().flatten().copied().collect());
            Ok((rect, cover, pixels))
        },
        move |s, (rect, cover, pixels)| {
            s.edit(label, |doc, active| {
                if let Some(pixels) = pixels {
                    let mut layer = Layer::raster(doc.next_layer_name(label), PixelFormat::RGBA8);
                    let surface = layer.surface_mut().ok_or_else(|| EngineError::Other("Could not create the cutout layer".into()))?;
                    surface.write_region(rect, &pixels);
                    surface.prune();
                    let mut mask = LayerMask::hide_all();
                    mask.surface.write_region(rect, &cover);
                    mask.surface.prune();
                    layer.mask = Some(mask);
                    for source in doc.layers.iter_mut() {
                        source.visible = false;
                    }
                    let id = doc.insert_above(None, layer);
                    *active = Some(id);
                    Ok(json!({"layer": id.0}))
                } else {
                    let mut selection = Surface::new(PixelFormat::GRAY8);
                    selection.write_region(rect, &cover);
                    selection.prune();
                    doc.selection = Some(selection);
                    Ok(json!({"selected": true}))
                }
            })
        },
    )
}

fn graph(name: &str) -> Value {
    json!({
        "2": {"class_type": "LoadImage", "inputs": {"image": name}},
        "3": {"class_type": "BiRefNetRMBG", "inputs": {
            "image": ["2", 0], "model": MODEL, "mask_blur": 0, "mask_offset": 0,
            "invert_output": false, "refine_foreground": false, "background": "Alpha", "background_color": "#222222"
        }},
        "4": {"class_type": "MaskToImage", "inputs": {"mask": ["3", 1]}},
        "8": {"class_type": "PreviewImage", "inputs": {"images": ["4", 0]}}
    })
}

fn decode_mask(bytes: &[u8], width: usize, height: usize) -> Result<Vec<f32>> {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().map_err(network_error)?;
    let info = reader.info();
    if (info.width as usize, info.height as usize) != (width, height) || info.bit_depth != png::BitDepth::Eight {
        return Err(EngineError::Other("ComfyUI returned an unexpected BiRefNet mask format".into()));
    }
    let size = reader.output_buffer_size().ok_or_else(|| EngineError::Other("Invalid mask size".into()))?;
    let mut decoded = vec![0; size];
    let frame = reader.next_frame(&mut decoded).map_err(network_error)?;
    Ok(decoded[..frame.buffer_size()].chunks_exact(frame.color_type.samples()).map(|p| f32::from(p[0]) / 255.0).collect())
}

fn sample_mask(values: &[f32], size: (usize, usize), canvas: (usize, usize), point: (usize, usize)) -> f32 {
    let (w, h) = size;
    let x = ((point.0 as f32 + 0.5) * w as f32 / canvas.0 as f32 - 0.5).clamp(0.0, (w - 1) as f32);
    let y = ((point.1 as f32 + 0.5) * h as f32 / canvas.1 as f32 - 0.5).clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (x as usize, y as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (dx, dy) = (x.fract(), y.fract());
    let top = values[y0 * w + x0] * (1.0 - dx) + values[y0 * w + x1] * dx;
    let bottom = values[y1 * w + x0] * (1.0 - dx) + values[y1 * w + x1] * dx;
    top * (1.0 - dy) + bottom * dy
}
