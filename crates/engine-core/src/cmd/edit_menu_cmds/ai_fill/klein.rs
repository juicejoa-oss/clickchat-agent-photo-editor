use super::{Value, json};

pub(super) fn graph(
    image: &str,
    unet: &str,
    prompt: &str,
    seed: u64,
    [width, height]: [usize; 2],
    crop: Option<[usize; 4]>,
) -> Value {
    let mut graph = json!({
        "1": {"class_type":"UnetLoaderGGUF","inputs":{"unet_name":unet}},
        "2": {"class_type":"LoadImage","inputs":{"image":image}},
        "3": {"class_type":"PhotoCraftKleinTextEncoder","inputs":{"clip_name":"qwen_3_4b.safetensors"}},
        "4": {"class_type":"CLIPTextEncode","inputs":{"clip":["3",0],"text":prompt}},
        "5": {"class_type":"VAELoader","inputs":{"vae_name":"flux2_vae.safetensors"}},
        "6": {"class_type":"VAEEncode","inputs":{"pixels":["2",0],"vae":["5",0]}},
        "7": {"class_type":"ReferenceLatent","inputs":{"conditioning":["4",0],"latent":["6",0]}},
        "18": {"class_type":"EmptyFlux2LatentImage","inputs":{"width":width,"height":height,"batch_size":1}},
        "9": {"class_type":"Flux2Scheduler","inputs":{"steps":4,"width":width,"height":height}},
        "10": {"class_type":"KSamplerSelect","inputs":{"sampler_name":"euler"}},
        "11": {"class_type":"SamplerCustom","inputs":{"model":["1",0],"noise_seed":seed,"cfg":1.0,"add_noise":true,
            "positive":["7",0],"negative":["7",0],"sampler":["10",0],"sigmas":["9",0],"latent_image":["18",0]}},
        "12": {"class_type":"VAEDecode","inputs":{"samples":["11",0],"vae":["5",0]}},
        "8": {"class_type":"PreviewImage","inputs":{"images":["12",0]}}
    });
    if let Some([x, y, width, height]) = crop {
        graph["14"] = json!({"class_type":"ImageCropV2","inputs":{
            "image":["2",0],"crop_region":{"x":x,"y":y,"width":width,"height":height}}});
        graph["15"] = json!({"class_type":"VAEEncode","inputs":{"pixels":["14",0],"vae":["5",0]}});
        graph["16"] = json!({"class_type":"GrowMask","inputs":{"mask":["2",1],"expand":16,"tapered_corners":false}});
        graph["17"] = json!({"class_type":"SetLatentNoiseMask","inputs":{"samples":["6",0],"mask":["16",0]}});
        graph["7"]["inputs"]["latent"] = json!(["15",0]);
        graph["11"]["inputs"]["latent_image"] = json!(["17",0]);
    }
    graph
}

