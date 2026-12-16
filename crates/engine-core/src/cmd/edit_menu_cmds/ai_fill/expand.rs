use super::{EngineError, Layer, PixelFormat, Result, Session, Value, bad, encode_rgba, json, network_error, qwen};
use photocraft_geom::Rect;

const CMD: &str = "edit.aiExpand";
const LABEL: &str = "Generative Expand";

pub(in super::super) fn available(s: &Session) -> std::result::Result<(), String> {
    let doc = &s.active().ok_or("Open an image first")?.doc;
    if doc.pixel_format() != PixelFormat::RGBA8 {
        return Err("Generative Expand requires an 8-bit RGB document".into());
    }
    Ok(())
}

pub(in super::super) fn expand(s: &mut Session, params: &Value) -> Result<Value> {
    available(s).map_err(EngineError::Other)?;
    let coord = |key| crate::commands::int_i32(CMD, params, key)?.ok_or_else(|| bad(CMD, format!("Missing {key}")));
    let (x, y, width, height) = (coord("x")?, coord("y")?, coord("width")?, coord("height")?);
    if width <= 0 || height <= 0 || u64::from(width as u32) * u64::from(height as u32) > 16_000_000 {
        return Err(bad(CMD, "Choose a positive expanded crop of up to 16 megapixels"));
    }
    let x1 = x.checked_add(width).ok_or_else(|| bad(CMD, "Invalid crop coordinates"))?;
    let y1 = y.checked_add(height).ok_or_else(|| bad(CMD, "Invalid crop coordinates"))?;
    let rect = Rect::new(x, y, x1, y1);
    let doc = s.active().ok_or(EngineError::NoDocument)?.doc.clone();
    let kept = rect.intersect(&doc.bounds());
    if kept.is_empty() || kept == rect {
        return Err(bad(CMD, "Drag the crop outside the image while keeping part of the original inside"));
    }
    let model = qwen::Model::from_params(params)?;
    let prompt = params["prompt"].as_str().unwrap_or("").trim().to_owned();
    let delete_pixels = params["deleteCroppedPixels"].as_bool().unwrap_or(false);
    let (w, h) = (width as usize, height as usize);
    let scale = (super::max_input_side(params, model.bridge) / w.max(h) as f32).min(1.0);
    let (sw, sh) = ((w as f32 * scale).round().max(1.0) as usize, (h as f32 * scale).round().max(1.0) as usize);
    let qwen21 = model.bridge || qwen::is_21(&model.unet);
    let klein_model = qwen::is_klein(&model.unet);
    // For vertical extension, protect the retained raster and sample each open edge independently.
    let directional = klein_model && kept.x0 == rect.x0 && kept.x1 == rect.x1;
    let feather = if directional {
        [0.0, (16.0 / scale).min(kept.height() as f32 * 0.12)]
    } else {
        expansion_feather(kept)
    };
    let align = if qwen21 { 32 } else { 16 };
    let (gw, gh) = (sw.max(64).next_multiple_of(align), sh.max(64).next_multiple_of(align));
    crate::jobs::run(
        s,
        LABEL,
        true,
        move |ctx| {
            let image = photocraft_compose::render(&doc, kept);
            // Map the retained rectangle into the same pixel grid as the upload.
            let x0 = ((kept.x0 - rect.x0) as usize * sw).div_ceil(w).min(sw - 1);
            let y0 = ((kept.y0 - rect.y0) as usize * sh).div_ceil(h).min(sh - 1);
            let x1 = ((kept.x1 - rect.x0) as usize * sw).div_ceil(w).max(x0 + 1);
            let y1 = ((kept.y1 - rect.y0) as usize * sh).div_ceil(h).max(y0 + 1);
            let mut rgba = Vec::with_capacity(gw * gh * 4);
            for py in 0..gh {
                ctx.check()?;
                let cy = rect.y0 + (py.min(sh - 1) * h / sh) as i32;
                for px in 0..gw {
                    let cx = rect.x0 + (px.min(sw - 1) * w / sw) as i32;
                    let retained = inside(kept, cx, cy);
                    if retained || qwen21 {
                        let x = cx.clamp(kept.x0, kept.x1 - 1);
                        let y = cy.clamp(kept.y0, kept.y1 - 1);
                        let i = (y - kept.y0) as usize * kept.width() as usize + (x - kept.x0) as usize;
                        let p = image.px[i];
                        rgba.extend(p[..3].iter().map(|v| ((v * p[3] + 0.5 * (1.0 - p[3])).clamp(0.0, 1.0) * 255.0).round() as u8));
                        let generate_overlap = klein_model && !directional && seam_alpha(rect, kept, cx, cy, feather, true) > 0.0;
                        rgba.push(if retained && !generate_overlap { 255 } else { 0 });
                    } else if klein_model {
                        rgba.extend([128, 128, 128, 0]);
                    } else {
                        rgba.extend([220, 35, 170, 255]);
                    }
                }
            }
            ctx.progress(0.15, "Generating the canvas extension");
            let encoded = encode_rgba(gw as u32, gh as u32, &rgba)?;
            let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_micros() as u64;
            let guidance = if qwen21 {
                format!("Use the reference as the original scene. Outpaint the full canvas. Extend the existing background to every outer edge with a seamless continuation of the scene. Match the original perspective, lighting, colors and texture. Preserve the original subject and composition. {prompt}")
            } else {
                format!("Extend the existing scene into the empty outer canvas. Match its perspective, edge details, lighting, colors and texture. Preserve the original composition and subject. {prompt}")
            };
            let crop = [x0, y0, x1 - x0, y1 - y0];
            let bytes = if directional {
                let mut combined = vec![0; gw * gh * 3];
                let split = (y0 + y1) / 2;
                for (is_top, enabled) in [(true, kept.y0 > rect.y0), (false, kept.y1 < rect.y1)] {
                    if !enabled {
                        continue;
                    }
                    ctx.check()?;
                    let side = if is_top { "top" } else { "bottom" };
                    ctx.progress(0.15, &format!("Generating the {side} extension"));
                    let mut upload = rgba.clone();
                    let editable_rows = if is_top { 0..y0 } else { y1..gh };
                    for (row, pixels) in upload.chunks_exact_mut(gw * 4).enumerate() {
                        for pixel in pixels.chunks_exact_mut(4) {
                            pixel[3] = if editable_rows.contains(&row) { 0 } else { 255 };
                        }
                    }
                    let edge_prompt = if is_top {
                        "Continue the background above the existing subject. Keep the subject stationary and preserve its silhouette. Copy the materials, colors and lighting of the background directly touching the top edge. Keep indoor scenes indoors and continue the existing ceiling or wall. Avoid adding new subjects or objects."
                    } else {
                        "Continue the scene beneath the existing image. Extend any clothing or limbs already crossing the bottom edge in the same pose, following the existing silhouette, folds and lighting. Continue the surrounding background."
                    };
                    let request = format!("{edge_prompt} {prompt}");
                    let upload = encode_rgba(gw as u32, gh as u32, &upload)?;
                    let output = super::run_comfy(&upload, seed, ctx, None, model.bridge, |_, image| {
                        let mut graph = super::klein::graph(image, &model.unet, &request, seed, [gw, gh], Some(crop));
                        graph["16"]["inputs"]["expand"] = json!(0);
                        Ok(graph)
                    })?;
                    let pixels = decode_expansion(output, gw, gh)?;
                    let visible_rows = if is_top { 0..y0 } else { y1..sh };
                    validate_extension(pixels.chunks_exact(gw * 3).enumerate()
                        .filter(|(row, _)| visible_rows.contains(row))
                        .flat_map(|(_, pixels)| pixels[..sw * 3].chunks_exact(3))
                        .map(|rgb| (rgb, &[128_u8; 3][..])))?;
                    let rows = if kept.y0 == rect.y0 || kept.y1 == rect.y1 {
                        0..gh
                    } else if is_top {
                        0..split
                    } else {
                        split..gh
                    };
                    let range = rows.start * gw * 3..rows.end * gw * 3;
                    combined[range.clone()].copy_from_slice(&pixels[range]);
                }
                combined
            } else {
                let generated = if klein_model {
                    super::run_comfy(&encoded, seed, ctx, None, model.bridge, |_, image| {
                        Ok(super::klein::graph(image, &model.unet, &guidance, seed, [gw, gh],
                            Some([x0, y0, x1 - x0, y1 - y0])))
                    })?
                } else if qwen21 {
                    super::run_comfy(&encoded, seed, ctx, None, model.bridge, |agent, image| {
                        if model.bridge {
                            return Ok(qwen::bridge_graph(image, &guidance, None, None, None));
                        }
                        let mut graph = qwen::graph_21(agent, image, &model.unet, &guidance, seed)?;
                        // The text encoder sees only the original content. The sampler gets a
                        // separate full-size latent with edge colors and an explicit noise mask.
                        graph["23"] = json!({"class_type": "ImageCropV2", "inputs": {
                            "image": ["2", 0], "crop_region": {"x": x0, "y": y0, "width": x1 - x0, "height": y1 - y0}
                        }});
                        graph["3"]["inputs"]["images.image_1"] = json!(["23", 0]);
                        graph["20"] = json!({"class_type": "VAEEncode", "inputs": {"pixels": ["2", 0], "vae": ["10", 0]}});
                        // Give the masked sampler enough overlap to cover the compositing feather.
                        graph["21"] = json!({"class_type": "GrowMask", "inputs": {"mask": ["2", 1], "expand": (feather[0].max(feather[1]) * scale).ceil().max(16.0) as usize, "tapered_corners": false}});
                        graph["22"] = json!({"class_type": "SetLatentNoiseMask", "inputs": {"samples": ["20", 0], "mask": ["21", 0]}});
                        graph["6"]["inputs"]["latent_image"] = json!(["22", 0]);
                        Ok(graph)
                    })?
                } else {
                    super::generate(&encoded, &model, &guidance, seed, ctx, None, None)?
                };
                let bytes = decode_expansion(generated, gw, gh)?;
                if qwen21 || klein_model {
                    validate_extension(bytes.chunks_exact(3).zip(rgba.chunks_exact(4)).enumerate()
                        .filter(|(i, _)| {
                            let (x, y) = (*i % gw, *i / gw);
                            x < sw && y < sh && !inside(kept, rect.x0 + (x * w / sw) as i32, rect.y0 + (y * h / sh) as i32)
                        })
                        .map(|(_, (rgb, input))| (rgb, &input[..3])))?;
                }
                bytes
            };
            let mut patch = vec![0.0; w * h * 4];
            for py in 0..h {
                ctx.check()?;
                for px in 0..w {
                    let alpha = seam_alpha(rect, kept, rect.x0 + px as i32, rect.y0 + py as i32, feather, true);
                    if alpha == 0.0 {
                        continue;
                    }
                    let sx = (((px as f32 + 0.5) * sw as f32 / w as f32) - 0.5).clamp(0.0, (sw - 1) as f32);
                    let sy = (((py as f32 + 0.5) * sh as f32 / h as f32) - 0.5).clamp(0.0, (sh - 1) as f32);
                    let x0 = sx as usize;
                    let y0 = sy as usize;
                    let x1 = (x0 + 1).min(sw - 1);
                    let y1 = (y0 + 1).min(sh - 1);
                    let (dx, dy) = (sx.fract(), sy.fract());
                    let pixel = &mut patch[(py * w + px) * 4..][..4];
                    for (c, channel) in pixel[..3].iter_mut().enumerate() {
                        let at = |x, y| f32::from(bytes[(y * gw + x) * 3 + c]) / 255.0;
                        let a = at(x0, y0) * (1.0 - dx) + at(x1, y0) * dx;
                        let b = at(x0, y1) * (1.0 - dx) + at(x1, y1) * dx;
                        *channel = a * (1.0 - dy) + b * dy;
                    }
                    pixel[3] = alpha;
                }
            }
            Ok(patch)
        },
        move |s, patch| {
            s.edit(LABEL, |doc, active| {
                if let Some(bg) = doc.background_mut() {
                    crate::extra_cmds::unlock_background(bg);
                }
                crate::image_cmds::crop_doc(doc, CMD, rect, delete_pixels, [0.0; 4])?;
                let bounds = doc.bounds();
                let mut layer = Layer::raster(doc.next_layer_name(LABEL), PixelFormat::RGBA8);
                let surface = layer.surface_mut().ok_or_else(|| EngineError::Other("Could not create the expansion layer".into()))?;
                surface.write_region(bounds, &patch);
                surface.prune();
                let id = doc.insert_above(None, layer);
                *active = Some(id);
                Ok(json!({"layer": id.0}))
            })
        },
    )
}

