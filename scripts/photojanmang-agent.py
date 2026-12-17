#!/usr/bin/env python3
"""PhotoJanMang 에이전트 처리기.

편집기는 지목만 inbox에 남긴다. 에이전트(뮤즈)가 채팅 지시를 받아 이
스크립트로 ComfyUI를 돌린다: 사진 수정은 MOSS-Image Edit, 빈 캔버스
생성은 Krea 2 Turbo. 결과는 output/<id>/result.png + result.json으로
남기고, 편집기의 "결과 가져오기"가 레이어로 합성한다.

사용: photojanmang-agent.py --exchange D:\\muse1\\photojanmang \
        --prompt "Add red-tinted sunglasses with a black frame over her eyes" [--job mark-...]
프롬프트는 에이전트가 영어로 다듬어 넣는다. 편집기에는 입력창이 없다.
"""
import argparse, json, sys, time, urllib.request, uuid
from pathlib import Path

COMFY = "http://127.0.0.1:8188"
MODELS = {
    "krea_model": r"krea2\krea2_turbo_fp8_scaled.safetensors",
    "krea_clip": "qwen3vl_4b_fp8_scaled.safetensors",
    "krea_vae": "qwen_image_vae.safetensors",
    "moss_model": r"moss\moss-image-sft-dit-int8-convrot.safetensors",
    "moss_clip": r"moss\qwen3.5_9b_uncensored_int8_convrot.safetensors",
    "moss_vae": r"moss\flux2-vae.safetensors",
    "moss_edit_lora": r"moss\Edit\moss_image_edit_lora_rank_64_bf16.safetensors",
}

def node(cls, **inputs):
    return {"class_type": cls, "inputs": inputs}

def post_json(path, obj):
    req = urllib.request.Request(COMFY + path, data=json.dumps(obj).encode(),
                                 headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=120) as r:
        return json.loads(r.read())

def get_json(path):
    with urllib.request.urlopen(COMFY + path, timeout=30) as r:
        return json.loads(r.read())

def upload(png_bytes, filename):
    boundary = "photojanmang-" + uuid.uuid4().hex
    body = (f"--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; "
            f"filename=\"{filename}\"\r\nContent-Type: image/png\r\n\r\n").encode() + png_bytes + \
           (f"\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"overwrite\"\r\n\r\ntrue\r\n--{boundary}--\r\n").encode()
    req = urllib.request.Request(COMFY + "/upload/image", data=body,
                                 headers={"Content-Type": f"multipart/form-data; boundary={boundary}"})
    with urllib.request.urlopen(req, timeout=120) as r:
        v = json.loads(r.read())
    return f"{v['subfolder']}/{v['name']}" if v.get("subfolder") else v["name"]

def moss_graph(prompt, image_name, seed):
    def encode(text):
        return node("TextEncodeMOSSImageEdit", clip=["4", 0], prompt=text,
                    edit_format="Moss-Image-Edit", **{"images.image_0": ["7", 0]},
                    image_strength=1.0, vae=["5", 0])
    return {
        "1": node("UNETLoader", unet_name=MODELS["moss_model"], weight_dtype="default"),
        "2": node("LoraLoaderModelOnly", model=["1", 0], lora_name=MODELS["moss_edit_lora"], strength_model=1.0),
        "3": node("SkipLayerGuidanceDiT", model=["2", 0], double_layers="", single_layers="22",
                  scale=3.0, start_percent=0.0, end_percent=1.0, rescaling_scale=0.0),
        "4": node("CLIPLoader", clip_name=MODELS["moss_clip"], type="moss_image"),
        "5": node("VAELoader", vae_name=MODELS["moss_vae"]),
        "6": node("LoadImage", image=image_name),
        "7": node("ImageScaleToTotalPixels", image=["6", 0], upscale_method="lanczos",
                  megapixels=1.0, resolution_steps=16),
        "8": encode(prompt),
        "9": encode("nsfw, worst quality, bad anatomy, watermark, jpeg artifact"),
        "10": node("GetImageSize", image=["7", 0]),
        "11": node("EmptyFlux2LatentImage", width=["10", 0], height=["10", 1], batch_size=1),
        "12": node("KSampler", model=["3", 0], seed=seed, steps=30, cfg=4.0,
                   sampler_name="euler", scheduler="normal", positive=["8", 0],
                   negative=["9", 0], latent_image=["11", 0], denoise=1.0),
        "13": node("VAEDecode", samples=["12", 0], vae=["5", 0]),
        "14": node("SaveImage", images=["13", 0], filename_prefix="photojanmang"),
    }

