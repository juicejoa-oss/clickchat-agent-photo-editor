#!/usr/bin/env python3
"""Muse bridge that impersonates the ComfyUI HTTP API PhotoCraft R10 expects.

R10 talks to http://127.0.0.1:8188 with a small surface:
  POST /upload/image        multipart PNG -> {"name": ...}
  POST /prompt              {"prompt": <comfy graph>} -> {"prompt_id": ...}
  GET  /history/<id>        -> {id: {"outputs": {"8": {"images": [...]}}}}
  GET  /queue               -> {"queue_running": [...], "queue_pending": [...]}
  GET  /view?filename=...   -> PNG bytes
  GET  /object_info/<node>  -> model choices for the AI Fill dialog
  POST /api/jobs/<id>/cancel, POST /queue {"delete": [id]}

This bridge parses the graph, extracts the instruction prompt and the
uploaded images, and hands the job to a backend. For AI instructions the
editor sends the WHOLE photo as the input (scaled so the long side is at
most 2048, or 1024 in fast mode -- never cropped), an optional reference
image (node "30", wired as "reference_image"), a mask image (node "31",
wired as "mask_image", uploaded as photocraft-mask-<seed>.png; white =
the only area that may change), and job context (node "32",
MuseJobMeta: document size, input size/scale, selection bounds in both
document and input coordinates), which lands in request.json as
"context":

  MUSE_BRIDGE_BACKEND=echo    return the input image unchanged (plumbing test)
  MUSE_BRIDGE_BACKEND=folder  write jobs/<id>/request.json + input.png
                              (+ reference.png / mask.png when present) and
                              wait for jobs/<id>/result.png to appear
                              (a Muse agent / human fulfils the job)
  MUSE_BRIDGE_BACKEND=cmd     run $MUSE_BRIDGE_CMD with env JOB_DIR,
                              INPUT_PNG, PROMPT, REFERENCE_PNG, MASK_PNG;
                              it must write $JOB_DIR/result.png

The result PNG must have exactly the same dimensions as the input;
R10 rejects anything else and composites it into the selection itself.
Agents can fetch job images over GET /muse/jobs/<id>/input.png,
.../reference.png and .../mask.png.

Chat endpoints (legacy; the editor chat panel was removed in v0.1.12-dev
-- the user instructs the agent in their main chat with it, and the agent
then checks this queue; there is no polling. The endpoints stay for
compatibility but no editor UI reaches them):
  GET  /muse/ping           -> {"ok": true, "service": "muse-bridge", "chat": true}
  POST /muse/chat           {"message": str, "context": {...}} -> {"id", "state": "pending"}
  GET  /muse/chat/<id>      -> {"id", "state": pending|done, "reply": str|null}
  GET  /muse/chat           -> {"messages": [pending requests]}   (for Muse)
  POST /muse/chat/<id>/claim
  POST /muse/chat/<id>/reply  {"reply": str} or plain text body
Chat requests live in chat/<id>/request.json; the reply lands in
chat/<id>/reply.txt. With backend=echo the bridge answers immediately.

Connected agent (which agent is serving the queue; shown in the
editor's bridge status chip):
  POST /muse/agent/register    {"name": str, "kind": str?} -> {"ok", "agent"}
                               Registering replaces any previous agent,
                               which is how the user switches agents.
  GET  /muse/agent             -> {"agent": {...}|null}
  POST /muse/agent/disconnect  -> {"ok": true, "disconnected": name|null}
Claiming a job/chat also registers the agent: send {"agent": "name"} in
the claim body or an X-Agent-Name header. After a disconnect, claims from
that same name are refused (403) so the old agent stops; an explicit
register (or a claim under a different name) connects again / switches.
The current agent is persisted in agent.json next to this script and is
also included in the /muse/ping response.
"""
import hmac
import ipaddress
import json
import os
import re
import subprocess
import sys
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlparse, parse_qs

ROOT = Path(__file__).resolve().parent
JOBS = ROOT / "jobs"
CHAT = ROOT / "chat"
UPLOADS = ROOT / "uploads"
BACKEND = os.environ.get("MUSE_BRIDGE_BACKEND", "folder")
PORT = int(os.environ.get("MUSE_BRIDGE_PORT", "8188"))
HOST = os.environ.get("MUSE_BRIDGE_HOST", "127.0.0.1")
TOKEN = os.environ.get("MUSE_BRIDGE_TOKEN", "")