fn decode_expansion(png: Vec<u8>, width: usize, height: usize) -> Result<Vec<u8>> {
    let decoder = png::Decoder::new(std::io::Cursor::new(png));
    let mut reader = decoder.read_info().map_err(network_error)?;
    let info = reader.info();
    if (info.width, info.height) != (width as u32, height as u32)
        || info.bit_depth != png::BitDepth::Eight
        || !matches!(info.color_type, png::ColorType::Rgb | png::ColorType::Rgba)
    {
        return Err(bad(CMD, "ComfyUI returned an unexpected expansion size or format"));
    }
    let mut bytes = vec![0; reader.output_buffer_size().ok_or_else(|| bad(CMD, "Invalid expansion buffer size"))?];
    let frame = reader.next_frame(&mut bytes).map_err(network_error)?;
    if frame.color_type == png::ColorType::Rgba {
        return Ok(bytes[..frame.buffer_size()].chunks_exact(4).flat_map(|pixel| [pixel[0], pixel[1], pixel[2]]).collect());
    }
    bytes.truncate(frame.buffer_size());
    Ok(bytes)
}

fn validate_extension<'a>(samples: impl Iterator<Item = (&'a [u8], &'a [u8])>) -> Result<()> {
    let (mut padded, mut unchanged) = (0usize, 0usize);
    for (rgb, input) in samples {
        padded += 1;
        unchanged += usize::from(rgb.iter().zip(input).all(|(&out, &input)| out.abs_diff(input) <= 6));
    }
    if padded != 0 && unchanged * 100 >= padded * 98 {
        return Err(bad(CMD, "The model left the extension blank. The original canvas was preserved."));
    }
    Ok(())
}