def krea_graph(prompt, width, height, seed):
    return {
        "1": node("UNETLoader", unet_name=MODELS["krea_model"], weight_dtype="default"),
        "2": node("CLIPLoader", clip_name=MODELS["krea_clip"], type="krea2"),
        "3": node("VAELoader", vae_name=MODELS["krea_vae"]),
        "4": node("CLIPTextEncode", text=prompt, clip=["2", 0]),
        "5": node("CLIPTextEncode", text="", clip=["2", 0]),
        "6": node("EmptySD3LatentImage", width=width, height=height, batch_size=1),
        "7": node("KSampler", model=["1", 0], seed=seed, steps=8, cfg=1.0,
                  sampler_name="euler", scheduler="simple", positive=["4", 0],
                  negative=["5", 0], latent_image=["6", 0], denoise=1.0),
        "8": node("VAEDecode", samples=["7", 0], vae=["3", 0]),
        "9": node("SaveImage", images=["8", 0], filename_prefix="photojanmang"),
    }

def run_graph(graph, timeout=900):
    pid = post_json("/prompt", {"prompt": graph})["prompt_id"]
    start = time.time()
    while time.time() - start < timeout:
        hist = get_json(f"/history/{pid}")
        if pid in hist:
            entry = hist[pid]
            if entry.get("status", {}).get("status_str") == "error":
                raise RuntimeError(f"ComfyUI error: {entry['status']}")
            for out in entry.get("outputs", {}).values():
                for img in out.get("images", []):
                    q = urllib.parse.urlencode({"filename": img["filename"],
                                                "subfolder": img.get("subfolder", ""),
                                                "type": img.get("type", "output")})
                    with urllib.request.urlopen(f"{COMFY}/view?{q}", timeout=120) as r:
                        return r.read(), time.time() - start
        time.sleep(3)
    raise TimeoutError("ComfyUI timed out")

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--exchange", default=r"D:\muse1\photojanmang")
    ap.add_argument("--prompt", required=True, help="English instruction, refined by the agent")
    ap.add_argument("--job", default="", help="mark id; default: oldest marked")
    ap.add_argument("--seed", type=int, default=42)
    args = ap.parse_args()
    exchange = Path(args.exchange)
    inbox = exchange / "inbox"
    jobs = []
    for d in sorted(inbox.iterdir()) if inbox.is_dir() else []:
        jf = d / "job.json"
        if jf.is_file():
            meta = json.loads(jf.read_text(encoding="utf-8-sig"))
            if meta.get("state") == "marked":
                jobs.append((d, meta))
    if args.job:
        jobs = [j for j in jobs if j[1]["id"] == args.job]
    if not jobs:
        print("no marked job"); return 1
    job_dir, meta = jobs[0]
    meta["state"] = "working"
    (job_dir / "job.json").write_text(json.dumps(meta, ensure_ascii=False, indent=2), encoding="utf-8")
    try:
        prompt = args.prompt.strip()
        if meta.get("blankCanvas"):
            w = max(512, min(2048, int(meta.get("contextWidth", 1024))))
            h = max(512, min(2048, int(meta.get("contextHeight", 1024))))
            graph = krea_graph(prompt, w - w % 32, h - h % 32, args.seed)
        else:
            if "keep " not in prompt.lower():
                prompt += ". Keep the character, face, hair, pose, background and composition unchanged."
            name = upload((job_dir / "input.png").read_bytes(), f"{meta['id']}-input.png")
            graph = moss_graph(prompt, name, args.seed)
        png, elapsed = run_graph(graph)
    except Exception as e:
        meta["state"] = "failed"
        (job_dir / "job.json").write_text(json.dumps(meta, ensure_ascii=False, indent=2), encoding="utf-8")
        print(f"failed: {e}"); return 1
    out = exchange / "output" / meta["id"]
    out.mkdir(parents=True, exist_ok=True)
    (out / "result.png").write_bytes(png)
    result = {"id": meta["id"], "state": "done", "documentName": meta.get("documentName", ""),
              "bounds": meta.get("bounds"), "wholeDocument": bool(meta.get("wholeDocument")),
              "prompt": prompt, "agent_name": meta.get("agent_name", "뮤망이"),
              "panel_language": meta.get("panel_language", "ko"), "elapsedSeconds": round(elapsed, 1)}
    (out / "result.json").write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")
    meta["state"] = "done"
    (job_dir / "job.json").write_text(json.dumps(meta, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(result, ensure_ascii=False))
    return 0

if __name__ == "__main__":
    sys.exit(main())