jobs = {}          # id -> {"state": pending|running|done|error, "result": Path, "error": str}
lock = threading.Lock()

AGENT_FILE = ROOT / "agent.json"
# {"agent": {"name", "kind", "registered_at", "last_seen"} | None,
#  "disconnected": name | None}  -- last disconnected name; its claims are
# refused until it (or another agent) registers again.
_agent_state = None


def _agent_load():
    global _agent_state
    if _agent_state is None:
        try:
            _agent_state = json.loads(AGENT_FILE.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            _agent_state = {}
        _agent_state.setdefault("agent", None)
        _agent_state.setdefault("disconnected", None)
    return _agent_state


def _agent_save():
    try:
        AGENT_FILE.write_text(json.dumps(_agent_state, ensure_ascii=False),
                              encoding="utf-8")
    except OSError:
        pass


def agent_current():
    with lock:
        agent = _agent_load()["agent"]
        return dict(agent) if agent else None


def agent_register(name, kind=""):
    """Connect `name` as the serving agent, replacing any previous one."""
    name = str(name or "").strip()[:80]
    if not name:
        return None
    with lock:
        state = _agent_load()
        previous = state["agent"]["name"] if state["agent"] else None
        now = time.time()
        state["agent"] = {"name": name, "kind": str(kind or "").strip()[:40],
                          "registered_at": now, "last_seen": now}
        state["disconnected"] = None
        _agent_save()
        return {"agent": dict(state["agent"]), "replaced": previous
                if previous and previous != name else None}


def agent_disconnect():
    with lock:
        state = _agent_load()
        name = state["agent"]["name"] if state["agent"] else None
        if name:
            state["disconnected"] = name
        state["agent"] = None
        _agent_save()
        return name


def agent_touch(name):
    """Record activity from an agent claim/poll.

    Returns False when this name was disconnected by the user and has not
    registered again, so the caller can refuse the claim. A claim under a
    new name registers (switches to) that agent; an unnamed claim keeps
    the current agent and only refreshes last_seen.
    """
    name = str(name or "").strip()[:80]
    with lock:
        state = _agent_load()
        current = state["agent"]
        if name and current is None and state["disconnected"] == name:
            return False
        if name and (current is None or current["name"] != name):
            now = time.time()
            state["agent"] = {"name": name, "kind": "",
                              "registered_at": now, "last_seen": now}
            state["disconnected"] = None
        elif current is not None:
            current["last_seen"] = time.time()
        else:
            return True  # unnamed claim, nobody registered yet
        _agent_save()
        return True


# Access control (v0.1, kept when chat endpoints were added in v0.2).
# The bridge binds 0.0.0.0 so Muse can reach it over Tailscale, but that
# must not expose job images/prompts to the LAN:
#   ComfyUI endpoints (editor)  -> loopback only
#   /muse/* endpoints           -> loopback or Tailscale CGNAT/ULA,
#                                  plus X-Muse-Token when a token is set
# The editor posts from loopback, so it passes.
TAILNETS = [ipaddress.ip_network("100.64.0.0/10"),
            ipaddress.ip_network("fd7a:115c:a1e0::/48")]


def _addr(ip):
    try:
        addr = ipaddress.ip_address(ip)
    except ValueError:
        return None
    if isinstance(addr, ipaddress.IPv6Address) and addr.ipv4_mapped:
        addr = addr.ipv4_mapped
    return addr


def allowed(ip, path, token_header=""):
    addr = _addr(ip)
    if addr is None:
        return False
    if path.startswith("/muse/"):
        if not (addr.is_loopback or any(addr in net for net in TAILNETS)):
            return False
        # A token, when set, gates the agent side only; the editor's own
        # loopback chat posts carry no token and must keep working.
        if TOKEN and not addr.is_loopback and not hmac.compare_digest(
                token_header or "", TOKEN):
            return False
        return True
    return addr.is_loopback

# Model names R10's dialog accepts; the bridge advertises these so the
# dialog works without any real GGUF files on disk.
FAKE_UNETS = ["qwen-image-edit-2511-muse-bridge.gguf",
              "qwen-image-2.1-muse-bridge.gguf",
              "flux-2-klein-4b-muse-bridge.gguf"]


def extract(graph):
    """Pull (prompt, {"input": name|None, "reference": ..., "mask": ...},
    context|None) out of a ComfyUI graph. Context comes from the
    MuseJobMeta node ("32") the editor adds for whole-photo jobs.

    Roles are resolved, in order of confidence, from:
      1. wiring keys on any node: "mask_image" / "reference_image" /
         "image" (etc.) pointing at a LoadImage node, e.g. node "3"
         inputs {"mask_image": ["31", 0], "reference_image": ["30", 0]}
      2. well-known LoadImage node ids: "30" = reference, "31" = mask
      3. upload filenames: photocraft-mask-*.png, *reference*.png
      4. legacy fallback: remaining LoadImages in graph order fill
         input, then reference, then mask (the pre-mask convention was
         first image = input, second = reference, no mask at all)
    """
    prompt = ""
    context = None
    load_images = {}   # node id (str) -> uploaded filename, in graph order
    for node_id, node in graph.items():
        if not isinstance(node, dict):
            continue
        inputs = node.get("inputs", {})
        if not isinstance(inputs, dict):
            continue
        if node.get("class_type") in ("LoadImage", "LoadImageMask") \
                and isinstance(inputs.get("image"), str):
            load_images[str(node_id)] = inputs["image"]
        if node.get("class_type") == "MuseJobMeta" and isinstance(inputs, dict):
            context = inputs
        for key in ("prompt", "text", "instruction"):
            val = inputs.get(key)
            if isinstance(val, str) and val.strip() and len(val) > len(prompt):
                prompt = val

    roles = {"input": None, "reference": None, "mask": None}
    assigned = set()   # node ids already claimed for a role

    def claim(role, node_id):
        node_id = str(node_id)
        if roles[role] is None and node_id in load_images \
                and node_id not in assigned:
            roles[role] = load_images[node_id]
            assigned.add(node_id)

    # 1. Wiring keys: ["<node id>", <output index>] references.
    key_roles = (("mask_image", "mask"), ("mask", "mask"),
                 ("reference_image", "reference"),
                 ("reference", "reference"), ("ref_image", "reference"),
                 ("input_image", "input"), ("context_image", "input"),
                 ("source_image", "input"), ("image", "input"))
    for node in graph.values():
        if not isinstance(node, dict):
            continue
        inputs = node.get("inputs", {})
        if not isinstance(inputs, dict) \
                or node.get("class_type") in ("LoadImage", "LoadImageMask"):
            continue
        for key, role in key_roles:
            val = inputs.get(key)
            if isinstance(val, (list, tuple)) and val:
                claim(role, val[0])

    # 2. Well-known node ids.
    claim("reference", "30")
    claim("mask", "31")

    # 3. Upload filenames.
    for node_id, name in load_images.items():
        lowered = Path(name).name.lower()
        if "mask" in lowered:
            claim("mask", node_id)
        elif "reference" in lowered or lowered.startswith("photocraft-ref"):
            claim("reference", node_id)

    # 4. Legacy order fallback for whatever is still unclaimed.
    for node_id in load_images:
        if node_id in assigned:
            continue
        for role in ("input", "reference", "mask"):
            if roles[role] is None:
                claim(role, node_id)
                break

    return prompt, roles, context


def run_job(job_id, graph):
    prompt, roles, context = extract(graph)
    job_dir = JOBS / job_id
    job_dir.mkdir(parents=True, exist_ok=True)
    input_png = UPLOADS / roles["input"] if roles["input"] else None
    reference_png = UPLOADS / roles["reference"] if roles["reference"] else None
    mask_png = UPLOADS / roles["mask"] if roles["mask"] else None
    if context and context.get("kind") == "whole_photo":
        note = ("input.png is the WHOLE photo (scaled down if large; see "
                "context.input.scale), not a crop. mask.png is the same "
                "size: white is the only area you may change, and "
                "context.selection_bounds / selection_bounds_in_input "
                "give that area's coordinates. Use the whole photo as "
                "context (lighting, color, composition, faces and forms "
                "outside the mask must not deform), fit the edit inside "
                "the mask so nothing is cut off at its boundary, and "
                "keep every pixel outside the mask exactly as the "
                "original. The editor composites only inside the "
                "selection as a new layer. The result must have exactly "
                "the same dimensions as input.png. Write the result to "
                "result.png in this folder.")
    elif mask_png:
        note = ("input.png is the context image. Look at the whole "
                "context (lighting, color, composition) and edit "
                "following the prompt, but change only inside the white "
                "area of mask.png. Keep pixels outside the mask exactly "
                "as the original. The result must have exactly the same "
                "dimensions as input.png. Write the result to "
                "result.png in this folder.")
    else:
        note = ("Edit input.png following the prompt. Keep the exact same "
                "dimensions. Write the result to result.png in this folder.")
    request = {
        "id": job_id,
        "prompt": prompt,
        "input": str(input_png) if input_png else None,
        "reference": str(reference_png) if reference_png else None,
        "mask": str(mask_png) if mask_png else None,
        "context": context,
        "created": time.time(),
        "note": note,
    }
    (job_dir / "request.json").write_text(json.dumps(request, ensure_ascii=False, indent=2))
    if input_png and input_png.exists():
        (job_dir / "input.png").write_bytes(input_png.read_bytes())
    if reference_png and reference_png.exists():
        (job_dir / "reference.png").write_bytes(reference_png.read_bytes())
    if mask_png and mask_png.exists():
        (job_dir / "mask.png").write_bytes(mask_png.read_bytes())
    print(f"[bridge] job {job_id}: {prompt[:100]!r} images={roles}", flush=True)
    try:
        if BACKEND == "echo":
            (job_dir / "result.png").write_bytes((job_dir / "input.png").read_bytes())
        elif BACKEND == "cmd":
            env = dict(os.environ, JOB_DIR=str(job_dir),
                       INPUT_PNG=str(job_dir / "input.png"),
                       PROMPT=prompt,
                       REFERENCE_PNG=str(job_dir / "reference.png"),
                       MASK_PNG=str(job_dir / "mask.png"))
            subprocess.run(os.environ["MUSE_BRIDGE_CMD"], shell=True, env=env,
                           timeout=900, check=True)
        else:  # folder: wait for an agent/human to drop result.png
            deadline = time.time() + 1800
            while time.time() < deadline:
                if (job_dir / "result.png").exists():
                    break
                with lock:
                    if jobs.get(job_id, {}).get("state") == "cancelled":
                        return
                time.sleep(1)
            else:
                raise TimeoutError("no result.png within 30 minutes")
        if not (job_dir / "result.png").exists():
            raise RuntimeError("backend finished without result.png")
        with lock:
            jobs[job_id] = {"state": "done", "result": job_dir / "result.png"}
        print(f"[bridge] job {job_id} done", flush=True)
    except Exception as exc:  # noqa: BLE001
        with lock:
            jobs[job_id] = {"state": "error", "error": str(exc)}
        print(f"[bridge] job {job_id} error: {exc}", flush=True)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def send_json(self, obj, code=200):
        body = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def agent_name(self, body=b""):
        name = self.headers.get("X-Agent-Name", "").strip()
        if name:
            return name
        try:
            payload = json.loads(body or b"{}")
        except ValueError:
            return ""
        if isinstance(payload, dict):
            return str(payload.get("agent") or payload.get("name") or "")
        return ""

    def authorize(self, path):
        if allowed(self.client_address[0], path,
                   self.headers.get("X-Muse-Token", "")):
            return True
        self.send_json({"error": "forbidden"}, 403)
        return False

    def do_GET(self):
        url = urlparse(self.path)
        path = url.path
        if not self.authorize(path):
            return
        if path.startswith("/object_info/"):
            node = path.rsplit("/", 1)[-1]
            key = {"UnetLoaderGGUF": "unet_name", "GGUFLoaderKJ": "model_name",
                   "LoraLoaderModelOnly": "lora_name"}.get(node, "name")
            values = FAKE_UNETS if "Loader" in node and "Lora" not in node else []
            return self.send_json({node: {"input": {"required": {key: [values]}}}})
        if path == "/queue":
            with lock:
                running = [[0, jid] for jid, j in jobs.items() if j["state"] == "running"]
            return self.send_json({"queue_running": running, "queue_pending": []})
        if path.startswith("/history/"):
            job_id = path.rsplit("/", 1)[-1]
            with lock:
                job = jobs.get(job_id)
            if not job or job["state"] == "running":
                return self.send_json({})
            if job["state"] == "error":
                return self.send_json({job_id: {"outputs": {}, "status": {
                    "messages": [["execution_error",
                                  {"exception_message": job["error"]}]]}}})
            return self.send_json({job_id: {"outputs": {"8": {"images": [
                {"filename": f"{job_id}.png", "subfolder": "", "type": "temp"}]}},
                "status": {"messages": []}}})
        if path == "/view":
            name = parse_qs(url.query).get("filename", [""])[0]
            job_id = Path(name).stem
            result = JOBS / job_id / "result.png"
            if result.exists():
                body = result.read_bytes()
                self.send_response(200)
                self.send_header("Content-Type", "image/png")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            return self.send_json({"error": "not found"}, 404)
        if path == "/muse/ping":
            return self.send_json({"ok": True, "service": "muse-bridge",
                                   "chat": True, "agent": agent_current()})
        if path == "/muse/agent":
            return self.send_json({"agent": agent_current()})
        if path == "/muse/chat":
            pending = []
            for d in sorted(CHAT.iterdir()) if CHAT.exists() else []:
                req = d / "request.json"
                if req.exists() and not (d / "reply.txt").exists() and not (d / "claimed.json").exists():
                    pending.append(json.loads(req.read_text()))
            return self.send_json({"messages": pending})
        m = re.match(r"^/muse/chat/([0-9a-f-]+)$", path)
        if m:
            d = CHAT / m.group(1)
            if not (d / "request.json").exists():
                return self.send_json({"error": "not found"}, 404)
            reply_file = d / "reply.txt"
            if reply_file.exists():
                return self.send_json({"id": m.group(1), "state": "done",
                                       "reply": reply_file.read_text(encoding="utf-8")})
            return self.send_json({"id": m.group(1), "state": "pending", "reply": None})
        if path == "/muse/jobs":
            pending = []
            for d in sorted(JOBS.iterdir()) if JOBS.exists() else []:
                req = d / "request.json"
                if req.exists() and not (d / "result.png").exists() and not (d / "claimed.json").exists():
                    pending.append(json.loads(req.read_text()))
            return self.send_json({"jobs": pending})
        m = re.match(r"^/muse/jobs/([0-9a-f-]+)/(input|reference|mask)\.png$", path)
        if m:
            f = JOBS / m.group(1) / f"{m.group(2)}.png"
            if f.exists():
                body = f.read_bytes()
                self.send_response(200)
                self.send_header("Content-Type", "image/png")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            return self.send_json({"error": "not found"}, 404)
        return self.send_json({"error": "unknown path"}, 404)

    def do_POST(self):
        url = urlparse(self.path)
        if not self.authorize(url.path):
            return
        length = int(self.headers.get("Content-Length", 0))
        body = self.rfile.read(length) if length else b""
        if url.path == "/upload/image":
            match = re.search(rb'filename="([^"]+)"', body)
            name = Path(match.group(1).decode()).name if match else f"{uuid.uuid4()}.png"
            start = body.find(b"\r\n\r\n") + 4
            end = body.rfind(b"\r\n--")
            UPLOADS.mkdir(parents=True, exist_ok=True)
            (UPLOADS / name).write_bytes(body[start:end])
            return self.send_json({"name": name, "subfolder": "", "type": "input"})
        if url.path == "/prompt":
            graph = json.loads(body).get("prompt", {})
            job_id = str(uuid.uuid4())
            with lock:
                jobs[job_id] = {"state": "running"}
            threading.Thread(target=run_job, args=(job_id, graph), daemon=True).start()
            return self.send_json({"prompt_id": job_id, "number": 0, "node_errors": {}})
        if url.path.startswith("/api/jobs/") and url.path.endswith("/cancel"):
            job_id = url.path.split("/")[3]
            with lock:
                if job_id in jobs:
                    jobs[job_id] = {"state": "cancelled"}
            return self.send_json({"cancelled": True})
        if url.path == "/muse/agent/register":
            try:
                payload = json.loads(body or b"{}")
            except json.JSONDecodeError:
                return self.send_json({"error": "bad json"}, 400)
            result = agent_register(payload.get("name") or payload.get("agent"),
                                    payload.get("kind", ""))
            if result is None:
                return self.send_json({"error": "name required"}, 400)
            print(f"[bridge] agent registered: {result['agent']['name']!r}"
                  f" replaced={result['replaced']!r}", flush=True)
            return self.send_json({"ok": True, **result})
        if url.path == "/muse/agent/disconnect":
            name = agent_disconnect()
            print(f"[bridge] agent disconnected: {name!r}", flush=True)
            return self.send_json({"ok": True, "disconnected": name,
                                   "agent": None})
        if url.path == "/muse/chat":
            try:
                payload = json.loads(body or b"{}")
            except json.JSONDecodeError:
                return self.send_json({"error": "bad json"}, 400)
            message = str(payload.get("message", "")).strip()
            if not message:
                return self.send_json({"error": "message required"}, 400)
            chat_id = str(uuid.uuid4())
            chat_dir = CHAT / chat_id
            chat_dir.mkdir(parents=True, exist_ok=True)
            request = {"id": chat_id, "message": message,
                       "context": payload.get("context") or {},
                       "created": time.time(),
                       "note": "Legacy chat endpoint; the editor has no chat UI. "
                               "POST the reply text to /muse/chat/<id>/reply."}
            (chat_dir / "request.json").write_text(
                json.dumps(request, ensure_ascii=False, indent=2))
            print(f"[bridge] chat {chat_id}: {message[:100]!r}", flush=True)
            if BACKEND == "echo":
                (chat_dir / "reply.txt").write_text(
                    f"(echo) {message}", encoding="utf-8")
            return self.send_json({"id": chat_id, "state": "pending"})
        m = re.match(r"^/muse/chat/([0-9a-f-]+)/(claim|reply)$", url.path)
        if m:
            chat_dir = CHAT / m.group(1)
            if not (chat_dir / "request.json").exists():
                return self.send_json({"error": "not found"}, 404)
            if m.group(2) == "claim":
                name = self.agent_name(body)
                if not agent_touch(name):
                    return self.send_json(
                        {"error": "agent disconnected by user; "
                                  "register again to reconnect"}, 403)
                (chat_dir / "claimed.json").write_text(json.dumps(
                    {"at": time.time(), "agent": name or None}))
            else:
                text = body.decode("utf-8", "replace")
                try:
                    parsed = json.loads(text)
                    if isinstance(parsed, dict) and "reply" in parsed:
                        text = str(parsed["reply"])
                except json.JSONDecodeError:
                    pass
                (chat_dir / "reply.txt").write_text(text, encoding="utf-8")
            return self.send_json({"ok": True})
        m = re.match(r"^/muse/jobs/([0-9a-f-]+)/(claim|result)$", url.path)
        if m:
            job_dir = JOBS / m.group(1)
            job_dir.mkdir(parents=True, exist_ok=True)
            if m.group(2) == "claim":
                name = self.agent_name(body)
                if not agent_touch(name):
                    return self.send_json(
                        {"error": "agent disconnected by user; "
                                  "register again to reconnect"}, 403)
                (job_dir / "claimed.json").write_text(json.dumps(
                    {"at": time.time(), "agent": name or None}))
            else:
                (job_dir / "result.png").write_bytes(body)
            return self.send_json({"ok": True})
        if url.path == "/queue":
            for job_id in json.loads(body or b"{}").get("delete", []):
                with lock:
                    if job_id in jobs:
                        jobs[job_id] = {"state": "cancelled"}
            return self.send_json({})
        return self.send_json({"error": "unknown path"}, 404)


if __name__ == "__main__":
    JOBS.mkdir(exist_ok=True)
    CHAT.mkdir(exist_ok=True)
    UPLOADS.mkdir(exist_ok=True)
    print(f"[bridge] Muse bridge on {HOST}:{PORT}, backend={BACKEND}", flush=True)
    try:
        server = ThreadingHTTPServer((HOST, PORT), Handler)
    except OSError as exc:
        print(f"[bridge] 포트 {PORT}를 열 수 없어요: {exc}", flush=True)
        print("[bridge] ComfyUI가 같은 포트를 쓰고 있으면 먼저 종료하고 "
              "다시 실행해주세요. (편집기 AI 작업은 이 브리지에 붙어야 해요)",
              flush=True)
        raise SystemExit(1)
    server.serve_forever()