fn inside(rect: Rect, x: i32, y: i32) -> bool {
    x >= rect.x0 && x < rect.x1 && y >= rect.y0 && y < rect.y1
}

fn expansion_feather(kept: Rect) -> [f32; 2] {
    [kept.width(), kept.height()].map(|size| {
        let size = size as f32;
        (size * 0.08).clamp(24.0, 96.0).min(size * 0.25)
    })
}

fn seam_alpha(rect: Rect, kept: Rect, x: i32, y: i32, [fx, fy]: [f32; 2], smooth: bool) -> f32 {
    if !inside(kept, x, y) {
        return 1.0;
    }
    let alpha = [
        (kept.x0 > rect.x0, x - kept.x0, fx),
        (kept.x1 < rect.x1, kept.x1 - 1 - x, fx),
        (kept.y0 > rect.y0, y - kept.y0, fy),
        (kept.y1 < rect.y1, kept.y1 - 1 - y, fy),
    ]
    .into_iter()
    .filter(|(active, _, _)| *active)
    .map(|(_, distance, feather)| (1.0 - (distance as f32 + 0.5) / feather).max(0.0))
    .fold(0.0_f32, f32::max);
    if smooth { alpha * alpha * (3.0 - 2.0 * alpha) } else { alpha }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_can_trim_one_axis_and_feather_only_into_expanded_edges() {
        let output = Rect::new(12, 0, 40, 50);
        let kept = Rect::new(12, 0, 40, 30);
        assert_eq!(seam_alpha(output, kept, 12, 6, [12.0; 2], false), 0.0);
        assert!(seam_alpha(output, kept, 20, 29, [12.0; 2], false) > seam_alpha(output, kept, 20, 25, [12.0; 2], false));
        assert_eq!(seam_alpha(output, kept, 20, 30, [12.0; 2], false), 1.0);
    }

    #[test]
    fn klein_feathers_both_sides_and_keeps_the_center() {
        let output = Rect::new(0, 0, 1394, 784);
        let kept = Rect::new(240, 0, 1154, 784);
        let feather = expansion_feather(kept);
        let alpha = |x, y| seam_alpha(output, kept, x, y, feather, true);
        assert_eq!(alpha(239, 400), 1.0);
        assert!(alpha(240, 400) > 0.99);
        assert!(alpha(270, 400) > alpha(300, 400));
        assert!(alpha(300, 400) > 0.0);
        assert_eq!(alpha(270, 400), alpha(1123, 400));
        assert_eq!(alpha(697, 0), 0.0);
    }
}
