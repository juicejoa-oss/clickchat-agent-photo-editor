#!/usr/bin/env python3
"""PhotoJanMang 에이전트 처리기.

편집기는 지목만 inbox에 남긴다. 에이전트(뮤즈)가 채팅 지시를 받아 이
스크립트로 ComfyUI를 돌린다: 사진 수정은 Ideogram 4.6 Dev, 빈 캔버스
생성은 Krea 2 Turbo, 회전·확장은 Ideogram 4.6 Dev + Outpaint LoRA.
결과는 output/<id>/result.png + result.json으로 남기고, 진행 상태는
output/<id>/status.json에 기록한다. 편집기의 "결과 가져오기"가
result.json의 layerName으로 레이어를 만든다.

사용 예:
  # 지시를 받으면 먼저 claim해 지시 큐에 기록한다 (최신 지목).
  # 뒤 지시가 와도 앞 지시가 대체되지 않고 순서대로 처리된다.
  photojanmang-agent.py --exchange D:\\muse1\\photojanmang --claim \
      --prompt "Add red-tinted sunglasses over her eyes" --label "선글라스"
  # SSH 명령줄에서 한국어가 깨질 수 있으면 UTF-8 base64로 넘긴다.
  # (프롬프트에 "야호!" 같은 한국어 문구가 들어갈 때 특히)
  photojanmang-agent.py --claim --prompt-b64 <base64> --label-b64 <base64>
  # 기본 claim 가드: 24시간 넘은 옛 지목과 character_sheet 지목은
  # 집지 않는다. 옛 지목은 --job, 캐릭터시트는 --kind character_sheet를
  # 명시할 때만 claim된다. 집을 새 지목이 없으면 큐에 실패 항목을
  # 남기지 않고 "no new mark" 오류로 끝난다.
  # 기록된 지시를 큐 순서대로 하나씩 처리한다
  photojanmang-agent.py --process-queue
  # 다른 후보 뽑기 (시드 변경 재시도, 같은 output 폴더를 덮어쓰되
  # 재시도가 실패하면 이전 후보를 되돌린다)
  photojanmang-agent.py --job mark-... --retry
  # 회전·확장 아웃페인팅 (지목 job.json의 mode/pad/rotateDegrees도 읽는다)
  photojanmang-agent.py --job mark-... --mode outpaint --pad 256,0,256,0 \
      --prompt "Continue the beach and sky into the new area"

프롬프트는 에이전트가 영어로 다듬어 넣는다. 편집기에는 입력창이 없다.
같은 지목은 두 번 처리하지 않는다: 잠금 파일 + 상태 전이로 막고,
다시 뽑으려면 --retry를 명시해야 한다.
"""
import argparse, base64, json, math, os, socket, struct, subprocess, sys
import threading, time, urllib.error, urllib.parse, urllib.request, uuid, zlib
from pathlib import Path

COMFY = os.environ.get("PHOTOJANMANG_COMFY", "http://127.0.0.1:8188")
# ComfyUI 실행 명령 (꺼져 있으면 창 없이 켠다). 예: PHOTOJANMANG_COMFY_CMD=
# "D:\\ComfyUI\\python_embeded\\python.exe D:\\ComfyUI\\main.py --port 8188"
COMFY_CMD = os.environ.get("PHOTOJANMANG_COMFY_CMD", "")


class Cancelled(Exception):
    pass


def comfy_alive():
    try:
        req = urllib.request.Request(COMFY + "/system_stats")
        with urllib.request.urlopen(req, timeout=3) as r:
            return r.status == 200
    except Exception:
        return False


def ensure_comfy(status=None):
    """꺼져 있으면 콘솔 창 없이 켜고 응답할 때까지 기다린다 (속도·상주).
    한 번 켜지면 끄지 않는다: 모델이 상주해 다음 작업이 빠르다."""
    if comfy_alive():
        return True
    if not COMFY_CMD:
        return False
    if status:
        status.update(state="working", percent=2, stage="starting ComfyUI (hidden)")
    kwargs = {}
    if os.name == "nt":
        # CREATE_NO_WINDOW: 사용자 화면에 콘솔 창을 띄우지 않는다.
        kwargs["creationflags"] = 0x08000000
    else:
        kwargs["start_new_session"] = True
    subprocess.Popen(COMFY_CMD, shell=True, stdin=subprocess.DEVNULL,
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, **kwargs)
    for _ in range(120):
        if comfy_alive():
            return True
        time.sleep(2)
    return False
MODELS = {
    "krea_model": r"krea2\krea2_turbo_fp8_scaled.safetensors",
    "krea_clip": "qwen3vl_4b_fp8_scaled.safetensors",
    "krea_vae": "qwen_image_vae.safetensors",
    "ideogram_model": r"ideogram\ideogram_4.6_int8_convrot.safetensors",
    "ideogram_clip": r"qwen2.1\qwen3vl_8b_int8_convrot.safetensors",
    "ideogram_vae": r"ideogram\flux2-vae.safetensors",
    "ideogram_magic_lora": r"ideogram\qwen3vl_8b_ideogram_4.6_magic_prompt_lora_bf16.safetensors",
    "ideogram_keep_words_lora": r"ideogram\qwen3vl_8b_ideogram_4.6_magic_prompt_keep_words_bf16.safetensors",
    # Rotate+Outpaint 워크플로(AusBoss)의 Outpaint LoRA. PC D:\models 아래
    # ideogram 폴더에 둔 것으로 가정한다. 다르면 --outpaint-lora로 넘긴다.
    "ideogram_outpaint_lora": r"ideogram\ideogram-4.6-dev-outpaint.safetensors",
    "minimax_model": "minimax_h3_image_pruned_int8_convrot.safetensors",
    "minimax_clip": "qwen3vl_32b_minimax_h3_int8_convrot.safetensors",
    # Comfy settings에서 고르는 MiniMax 텍스트 인코더 w4a8 (더 빠름).
    "minimax_clip_w4a8": r"minimax\qwen3vl_32b_minimax_h3-w4a8_convrot.safetensors",
    "minimax_vae": "ostris_h3_image_vae_fp16.safetensors",
    # 캐릭터시트 워크플로(AusBoss) 기본 VAE. 편집 경로의 Ostris VAE와 다르다.
    "minimax_character_vae": "minimax_h3_image_vae_fp16.safetensors",
    # MiniMax Fast(2스텝 pDMD) LoRA. PC D:\models\loras\minimax_image에 있다.
    "minimax_fast_lora": r"minimax_image\minimax_h3_pdmd_2nfe_comfyui.safetensors",
    "ideogram_dmd_lora": r"ideogram\ideogram-4.6-dev-dmd2-2steps.safetensors",
    "ideogram_skin_lora": r"ideogram\ideogram-4.6-dev-skin-texture.safetensors",
    "seedvr_model": r"seedvr\seedvr2_3b_int8_convrot.safetensors",
    "seedvr_vae": r"seedvr\seedvr2_ema_vae_fp16.safetensors",
}
OUTPAINT_PROMPT = ("Outpaint the image: replace the solid gray areas with a "
                   "seamless continuation of the scene, keeping the existing "
                   "picture unchanged.")
REFERENCE_FILES = ("reference.png", "reference-1.png", "reference1.png",
                   "ref.png", "picture2.png", "reference.jpg", "reference.jpeg")


def now_ms():
    return int(time.time() * 1000)


def read_json(path):
    try:
        return json.loads(Path(path).read_text(encoding="utf-8-sig"))
    except Exception:
        return None


def write_json_atomic(path, obj):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f".{path.name}.{os.getpid()}.tmp")
    tmp.write_text(json.dumps(obj, ensure_ascii=False, indent=2), encoding="utf-8")
    os.replace(tmp, path)


def layer_name(instruction, label=""):
    """결과 레이어 이름: 짧은 한국어 라벨(label)을 쓴다.

    영어 프롬프트 앞부분이 이름이 되면 탭·레이어 목록이 길어져
    사용자가 지적한 이름 길이 문제가 반복된다. 라벨이 없으면 지시를
    24자까지만 쓴다 (호출 쪽에서 라벨을 요구한다).
    """
    text = " ".join((label or instruction or "").split()).strip()
    if not text:
        return "뮤즈 결과"
    if len(text) > 24:
        text = text[:23].rstrip() + "…"
    return text


# ── 지시 큐 ─────────────────────────────────────────────────────────────────
# 지목은 폴더에 쌓이고 지시는 채팅으로 따로 온다. 어느 지시가 어느
# 지목인지 기록이 없으면, 지시를 겹쳐 받을 때 앞 지시가 뒤 지시로
# 대체돼 사라진다 (2026-12-20 실기: 글씨 지시가 티셔츠 지시에 먹힘).
# claim 순간 "이 지시 = 이 지목"을 큐 파일에 순서대로 기록하고,
# 처리는 큐 순서대로 하나씩만 한다. 처리 중 새 지시가 claim되면
# 큐 뒤에 붙어, 앞 작업이 끝난 뒤 같은 처리 루프가 이어서 집어간다.

QUEUE_FILE = "instruction-queue.json"
QUEUE_LOCK_STALE_MS = 60 * 60 * 1000


def _queue_lock(exchange, name=".instruction-queue.lock"):
    """큐 파일 갱신용 짧은 잠금. (token, path) 또는 (None, path)."""
    exchange.mkdir(parents=True, exist_ok=True)
    lock = exchange / name
    token = uuid.uuid4().hex
    for _ in range(50):
        try:
            fd = os.open(lock, os.O_CREAT | os.O_EXCL | os.O_WRONLY)
            with os.fdopen(fd, "w") as f:
                json.dump({"token": token, "pid": os.getpid(),
                           "startedAtMs": now_ms()}, f)
            return token, lock
        except FileExistsError:
            info = read_json(lock) or {}
            started = info.get("startedAtMs") or 0
            if started and now_ms() - started > QUEUE_LOCK_STALE_MS:
                lock.unlink(missing_ok=True)
                continue
            time.sleep(0.1)
    return None, lock


def _queue_unlock(lock, token):
    info = read_json(lock)
    if token and info and info.get("token") == token:
        lock.unlink(missing_ok=True)


def load_instruction_queue(exchange):
    data = read_json(exchange / QUEUE_FILE)
    if isinstance(data, dict) and isinstance(data.get("entries"), list):
        return data
    return {"nextSeq": 1, "entries": []}


def enqueue_instruction(exchange, job_id, instruction, label, retry=False,
                        agent_name="일먕이"):
    """지시를 큐 뒤에 기록한다. 같은 지목·같은 지시가 이미 대기/처리
    중이면 새 항목을 만들지 않고 기존 항목을 돌려준다 (중복 claim 방지)."""
    token, lock = _queue_lock(exchange)
    if token is None:
        raise JobError("instruction queue is busy; try again in a moment")
    try:
        queue = load_instruction_queue(exchange)
        for entry in queue["entries"]:
            if entry.get("jobId") == job_id \
                    and entry.get("instruction") == instruction \
                    and entry.get("state") in ("queued", "working"):
                return entry
        seq = int(queue.get("nextSeq") or 1)
        queue["nextSeq"] = seq + 1
        entry = {"seq": seq, "jobId": job_id, "instruction": instruction,
                 "label": label, "retry": bool(retry), "state": "queued",
                 "agentName": agent_name, "enqueuedAtMs": now_ms(),
                 "error": None}
        queue["entries"].append(entry)
        # 끝난 항목은 최근 50개만 남긴다 (기록은 job.json에도 있다).
        finished = [e for e in queue["entries"]
                    if e.get("state") in ("done", "failed", "cancelled")]
        if len(finished) > 50:
            drop = {id(e) for e in finished[:-50]}
            queue["entries"] = [e for e in queue["entries"]
                                if id(e) not in drop]
        write_json_atomic(exchange / QUEUE_FILE, queue)
        return entry
    finally:
        _queue_unlock(lock, token)


def update_queue_entry(exchange, seq, state, error=None):
    token, lock = _queue_lock(exchange)
    if token is None:
        return
    try:
        queue = load_instruction_queue(exchange)
        for entry in queue["entries"]:
            if entry.get("seq") == seq:
                entry["state"] = state
                entry["error"] = error
                entry["updatedAtMs"] = now_ms()
        write_json_atomic(exchange / QUEUE_FILE, queue)
    finally:
        _queue_unlock(lock, token)


def queued_entries(exchange):
    queue = load_instruction_queue(exchange)
    return sorted((e for e in queue["entries"]
                   if e.get("state") == "queued"),
                  key=lambda e: e.get("seq") or 0)


def validate_editor_job(job_dir, meta):
    """편집기가 만든 지목만 처리한다.

    지목이 없는데 에이전트가 가짜 지목 폴더를 만들어 추측 좌표로
    처리하는 일을 막는다 (2026-12-20 실기). 편집기 지목은 input.png와
    mask.png, 문서 정보와 생성 시각을 항상 들고 있다.
    """
    job_id = meta.get("id") or job_dir.name
    if not (job_dir / "input.png").is_file() \
            or not (job_dir / "mask.png").is_file():
        raise JobError(
            f"job {job_id} has no input.png/mask.png: it is not an "
            "editor mark. Ask the user to mark an area in PhotoJanMang "
            "instead of inventing a mark folder.")
    if not meta.get("documentName") or not meta.get("createdAtMs") \
            or not isinstance(meta.get("bounds"), list):
        raise JobError(
            f"job {job_id} lacks editor mark fields "
            "(documentName/createdAtMs/bounds); refusing to process a "
            "hand-made mark. Ask the user to mark it in the editor.")


def png_size(data):
    if len(data) >= 24 and data[:8] == b"\x89PNG\r\n\x1a\n":
        return struct.unpack(">II", data[16:24])
    return None


# ── 상태 파일 ────────────────────────────────────────────────────────────────

class Status:
    """output/<id>/status.json. 편집기가 폴링해 진행률·실패 이유를 보여준다."""

    def __init__(self, out_dir, job_id, extra=None, mirrors=()):
        # 정본은 output/<id>/status.json, 편집기 규격대로 inbox/<id>에도
        # 같은 내용을 미러링한다. progressPercent/message가 표시용 필드다.
        self.paths = [Path(out_dir) / "status.json"] + [Path(m) for m in mirrors]
        self.fields = {"id": job_id, "state": "queued", "percent": 0,
                       "progressPercent": 0, "stage": "queued",
                       "message": "Queued", "error": None,
                       "startedAtMs": now_ms(), "updatedAtMs": now_ms()}
        if extra:
            self.fields.update(extra)
        self._lock = threading.Lock()
        self.write()

    def write(self):
        self.fields["updatedAtMs"] = now_ms()
        self.fields["progressPercent"] = self.fields["percent"]
        self.fields["message"] = self.fields["stage"]
        for path in self.paths:
            try:
                write_json_atomic(path, self.fields)
            except OSError:
                pass  # 상태 기록 실패가 생성 자체를 막으면 안 된다

    _KEEP = object()

    def update(self, state=None, percent=None, stage=None, error=_KEEP):
        with self._lock:
            if state:
                self.fields["state"] = state
            if percent is not None:
                # 진행률은 뒤로 가지 않는다 (노드마다 0부터 다시 세므로).
                self.fields["percent"] = max(self.fields["percent"],
                                              max(0, min(100, int(round(percent)))))
            if stage:
                self.fields["stage"] = stage
            if error is not Status._KEEP:
                # error=None이면 지운다 (일시 오류 뒤 성공한 경우 등).
                self.fields["error"] = error
            self.write()


def claim_only(exchange, job_dir, meta, agent_name="일먕이",
               instruction="", label="", retry=False):
    """지시를 받은 순간 작업을 집어간다 (생성은 하지 않는다).

    편집기 파란 체크는 queued/working이 기록되는 순간 풀린다. 에이전트가
    참조 확인·프롬프트 준비로 몇 분을 쓰는 동안 체크가 남아 있으면
    사용자는 명령이 안 간 것으로 읽으므로, 채팅 지시를 받으면 다른
    확인보다 먼저 이것부터 실행한다. 재처리 지시(done/imported/failed)도
    같은 방식으로 queued로 바꿔 대기열에 보이게 한다.
    """
    job_id = meta["id"]
    validate_editor_job(job_dir, meta)
    if (job_dir / "cancel.json").is_file():
        raise JobError(f"job {job_id} was cancelled")
    state = meta.get("state", "marked")
    if state not in ("marked", "queued", "working", "done", "imported", "failed"):
        raise JobError(f"job {job_id} is '{state}' and cannot be claimed")
    now = now_ms()
    # 지시를 큐에 먼저 기록한다. 이 기록이 있어야 뒤 지시가 와도
    # 앞 지시가 대체되지 않고 순서대로 처리된다.
    entry = None
    if instruction.strip():
        entry = enqueue_instruction(exchange, job_id, instruction.strip(),
                                    label.strip(), retry=retry,
                                    agent_name=agent_name)
    waiting = queued_entries(exchange)
    position = next((i + 1 for i, e in enumerate(waiting)
                     if entry and e.get("seq") == entry.get("seq")), 1)
    meta = dict(meta)
    meta.update({"state": "queued", "claimedAtMs": now,
                 "claimedByName": agent_name, "error": None})
    if entry:
        meta.update({"instruction": entry["instruction"],
                     "label": entry["label"],
                     "queueSeq": entry["seq"]})
    write_json_atomic(job_dir / "job.json", meta)
    out_dir = exchange / "output" / job_id
    Status(out_dir, job_id,
           {"sourceJobId": job_id,
            "documentName": meta.get("documentName", ""),
            "queuePosition": position,
            "queueTotal": max(len(waiting), 1),
            "stage": f"Claimed by {agent_name}"},
           mirrors=[job_dir / "status.json"])
    return {"jobId": job_id, "state": "queued", "claimedAtMs": now,
            "queueSeq": entry.get("seq") if entry else None,
            "queuePosition": position, "queueTotal": max(len(waiting), 1)}


# ── ComfyUI 통신 ─────────────────────────────────────────────────────────────

def node(cls, **inputs):
    return {"class_type": cls, "inputs": inputs}


def _open(req, timeout):
    """HTTP 오류 본문까지 실어 던진다 (노드 검증 실패 이유가 본문에 있다)."""
    try:
        return urllib.request.urlopen(req, timeout=timeout)
    except urllib.error.HTTPError as e:
        body = e.read().decode("utf-8", "replace")[:800]
        raise RuntimeError(f"ComfyUI HTTP {e.code}: {body}") from e


def post_json(path, obj):
    req = urllib.request.Request(COMFY + path, data=json.dumps(obj).encode(),
                                 headers={"Content-Type": "application/json"})
    with _open(req, timeout=120) as r:
        return json.loads(r.read())


def get_json(path):
    with _open(COMFY + path, timeout=30) as r:
        return json.loads(r.read())


def upload(png_bytes, filename):
    boundary = "photojanmang-" + uuid.uuid4().hex
    mime = {".jpg": "image/jpeg", ".jpeg": "image/jpeg",
            ".webp": "image/webp"}.get(Path(filename).suffix.lower(), "image/png")
    body = (f"--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; "
            f"filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n").encode() + png_bytes + \
           (f"\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"overwrite\"\r\n\r\ntrue\r\n--{boundary}--\r\n").encode()
    req = urllib.request.Request(COMFY + "/upload/image", data=body,
                                 headers={"Content-Type": f"multipart/form-data; boundary={boundary}"})
    with _open(req, timeout=120) as r:
        v = json.loads(r.read())
    return f"{v['subfolder']}/{v['name']}" if v.get("subfolder") else v["name"]


class ProgressSocket(threading.Thread):
    """ComfyUI /ws 진행 메시지 수신 (표준 라이브러리만으로 최소 구현).

    progress 메시지의 value/max가 샘플러 스텝 진행률이다. 연결이 실패해도
    생성은 계속되고 status.json은 마지막 퍼센티지에 머문다.
    """

    def __init__(self, client_id, on_event):
        super().__init__(daemon=True)
        self.client_id = client_id
        self.on_event = on_event
        self.stop_flag = threading.Event()

    def stop(self):
        self.stop_flag.set()

    def run(self):
        try:
            self._run()
        except Exception:
            pass

    def _run(self):
        parsed = urllib.parse.urlparse(COMFY)
        host, port = parsed.hostname or "127.0.0.1", parsed.port or 8188
        sock = socket.create_connection((host, port), timeout=10)
        # 짧은 타임아웃은 stop 확인용이다. 프레임이 오래 안 와도(모델
        # 로딩·Magic Prompt) 연결을 버리지 않고 계속 기다린다.
        sock.settimeout(1.0)
        key = base64.b64encode(os.urandom(16)).decode()
        sock.sendall((f"GET /ws?clientId={self.client_id} HTTP/1.1\r\n"
                      f"Host: {host}:{port}\r\nUpgrade: websocket\r\n"
                      "Connection: Upgrade\r\n"
                      f"Sec-WebSocket-Key: {key}\r\n"
                      "Sec-WebSocket-Version: 13\r\n\r\n").encode())
        buf = b""
        while b"\r\n\r\n" not in buf:
            chunk = self._recv(sock, 4096)
            if not chunk:
                return
            buf += chunk
        _, buf = buf.split(b"\r\n\r\n", 1)
        fragments = b""
        text_fragments = False
        while not self.stop_flag.is_set():
            frame, buf = self._read_frame(sock, buf)
            if frame is None:
                return
            fin, opcode, payload = frame
            if opcode == 9:  # ping -> pong (클라이언트 프레임은 마스킹 필수)
                mask = os.urandom(4)
                masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
                sock.sendall(bytes([0x8A, 0x80 | len(payload)]) + mask + masked)
            elif opcode == 1 or (opcode == 0 and text_fragments):
                # 텍스트 프레임만 JSON이다. 바이너리 프리뷰(opcode 2)는 버린다.
                text_fragments = True
                fragments += payload
                if fin:
                    try:
                        self.on_event(json.loads(fragments.decode("utf-8", "replace")))
                    except Exception:
                        pass
                    fragments = b""
                    text_fragments = False
            elif opcode == 8:
                return

    def _recv(self, sock, count):
        """타임아웃은 stop 확인만 하고 계속 기다린다. 닫히면 b""."""
        while not self.stop_flag.is_set():
            try:
                return sock.recv(count)
            except (socket.timeout, TimeoutError):
                continue
        return b""

    def _read_exact(self, sock, buf, count):
        while len(buf) < count:
            chunk = self._recv(sock, 65536)
            if not chunk:
                return None, buf
            buf += chunk
        return buf[:count], buf[count:]

    def _read_frame(self, sock, buf):
        head, buf = self._read_exact(sock, buf, 2)
        if head is None:
            return None, buf
        fin, opcode = bool(head[0] & 0x80), head[0] & 0x0F
        length = head[1] & 0x7F
        if length == 126:
            raw, buf = self._read_exact(sock, buf, 2)
            if raw is None:
                return None, buf
            length = struct.unpack(">H", raw)[0]
        elif length == 127:
            raw, buf = self._read_exact(sock, buf, 8)
            if raw is None:
                return None, buf
            length = struct.unpack(">Q", raw)[0]
        if head[1] & 0x80:  # 서버 프레임은 보통 마스킹 없음
            mask, buf = self._read_exact(sock, buf, 4)
            if mask is None:
                return None, buf
        else:
            mask = None
        payload, buf = self._read_exact(sock, buf, length)
        if payload is None:
            return None, buf
        if mask:
            payload = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        return (fin, opcode, payload), buf


def run_graph(graph, status, stage_labels=None, timeout=900, job_dir=None):
    """그래프를 제출하고 진행률을 status에 흘리며 결과 PNG를 받는다."""
    stage_labels = stage_labels or {}
    client_id = uuid.uuid4().hex

    def on_event(msg):
        kind, data = msg.get("type"), msg.get("data") or {}
        if kind == "progress" and data.get("max"):
            status.update(state="working",
                          percent=5 + 90 * data["value"] / data["max"],
                          stage=stage_labels.get(str(data.get("node")), "generating"))
        elif kind == "executing" and data.get("node"):
            status.update(state="working",
                          stage=stage_labels.get(str(data["node"]), "working"))
        elif kind == "execution_error":
            status.update(state="working", stage="error",
                          error=str(data.get("exception_message") or "ComfyUI error")[:500])

    ws = ProgressSocket(client_id, on_event)
    ws.start()
    start = time.time()
    try:
        status.update(state="working", percent=2, stage="submitting")
        pid = post_json("/prompt", {"prompt": graph, "client_id": client_id})["prompt_id"]
        status.update(percent=5, stage="queued in ComfyUI")
        while time.time() - start < timeout:
            if job_dir is not None and (Path(job_dir) / "cancel.json").is_file():
                try:
                    post_json("/interrupt", {})
                except Exception:
                    pass
                raise Cancelled("cancelled by user")
            hist = get_json(f"/history/{pid}")
            if pid in hist:
                entry = hist[pid]
                if entry.get("status", {}).get("status_str") == "error":
                    raise RuntimeError(f"ComfyUI error: {entry['status']}")
                images = [img for out in entry.get("outputs", {}).values()
                          for img in out.get("images", [])]
                if not images and entry.get("status", {}).get("completed"):
                    raise RuntimeError("ComfyUI finished without producing an image")
                for out in entry.get("outputs", {}).values():
                    for img in out.get("images", []):
                        q = urllib.parse.urlencode(
                            {"filename": img["filename"],
                             "subfolder": img.get("subfolder", ""),
                             "type": img.get("type", "output")})
                        status.update(percent=97, stage="downloading result")
                        with urllib.request.urlopen(f"{COMFY}/view?{q}", timeout=120) as r:
                            return r.read(), time.time() - start
            time.sleep(2)
        # 타임아웃이면 ComfyUI 쪽 생성도 멈춘다 (안 그러면 큐에 남는다).
        try:
            post_json("/interrupt", {})
        except Exception:
            pass
        raise TimeoutError(f"ComfyUI timed out after {timeout}s")
    finally:
        ws.stop()


# ── 그래프 ───────────────────────────────────────────────────────────────────

def _reference_nodes(graph, reference_name, reference_mp, slot=0):
    """참조이미지 1개를 picture slot+2(images.image{slot+2})로 연결한다.
    편집기 패널의 image1..image4 슬롯이 여기의 image2..image5다
    (image1은 편집할 사진 자체)."""
    load_id, resize_id = str(22 + slot * 2), str(23 + slot * 2)
    graph[load_id] = node("LoadImage", image=reference_name)
    graph[resize_id] = node("ResizeImageMaskNode", input=[load_id, 0],
                       resize_type="scale total pixels",
                       **{"resize_type.megapixels": reference_mp},
                       scale_method="area")
    return [resize_id, 0]


def _attach_references(graph, references, targets):
    for slot, (name, mp) in enumerate(references[:4]):
        ref = _reference_nodes(graph, name, mp, slot)
        for target in targets:
            graph[target]["inputs"][f"images.image{slot + 2}"] = ref


def attach_seedvr(graph, source_id="16", save_id="17"):
    """AusBoss 워크플로의 SeedVR2 2x 타일 업스케일을 결과 뒤에 붙인다.

    VRAM을 비우고, 2배로 키운 뒤 4MP 타일로 SeedVR2 3B 1스텝을 돌리고,
    색을 원본에 맞춘 뒤 타일을 합친다. 인물·구도는 그대로 두고
    선명도만 올리는 단계다.
    """
    graph.update({
        "40": node("AUSBOSS_NODES_FreeMemory", value=[source_id, 0]),
        "41": node("AUSBOSS_NODES_ImageResize", image=["40", 0],
                   target_mode="scale_factor", width=0, height=0,
                   edge_length=1024, megapixels=1.0, scale_factor=2.0,
                   keep_proportion="fit", fill_color="#000000",
                   divisible_by=16, interpolation="lanczos"),
        "42": node("AUSBOSS_NODES_TiledUpscale", image=["41", 0],
                   megapixels=0.0, tile_megapixels=4.0, overlap=128,
                   multiple=32, max_growth=8.0),
        "43": node("SeedVR2Preprocess", resized_images=["42", 0]),
        "44": node("UNETLoader", unet_name=MODELS["seedvr_model"],
                   weight_dtype="default"),
        "45": node("VAELoader", vae_name=MODELS["seedvr_vae"]),
        "46": node("VAEEncodeTiled", pixels=["43", 0], vae=["45", 0],
                   tile_size=512, overlap=128, temporal_size=4096,
                   temporal_overlap=8),
        "47": node("SeedVR2Conditioning", model=["44", 0],
                   vae_conditioning=["46", 0]),
        "48": node("KSampler", model=["44", 0], seed=20261017, steps=1,
                   cfg=1.0, sampler_name="euler", scheduler="simple",
                   positive=["47", 0], negative=["47", 1],
                   latent_image=["46", 0], denoise=1.0),
        "49": node("VAEDecodeTiled", samples=["48", 0], vae=["45", 0],
                   tile_size=512, overlap=128, temporal_size=4096,
                   temporal_overlap=8),
        "50": node("SeedVR2PostProcessing", images=["49", 0],
                   original_resized_images=["42", 0],
                   color_correction_method="lab"),
        "51": node("AUSBOSS_NODES_TiledUpscaleStitch", tiles=["50", 0],
                   stitcher=["42", 1], keep_colors=1.0),
    })
    graph[save_id]["inputs"]["images"] = ["51", 0]
    return graph


# Comfy settings 드롭다운과 같은 값만 받는다. 모르는 값은 기본값으로 되돌린다.
SAMPLERS = ("euler", "dpmpp_2m", "uni_pc")
# ComfyUI BasicScheduler의 scheduler 값 전부. "default"는 워크플로 기본
# 스케줄(Ideogram4Scheduler / MiniMax ManualSigmas)을 그대로 쓴다.
SCHEDULERS = ("simple", "sgm_uniform", "karras", "exponential",
              "ddim_uniform", "beta", "normal", "linear_quadratic", "kl_optimal")


def _sampler(name):
    return name if name in SAMPLERS else "euler"


def _scheduler(name):
    return name if name in SCHEDULERS else "default"


def _steps(steps, two_step=False):
    try:
        value = int(steps)
    except (TypeError, ValueError):
        value = 2 if two_step else 12
    return max(1, min(50, value))


def _apply_loras(graph, base_id, clip_id, loras):
    """LoRA를 순서대로 모델 체인에 얹고 마지막 노드 id를 돌려준다.
    노드 번호 60번대는 SeedVR(40번대)·참조(22번대)와 겹치지 않는다."""
    current = base_id
    for index, (lora_name, strength) in enumerate(loras):
        node_id = str(60 + index)
        graph[node_id] = node("LoraLoader", model=[current, 0], clip=[clip_id, 0],
                              lora_name=lora_name, strength_model=strength,
                              strength_clip=0.0)
        current = node_id
    return current


def _ideogram_loras(dmd, skin):
    loras = []
    if dmd:
        loras.append((MODELS["ideogram_dmd_lora"], 1.0))
    if skin:
        loras.append((MODELS["ideogram_skin_lora"], 0.65))
    return loras


def ideogram_graph(prompt, image_name, seed, megapixels=2.0,
                   reference_name=None, reference_mp=1.0, references=(),
                   seedvr=False, auto_prompt=True, steps=12, sampler="euler",
                   scheduler="default", dmd=False, skin=False):
    # AusBoss Edit Only 워크플로의 핵심 편집 서브그래프만 추출한 API 그래프.
    # 설명 타일·Compare·SeedVR2 업스케일·bf16 스위치는 뺐다.
    # 프롬프트는 에이전트가 영어로 다듬고 Magic Prompt가 JSON 캡션으로 바꾸며,
    # Snapback이 안 바뀐 픽셀을 원본에서 복원해 주변부를 지킨다.
    # 전체 사진은 picture 1로 Magic Prompt와 ReferenceMultiLatent 양쪽에,
    # 참조이미지가 있으면 picture 2로 역시 양쪽에 연결한다.
    graph = {
        "1": node("UNETLoader", unet_name=MODELS["ideogram_model"], weight_dtype="default"),
        "2": node("CLIPLoader", clip_name=MODELS["ideogram_clip"], type="ideogram4"),
        "3": node("VAELoader", vae_name=MODELS["ideogram_vae"]),
        "4": node("LoadImage", image=image_name),
        # 전체 사진을 목표 MP로 줄이고 32픽셀 그리드에 맞춘다. 기본 2MP.
        "21": node("ResizeImageMaskNode", input=["4", 0],
                   resize_type="scale total pixels",
                   **{"resize_type.megapixels": megapixels},
                   scale_method="area"),
        "5": node("ResizeImageMaskNode", input=["21", 0],
                  resize_type="stretch to multiple", **{"resize_type.multiple": 32},
                  scale_method="lanczos"),
        "18": node("LoraLoader", model=["1", 0], clip=["2", 0],
                   lora_name=MODELS["ideogram_magic_lora"],
                   strength_model=0.0, strength_clip=1.0),
        "19": node("LoraLoader", model=["18", 0], clip=["18", 1],
                   lora_name=MODELS["ideogram_keep_words_lora"],
                   strength_model=0.0, strength_clip=1.0),
        "20": node("Ideogram46MagicPrompt", clip=["19", 1], prompt=prompt,
                   seed=42, max_length=2048, temperature=0.7, top_k=20, top_p=0.8,
                   width=["8", 0], height=["8", 1],
                   **{"images.image1": ["5", 0]}),
        "6": node("CLIPTextEncode", text=["20", 0], clip=["2", 0]),
        "7": node("ReferenceMultiLatent", positive=["6", 0],
                  resolution="keep resolution", vae=["3", 0],
                  **{"images.image1": ["5", 0]}),
        "8": node("GetImageSize", image=["5", 0]),
        "9": node("EmptyFlux2LatentImage", width=["8", 0], height=["8", 1], batch_size=1),
        "11": node("KSamplerSelect", sampler_name=_sampler(sampler)),
        "12": node("BasicGuider", model=["1", 0], conditioning=["7", 0]),
        "13": node("RandomNoise", noise_seed=seed),
        "14": node("SamplerCustomAdvanced", noise=["13", 0], guider=["12", 0],
                   sampler=["11", 0], sigmas=["10", 0], latent_image=["9", 0]),
        "15": node("VAEDecode", samples=["14", 0], vae=["3", 0]),
        # Snapback 참조는 축소 전 원본이라 안 바뀐 부분은 입력 해상도 그대로다.
        "16": node("Ideogram46Snapback", image=["15", 0], reference=["4", 0],
                   change_threshold=15, blur=8, feather=60, shade_match=True),
        "17": node("SaveImage", images=["16", 0], filename_prefix="photojanmang"),
    }
    # DMD와 Skin은 동시에 얹을 수 있다. Steps는 편집기가 DMD를 켤 때
    # 2로 옮겨 저장하므로 그 값을 그대로 쓴다.
    model_id = _apply_loras(graph, "1", "2", _ideogram_loras(dmd, skin))
    graph["12"]["inputs"]["model"] = [model_id, 0]
    step_count = _steps(steps, two_step=dmd)
    if _scheduler(scheduler) == "default":
        graph["10"] = node("Ideogram4Scheduler", steps=step_count,
                           width=["8", 0], height=["8", 1],
                           mu=1.25, std=2.25, alpha=0.25)
    else:
        graph["10"] = node("BasicScheduler", model=[model_id, 0],
                           scheduler=_scheduler(scheduler), steps=step_count,
                           denoise=1.0)
    refs = list(references) or ([(reference_name, reference_mp)] if reference_name else [])
    if auto_prompt:
        _attach_references(graph, refs, ("20", "7"))
    else:
        # Auto prompt off (verbatim): Magic Prompt/LoRA 노드를 빼고
        # 에이전트가 쓴 영어 지시를 CLIPTextEncode에 그대로 넣는다.
        for nid in ("18", "19", "20"):
            graph.pop(nid, None)
        graph["6"]["inputs"]["text"] = prompt
        _attach_references(graph, refs, ("7",))
    if seedvr:
        attach_seedvr(graph)
    return graph


def minimax_clip_name(text_encoder="int8"):
    """Comfy settings의 MiniMax 텍스트 인코더 선택 -> 실제 CLIPLoader 파일명.
    모르는 값은 기존 기본값 int8로 접는다 (기존 동작 유지)."""
    if str(text_encoder or "").lower() == "w4a8":
        return MODELS["minimax_clip_w4a8"]
    return MODELS["minimax_clip"]


def minimax_graph(prompt, image_name, seed, megapixels=4.0,
                  reference_name=None, reference_mp=1.0, references=(),
                  steps=12, sampler="euler", scheduler="default",
                  fast_lora=False, text_encoder="int8"):
    # AusBoss MiniMax-H3-Image Generate+Edit의 편집 경로만 추출.
    # Edit Lock(auto) + EditLockRestore, Ostris VAE, 텍스트 인코더 int8,
    # Auto prompt 없음(에이전트 verbatim), SeedVR 없음, grain cleanup Medium.
    # 기본값(Fast LoRA 끔 + Default scheduler)에서는 워크플로의
    # ManualSigmas 3단 분할 경로를 그대로 쓴다. Fast LoRA를 켜거나
    # Scheduler를 고르면 BasicScheduler 한 단으로 바꾼다. Fast LoRA는
    # pDMD 2스텝이라 simple 스케줄 + Steps(편집기가 2로 옮긴 값)가 짝이다.
    graph = {
        "1": node("UNETLoader", unet_name=MODELS["minimax_model"], weight_dtype="default"),
        "2": node("CLIPLoader", clip_name=minimax_clip_name(text_encoder),
                  type="minimax"),
        "3": node("VAELoader", vae_name=MODELS["minimax_vae"]),
        "4": node("LoadImage", image=image_name),
        "21": node("ResizeImageMaskNode", input=["4", 0],
                   resize_type="scale total pixels",
                   **{"resize_type.megapixels": megapixels},
                   scale_method="lanczos"),
        "5": node("ResizeImageMaskNode", input=["21", 0],
                  resize_type="stretch to multiple", **{"resize_type.multiple": 32},
                  scale_method="lanczos"),
        "8": node("GetImageSize", image=["5", 0]),
        "6": node("MiniMaxH3ImageConditioning", clip=["2", 0], vae=["3", 0],
                  prompt=prompt, width=["8", 0], height=["8", 1],
                  **{"images.image_1": ["5", 0]}),
        "12": node("BasicGuider", model=["7", 0], conditioning=["6", 0]),
        "13": node("RandomNoise", noise_seed=seed),
        "11": node("KSamplerSelect", sampler_name=_sampler(sampler)),
        "15": node("VAEDecode", samples=["36", 0], vae=["3", 0]),
        "16": node("AUSBOSS_NODES_EditLockRestore", image=["15", 0],
                   edit_lock=["7", 1], feather=16, remove_tint=True),
        "17": node("SaveImage", images=["16", 0], filename_prefix="photojanmang-minimax"),
    }
    # Ideogram용 LoRA가 아니라 MiniMax Fast LoRA만 얹는다.
    loras = [(MODELS["minimax_fast_lora"], 1.0)] if fast_lora else []
    model_id = _apply_loras(graph, "1", "2", loras)
    graph["7"] = node("AUSBOSS_NODES_EditLock", model=[model_id, 0], vae=["3", 0],
                      image=["5", 0], lock="auto", tolerance=1.0)
    chosen = _scheduler(scheduler)
    if fast_lora or chosen != "default":
        graph["10"] = node("BasicScheduler", model=[model_id, 0],
                           scheduler=chosen if chosen != "default" else "simple",
                           steps=_steps(steps, two_step=fast_lora), denoise=1.0)
        graph["36"] = node("SamplerCustomAdvanced", noise=["13", 0],
                           guider=["12", 0], sampler=["11", 0],
                           sigmas=["10", 0], latent_image=["6", 1])
    else:
        graph["10"] = node("ManualSigmas",
                           sigmas="1.0, 0.967524, 0.887549, 0.75, 0.532774, 0.232009, 0.0")
        graph["30"] = node("SplitSigmas", sigmas=["10", 0], step=2)
        graph["31"] = node("SplitSigmas", sigmas=["30", 1], step=3)
        graph["32"] = node("SamplerCustomAdvanced", noise=["13", 0], guider=["12", 0],
                           sampler=["11", 0], sigmas=["30", 0], latent_image=["6", 1])
        graph["33"] = node("SamplerLCM", s_noise=0.95, s_noise_end=0.95, noise_clip_std=0)
        graph["34"] = node("SamplerCustom", model=["7", 0], add_noise=False,
                           noise_seed=seed, cfg=1.0, positive=["6", 0],
                           negative=["6", 0], sampler=["33", 0], sigmas=["31", 0],
                           latent_image=["32", 0])
        graph["35"] = node("DisableNoise")
        graph["36"] = node("SamplerCustomAdvanced", noise=["35", 0], guider=["12", 0],
                           sampler=["11", 0], sigmas=["31", 1], latent_image=["34", 0])
    refs = list(references) or ([(reference_name, reference_mp)] if reference_name else [])
    for slot, (name, mp) in enumerate(refs[:4]):
        ref = _reference_nodes(graph, name, mp, slot)
        graph["6"]["inputs"][f"images.image_{slot + 2}"] = ref
    return graph


# ── 캐릭터시트 (AusBoss MiniMax H3 Image Character Sheet) ───────────────────
# 프롬프트 템플릿·ManualSigmas·크기 계산은 사용자가 준 워크플로
# MiniMax_H3_Image_Character_Sheet__AusBoss.json의 definitions 서브그래프
# (Write the sheet prompt / Draw the sheet / Write the close-ups prompt /
# Swap the head turns for expressions)에서 그대로 추출했다. 추측으로
# 바꾸지 않는다. Grain cleanup은 워크플로 기본값이 꺼짐이라 넣지 않는다.

CHARACTER_SIGMAS = "1.0, 0.967524, 0.887549, 0.75, 0.532774, 0.232009, 0.0"
CHARACTER_FAST_SIGMAS = "1.0, 0.923077, 0.0"
CHARACTER_BODY_RATIOS = {"short": 1.7, "regular": 2.2, "tall": 2.5}
CHARACTER_DEFAULT_EXPRESSIONS = ("calm, relaxed face", "big, warm smile",
                                 "surprised, raised eyebrows",
                                 "annoyed, slight frown")
CHARACTER_DEFAULT_BACKGROUND = "one plain white backdrop, evenly lit with white light"


def character_sheet_size(size_mp=16, body="regular"):
    """워크플로 크기 계산식 그대로:
    width  = floor(sqrt(mp * 1048576 / (4 * ratio)) / 32) * 32 * 4
    height = round(width / 4 * ratio / 32) * 32
    Regular 기준 4MP 2688x1472 / 8MP 3840x2112 / 16MP 5504x3040."""
    try:
        mp = float(size_mp)
    except (TypeError, ValueError):
        mp = 16.0
    if mp not in (4.0, 8.0, 16.0):
        mp = 16.0
    ratio = CHARACTER_BODY_RATIOS.get(str(body or "regular").lower(), 2.2)
    width = math.floor(math.sqrt(mp * 1048576 / (4 * ratio)) / 32) * 32 * 4
    height = round(width / 4 * ratio / 32) * 32
    return width, height


def _trim_detail(text):
    """워크플로 RegexReplace: 앞 공백과 뒤 공백·마침표를 걷어낸다."""
    return (text or "").strip().rstrip(" .").strip()


def character_background(background=""):
    return _trim_detail(background) or CHARACTER_DEFAULT_BACKGROUND


def character_sheet_prompt(background="", details="", head_to_toe=False):
    """시트 프롬프트. details(사진에 안 보이는 복장 등)는 두 번 들어간다.
    비어 있으면 details 문장 두 개가 통째로 빠진다 (워크플로 RegexReplace
    'Drop a sentence left empty'와 같은 동작)."""
    framing = ("and every view shows the whole body from head to toe, with the "
               "shoes on the ground and space above the head and under the feet"
               if head_to_toe else
               "framed the same way in each, from the top of the head down to "
               "the same point as in <Picture 1>")
    prompt = (
        "The person in <Picture 1> is <Subject 1>. <Subject 1> is fully "
        "preserved: the same face, hair, skin, body, clothing and accessories "
        "as in <Picture 1>. <Subject 1> also has these details: {details}. "
        "The target image is a character turnaround sheet: four pictures of "
        "<Subject 1> standing side by side in one row, each the same size, "
        "separated, never overlapping, on {background}. In every view where "
        "they can be seen, <Subject 1> has these details: {details}. On the "
        "far left, <Subject 1> is seen straight from the front, facing the "
        "camera. Second, <Subject 1> is in a three-quarter view from their "
        "left side, the face turned toward the left edge of the picture. "
        "Third, <Subject 1> is in a strict side profile at exactly 90 "
        "degrees, the nose pointing to the left edge of the picture. On the "
        "far right, <Subject 1> is seen straight from behind: the back of "
        "the head and the back are visible, the face is not. <Subject 1> "
        "holds the same standing pose in all four views, {framing}.")
    prompt = prompt.replace("{framing}", framing)
    prompt = prompt.replace("{background}", character_background(background))
    prompt = prompt.replace("{details}", _trim_detail(details))
    # details가 비면 "...: ." 문장을 지운다 (워크플로 정규식과 동일).
    import re as _re
    return _re.sub(r" [^.\n]*: \.", "", prompt)


def character_closeups_prompt(background="", expressions=None):
    """클로즈업 프롬프트. expressions가 있으면 머리 돌리기 대신 표정 4개."""
    bg = character_background(background)
    head = (
        "The person in <Picture 1> and <Picture 2> is <Subject 1>. "
        "<Picture 2> shows them from the front, the side and the back. "
        "<Subject 1> is fully preserved: the same face, hair, skin, "
        "clothing and accessories as in <Picture 1> and <Picture 2>, with "
        "anything worn on the head kept on. The target image is a row of "
        "four close-up pictures of the head and shoulders of <Subject 1> "
        "side by side, each a square of the same size, separated, never "
        "overlapping, on {background}. ")
    if expressions:
        exprs = [str(e).strip() for e in expressions if str(e).strip()]
        exprs = (exprs + list(CHARACTER_DEFAULT_EXPRESSIONS))[:4]
        body = (
            "Each one shows the head and shoulders from the front with space "
            "above the head, the face toward the camera. Only the expression "
            "changes from one to the next. On the far left, the expression "
            "is: {expression 1}. Second, the expression is: {expression 2}. "
            "Third, the expression is: {expression 3}. On the far right, "
            "the expression is: {expression 4}.")
        prompt = head + body
        for i, expr in enumerate(exprs, 1):
            prompt = prompt.replace("{expression %d}" % i, expr)
    else:
        prompt = head + (
            "Each one shows the head and shoulders with space above the "
            "head, wide enough that everything <Subject 1> wears on the "
            "head fits inside the picture, also from behind. On the far "
            "left, the face is seen straight from the front, looking at the "
            "camera. Second, the face is in a three-quarter view, turned "
            "toward the left edge of the picture. Third, the face is in a "
            "strict side profile, the nose pointing to the left edge of the "
            "picture. On the far right, the back of the head and the hair "
            "are seen, the face is not visible.")
    return prompt.replace("{background}", bg)


def _character_sampler_nodes(graph, prefix, conditioning_id, model_id, seed,
                             fast_lora):
    """ManualSigmas + euler + BasicGuider + SamplerCustomAdvanced 한 벌.
    prefix로 노드 번호를 갈라 시트/클로즈업이 한 그래프에 같이 들어간다."""
    graph[prefix + "0"] = node("ManualSigmas", sigmas=CHARACTER_FAST_SIGMAS
                               if fast_lora else CHARACTER_SIGMAS)
    graph[prefix + "1"] = node("KSamplerSelect", sampler_name="euler")
    graph[prefix + "2"] = node("BasicGuider", model=[model_id, 0],
                               conditioning=[conditioning_id, 0])
    graph[prefix + "3"] = node("RandomNoise", noise_seed=seed)
    graph[prefix + "4"] = node("SamplerCustomAdvanced",
                               noise=[prefix + "3", 0],
                               guider=[prefix + "2", 0],
                               sampler=[prefix + "1", 0],
                               sigmas=[prefix + "0", 0],
                               latent_image=[conditioning_id, 1])
    graph[prefix + "5"] = node("VAEDecode", samples=[prefix + "4", 0],
                               vae=["3", 0])
    return prefix + "5"


def character_sheet_graph(image_name, seed, size_mp=16, body="regular",
                          head_to_toe=False, close_ups=False,
                          expressions=False, background="", details="",
                          expression_texts=None, fast_lora=False,
                          text_encoder="int8"):
    """캐릭터시트 API 그래프. 입력은 1MP lanczos 축소, VAE는 워크플로
    기본 minimax_h3_image_vae_fp16. Close-ups를 켜면 같은 그래프에서
    시트를 <Picture 2>로 다시 읽어 클로즈업 행을 만들고 시트 아래에
    붙인다 (워크플로 ImageStitch down, 간격 0)."""
    width, height = character_sheet_size(size_mp, body)
    graph = {
        "1": node("UNETLoader", unet_name=MODELS["minimax_model"],
                  weight_dtype="default"),
        "2": node("CLIPLoader", clip_name=minimax_clip_name(text_encoder),
                  type="minimax"),
        "3": node("VAELoader", vae_name=MODELS["minimax_character_vae"]),
        "4": node("LoadImage", image=image_name),
        # 워크플로 입력 노드: 1MP, lanczos, 32 그리드.
        "21": node("ResizeImageMaskNode", input=["4", 0],
                   resize_type="scale total pixels",
                   **{"resize_type.megapixels": 1.0},
                   scale_method="lanczos"),
        "5": node("ResizeImageMaskNode", input=["21", 0],
                  resize_type="stretch to multiple",
                  **{"resize_type.multiple": 32}, scale_method="lanczos"),
        "6": node("MiniMaxH3ImageConditioning", clip=["2", 0], vae=["3", 0],
                  prompt=character_sheet_prompt(background, details,
                                                head_to_toe),
                  width=width, height=height,
                  **{"images.image_1": ["5", 0]}),
    }
    loras = [(MODELS["minimax_fast_lora"], 1.0)] if fast_lora else []
    model_id = _apply_loras(graph, "1", "2", loras)
    sheet_id = _character_sampler_nodes(graph, "3", "6", model_id, seed,
                                        fast_lora)
    if close_ups:
        # 클로즈업 행: 시트와 같은 폭, 높이는 폭의 1/4 (32 그리드).
        close_height = round(width / 4 / 32) * 32
        graph["7"] = node(
            "MiniMaxH3ImageConditioning", clip=["2", 0], vae=["3", 0],
            prompt=character_closeups_prompt(
                background,
                expression_texts if expressions else None),
            width=width, height=close_height,
            **{"images.image_1": ["5", 0], "images.image_2": [sheet_id, 0]})
        close_id = _character_sampler_nodes(graph, "4", "7", model_id, seed,
                                            fast_lora)
        graph["8"] = node("ImageStitch", image1=[sheet_id, 0],
                          image2=[close_id, 0], direction="down",
                          match_image_size=True, spacing_width=0,
                          spacing_color="white")
        graph["17"] = node("SaveImage", images=["8", 0],
                           filename_prefix="photojanmang-character")
    else:
        graph["17"] = node("SaveImage", images=[sheet_id, 0],
                           filename_prefix="photojanmang-character")
    return graph


def character_input_png(input_png, meta):
    """인물 입력. 선택 영역 지목(inputScope=selection)이면 input.png에서
    그 영역만 잘라 쓰고, 아니면 문서 전체를 쓴다. input.png는 맥락본이라
    contextContentWidth/Height와 documentBounds로 좌표를 맞춘다."""
    sheet = meta.get("characterSheet") if isinstance(
        meta.get("characterSheet"), dict) else {}
    bounds, doc = _rect(meta.get("bounds")), _rect(meta.get("documentBounds"))
    if sheet.get("inputScope") != "selection" or not bounds or not doc:
        return input_png
    try:
        decoded = decode_png(input_png)
    except Exception:
        return input_png
    w, h, channels, pixels = decoded
    content_w = int(meta.get("contextContentWidth") or w)
    content_h = int(meta.get("contextContentHeight") or h)
    dw, dh = max(1, doc[2] - doc[0]), max(1, doc[3] - doc[1])
    x0 = max(0, min(content_w - 1, round((bounds[0] - doc[0]) * content_w / dw)))
    x1 = max(x0 + 1, min(content_w, round((bounds[2] - doc[0]) * content_w / dw)))
    y0 = max(0, min(content_h - 1, round((bounds[1] - doc[1]) * content_h / dh)))
    y1 = max(y0 + 1, min(content_h, round((bounds[3] - doc[1]) * content_h / dh)))
    rgb = _to_rgb(w, h, channels, pixels)
    crop = bytearray()
    for y in range(y0, y1):
        start = (y * w + x0) * 3
        crop += rgb[start:start + (x1 - x0) * 3]
    return encode_png(x1 - x0, y1 - y0, 3, crop)


def outpaint_graph(prompt, canvas_name, mask_name, seed, lora_name=None,
                   reference_name=None, reference_mp=1.0, references=(),
                   steps=12, sampler="euler", scheduler="default",
                   dmd=False, skin=False):
    # AusBoss Rotate+Outpaint 워크플로의 핵심 그래프: 회전·패딩으로 만든
    # 회색 캔버스(canvas)와 새 영역 마스크를 스크립트가 준비해 넘기고,
    # Outpaint LoRA(0.5)를 얹은 Ideogram이 회색을 채운다. 프롬프트는
    # LoRA 학습 문장 + 사용자 한 문장이며 Magic Prompt는 쓰지 않는다.
    # Snapback은 마스크 영역만 그린 결과를 남기고 나머지는 캔버스 원본을
    # 되돌린다 (threshold 255 / blur 0 / feather 24, 워크플로 값 그대로).
    graph = {
        "1": node("UNETLoader", unet_name=MODELS["ideogram_model"], weight_dtype="default"),
        "2": node("CLIPLoader", clip_name=MODELS["ideogram_clip"], type="ideogram4"),
        "3": node("VAELoader", vae_name=MODELS["ideogram_vae"]),
        "4": node("LoraLoader", model=["1", 0], clip=["2", 0],
                  lora_name=lora_name or MODELS["ideogram_outpaint_lora"],
                  strength_model=0.5, strength_clip=0.0),
        "5": node("LoadImage", image=canvas_name),
        "24": node("LoadImageMask", image=mask_name, channel="red"),
        "6": node("CLIPTextEncode", text=prompt, clip=["2", 0]),
        "7": node("ReferenceMultiLatent", positive=["6", 0],
                  resolution="keep resolution", vae=["3", 0],
                  **{"images.image1": ["5", 0]}),
        "8": node("GetImageSize", image=["5", 0]),
        "9": node("EmptyFlux2LatentImage", width=["8", 0], height=["8", 1], batch_size=1),
        "11": node("KSamplerSelect", sampler_name=_sampler(sampler)),
        "12": node("BasicGuider", model=["4", 0], conditioning=["7", 0]),
        "13": node("RandomNoise", noise_seed=seed),
        "14": node("SamplerCustomAdvanced", noise=["13", 0], guider=["12", 0],
                   sampler=["11", 0], sigmas=["10", 0], latent_image=["9", 0]),
        "15": node("VAEDecode", samples=["14", 0], vae=["3", 0]),
        "16": node("Ideogram46Snapback", image=["15", 0], reference=["5", 0],
                   change_threshold=255, blur=0, feather=24, shade_match=True,
                   mask=["24", 0]),
        "17": node("SaveImage", images=["16", 0], filename_prefix="photojanmang-outpaint"),
    }
    model_id = _apply_loras(graph, "4", "2", _ideogram_loras(dmd, skin))
    graph["12"]["inputs"]["model"] = [model_id, 0]
    step_count = _steps(steps, two_step=dmd)
    if _scheduler(scheduler) == "default":
        graph["10"] = node("Ideogram4Scheduler", steps=step_count,
                           width=["8", 0], height=["8", 1],
                           mu=1.25, std=2.25, alpha=0.25)
    else:
        graph["10"] = node("BasicScheduler", model=[model_id, 0],
                           scheduler=_scheduler(scheduler), steps=step_count,
                           denoise=1.0)
    refs = list(references) or ([(reference_name, reference_mp)] if reference_name else [])
    _attach_references(graph, refs, ("7",))
    return graph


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


STAGE_LABELS = {"20": "writing prompt (Magic Prompt)", "14": "generating",
                "7": "generating", "15": "decoding", "16": "restoring original pixels",
                "41": "SeedVR upscale 2x", "42": "SeedVR upscale 2x",
                "48": "SeedVR upscale 2x", "49": "SeedVR upscale 2x",
                "51": "SeedVR upscale 2x", "32": "generating (MiniMax)",
                "34": "generating (MiniMax)", "36": "generating (MiniMax)",
                "35": "decoding character sheet",
                "44": "generating close-ups", "45": "decoding close-ups",
                "8": "stitching close-ups under the sheet",
                "17": "saving"}


def _rect(value):
    if isinstance(value, (list, tuple)) and len(value) == 4:
        try:
            return [int(v) for v in value]
        except (TypeError, ValueError):
            return None
    return None


def union_bounds(meta):
    """편집 bounds와 텍스트 위치 textBounds의 합집합."""
    bounds, text = _rect(meta.get("bounds")), _rect(meta.get("textBounds"))
    if bounds and text:
        return [min(bounds[0], text[0]), min(bounds[1], text[1]),
                max(bounds[2], text[2]), max(bounds[3], text[3])]
    return bounds or text


def _bbox(rect, doc):
    dw, dh = max(1, doc[2] - doc[0]), max(1, doc[3] - doc[1])
    return [round(1000 * (rect[1] - doc[1]) / dh),
            round(1000 * (rect[0] - doc[0]) / dw),
            round(1000 * (rect[3] - doc[1]) / dh),
            round(1000 * (rect[2] - doc[0]) / dw)]


def edit_prompt(prompt, meta, has_reference=False, context_bounds=None):
    """맥락 크롭을 보내되, 지목 영역을 모델에게도 알려준다.

    마스크를 편집기 합성 단계에서만 쓰면 모델은 지목 크기를 모른 채
    개체를 크게 그려 경계에서 잘린다. Ideogram 캡션의 bbox 규약
    ([y_min, x_min, y_max, x_max], 0-1000)으로 위치·크기를 같이 준다.
    bbox는 문서가 아니라 실제로 보낸 맥락 크롭 기준이다.
    """
    # R10 프롬프트 틀: 범위 지정 -> 유지 조건 -> 지시 -> 물체 전체
    # 포함·잘림 금지. Ideogram(Magic Prompt/verbatim)과 MiniMax(verbatim)가
    # 같은 틀을 쓴다. 지시만 던지면 모델이 범위를 넘겨 다시 그리거나
    # 물체를 경계에서 잘라 낸다.
    instruction = prompt.strip()
    bounds = union_bounds(meta)
    doc = context_bounds or meta.get("documentBounds")
    if bounds and doc and len(bounds) == 4 and len(doc) == 4 \
            and list(bounds) != list(doc):
        dw = max(1, doc[2] - doc[0])
        dh = max(1, doc[3] - doc[1])
        bbox = _bbox(bounds, doc)
        scope = (
            f"Edit only inside the marked region bbox {bbox} "
            "(0-1000 coordinates, [y_min, x_min, y_max, x_max]). "
            "Change nothing outside that region."
        )
        containment = (
            "The complete object must fit entirely inside the marked region "
            "with a small margin, at a natural size for the subject. "
            "Do not crop, clip, or cut off any part of it at the region "
            "boundary; scale it down if needed so nothing is truncated."
        )
    else:
        scope = "Edit the whole picture."
        containment = (
            "The complete object must fit entirely inside the picture frame "
            "with a small margin. Do not crop, clip, or cut off any part "
            "of it at the image edge; scale it down if needed so nothing "
            "is truncated."
        )
    keep = (
        "Keep the character, face, eyes, nose, mouth, hair, body shape, "
        "pose, background, lighting and composition unchanged. "
        "Do not enlarge, shift, or reshape the face or body."
    )
    reference = ""
    if has_reference and "image2" not in instruction.lower() \
            and "picture 2" not in instruction.lower():
        reference = (
            " Pictures image2 to image5, when present, are reference "
            "images (the editor panel slots image1 to image4): take the "
            "requested object, style, or appearance from them and apply "
            "it to the first picture."
        )
    text_area = ""
    text_bounds = _rect(meta.get("textBounds"))
    if text_bounds and doc and len(doc) == 4:
        text_area = (
            f" Typeset any requested text only inside the text area bbox "
            f"{_bbox(text_bounds, doc)} (0-1000 coordinates, "
            "[y_min, x_min, y_max, x_max]), spelled exactly as written, "
            "filling that area at a legible size. The text area only marks "
            "the place: do not draw a speech bubble, box, or tail unless "
            "the instruction explicitly asks for one. Add no other text, "
            "letters, or watermark anywhere."
        )
    return f"{scope} {keep} Instruction: {instruction}{reference} {containment}{text_area}"


def speech_prompt(prompt, meta, context_bounds=None):
    """텍스트 위치 지목: 선택 영역이 글자 자리·크기다. 진짜 만화
    말풍선을 그리는 게 아니다. 지시가 말풍선을 말할 때만 그린다.
    글자는 번역하지 않고 그대로 조판한다."""
    text = prompt.strip()
    lowered = text.lower()
    # "말풍선을 그리지 마라" 같은 부정 지시는 말풍선 요청이 아니다.
    # 단어만 보고 말풍선 프롬프트로 바꾸면 글씨 작업마다 함정에 걸린다.
    negated = any(phrase in lowered for phrase in (
        "말풍선 그리지", "말풍선을 그리지", "말풍선 넣지", "말풍선을 넣지",
        "말풍선 없이", "말풍선은 그리지", "말풍선은 넣지",
        "do not draw a speech bubble", "don't draw a speech bubble",
        "no speech bubble", "without a speech bubble",
        "not a speech bubble"))
    wants_bubble = not negated and any(word in lowered for word in
                       ("말풍선", "speech bubble", "comic bubble"))
    if wants_bubble:
        instruction = (
            "Draw one clean comic speech bubble inside the marked text "
            "area, sized to fill that area, with a small tail pointing "
            "toward the speaker. Inside the bubble, typeset exactly "
            f"this text, spelled exactly as written: \u201c{text}\u201d."
        )
    else:
        instruction = text
    return edit_prompt(instruction, meta, has_reference=False,
                       context_bounds=context_bounds)


def outpaint_prompt(prompt, has_reference=False):
    text = prompt.strip()
    if text.lower().startswith("outpaint the image"):
        result = text
    elif text:
        result = f"{OUTPAINT_PROMPT} {text}"
    else:
        result = OUTPAINT_PROMPT
    if has_reference and "image2" not in result.lower():
        result += " Use the second picture (image2) as the reference for what belongs in the new area."
    return result


# ── PNG 코덱 + 캔버스 준비 (회전·패딩) ───────────────────────────────────────
# 편집기가 남기는 input.png/mask.png는 8비트 RGB/RGBA 비인터레이스 PNG다.
# Pillow가 있으면 그걸 쓰고, 없으면 아래 최소 코덱으로 처리한다.

def decode_png(data):
    """(width, height, channels, bytearray rows) — 8비트 gray/RGB/RGBA만."""
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError("not a PNG")
    pos, idat, header = 8, b"", None
    while pos < len(data):
        length = struct.unpack(">I", data[pos:pos + 4])[0]
        kind = data[pos + 4:pos + 8]
        chunk = data[pos + 8:pos + 8 + length]
        if kind == b"IHDR":
            header = struct.unpack(">IIBBBBB", chunk)
        elif kind == b"IDAT":
            idat += chunk
        pos += 12 + length
    w, h, depth, color, _, _, interlace = header
    channels = {0: 1, 2: 3, 4: 2, 6: 4}.get(color)
    if depth != 8 or channels is None or interlace:
        raise ValueError(f"unsupported PNG (depth={depth} color={color} interlace={interlace})")
    raw = zlib.decompress(idat)
    stride = w * channels
    out = bytearray(h * stride)
    prev = bytearray(stride)
    p = 0
    for y in range(h):
        filt = raw[p]
        line = bytearray(raw[p + 1:p + 1 + stride])
        p += 1 + stride
        if filt == 1:
            for i in range(channels, stride):
                line[i] = (line[i] + line[i - channels]) & 0xFF
        elif filt == 2:
            for i in range(stride):
                line[i] = (line[i] + prev[i]) & 0xFF
        elif filt == 3:
            for i in range(stride):
                left = line[i - channels] if i >= channels else 0
                line[i] = (line[i] + (left + prev[i]) // 2) & 0xFF
        elif filt == 4:
            for i in range(stride):
                a = line[i - channels] if i >= channels else 0
                b = prev[i]
                c = prev[i - channels] if i >= channels else 0
                pa, pb, pc = abs(b - c), abs(a - c), abs(a + b - 2 * c)
                pred = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                line[i] = (line[i] + pred) & 0xFF
        out[y * stride:(y + 1) * stride] = line
        prev = line
    return w, h, channels, out


def encode_png(w, h, channels, pixels):
    color = {1: 0, 3: 2, 4: 6}[channels]
    stride = w * channels
    raw = b"".join(b"\x00" + bytes(pixels[y * stride:(y + 1) * stride])
                   for y in range(h))

    def chunk(kind, payload):
        return (struct.pack(">I", len(payload)) + kind + payload +
                struct.pack(">I", zlib.crc32(kind + payload) & 0xFFFFFFFF))

    return (b"\x89PNG\r\n\x1a\n" +
            chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, color, 0, 0, 0)) +
            chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b""))


def _to_rgb(w, h, channels, pixels):
    if channels == 3:
        return bytearray(pixels)
    out = bytearray(w * h * 3)
    for i in range(w * h):
        if channels == 1:
            out[i * 3:i * 3 + 3] = bytes([pixels[i]]) * 3
        else:  # RGBA/GA: 회색 배경에 합성 (편집기 맥락본과 같은 규약)
            a = pixels[i * channels + channels - 1] / 255.0
            for c in range(3):
                src = pixels[i * channels + min(c, channels - 2)]
                out[i * 3 + c] = round(src * a + 128 * (1 - a))
    return out


def _resize_rgb(w, h, rgb, nw, nh):
    if (w, h) == (nw, nh):
        return bytearray(rgb)
    out = bytearray(nw * nh * 3)
    for y in range(nh):
        sy = min(h - 1, max(0.0, (y + 0.5) * h / nh - 0.5))
        y0, fy = int(sy), sy - int(sy)
        y1 = min(h - 1, y0 + 1)
        for x in range(nw):
            sx = min(w - 1, max(0.0, (x + 0.5) * w / nw - 0.5))
            x0, fx = int(sx), sx - int(sx)
            x1 = min(w - 1, x0 + 1)
            for c in range(3):
                top = rgb[(y0 * w + x0) * 3 + c] * (1 - fx) + rgb[(y0 * w + x1) * 3 + c] * fx
                bot = rgb[(y1 * w + x0) * 3 + c] * (1 - fx) + rgb[(y1 * w + x1) * 3 + c] * fx
                out[(y * nw + x) * 3 + c] = round(top * (1 - fy) + bot * fy)
    return out


def context_crop(input_png, meta, margin_ratio=0.35):
    """선택 영역보다 넓게 맥락을 잘라 보낼 이미지와 그 문서 좌표를 만든다.

    전체 사진을 보내면 모델이 선택 밖(얼굴 등)까지 다시 그리고, 합성에서
    차이 알파가 반투명으로 남아 원본 위에 겹쳐 무너져 보인다. R10처럼
    선택 주변 맥락까지만 잘라 보내고, 결과는 편집기가 선택 안쪽만
    레이어로 얹는다. 선택이 문서 전체와 같으면 자를 것이 없어 None.
    """
    bounds, doc = union_bounds(meta), meta.get("documentBounds")
    if meta.get("wholeDocument") or not bounds or not doc \
            or len(bounds) != 4 or len(doc) != 4:
        return None
    bx0, by0, bx1, by1 = (int(v) for v in bounds)
    dx0, dy0, dx1, dy1 = (int(v) for v in doc)
    bx0, by0 = max(bx0, dx0), max(by0, dy0)
    bx1, by1 = min(bx1, dx1), min(by1, dy1)
    if bx1 <= bx0 or by1 <= by0 or (bx0, by0, bx1, by1) == (dx0, dy0, dx1, dy1):
        return None
    mx = max(32, round((bx1 - bx0) * margin_ratio))
    my = max(32, round((by1 - by0) * margin_ratio))
    cx0, cy0 = max(dx0, bx0 - mx), max(dy0, by0 - my)
    cx1, cy1 = min(dx1, bx1 + mx), min(dy1, by1 + my)
    size = png_size(input_png)
    if not size:
        return None
    # input.png는 32 배수 패딩이 붙을 수 있다. 패딩 전 내용 크기가
    # job에 있으면 그걸로 문서 좌표를 매핑한다.
    content_w = int(meta.get("contextContentWidth") or size[0])
    content_h = int(meta.get("contextContentHeight") or size[1])
    sx, sy = content_w / max(1, dx1 - dx0), content_h / max(1, dy1 - dy0)
    px0 = max(0, min(size[0] - 1, round((cx0 - dx0) * sx)))
    py0 = max(0, min(size[1] - 1, round((cy0 - dy0) * sy)))
    px1 = max(px0 + 1, min(size[0], round((cx1 - dx0) * sx)))
    py1 = max(py0 + 1, min(size[1], round((cy1 - dy0) * sy)))
    w, h, channels, pixels = decode_png(input_png)
    rgb = _to_rgb(w, h, channels, pixels)
    crop = bytearray((px1 - px0) * (py1 - py0) * 3)
    for y in range(py1 - py0):
        src = ((py0 + y) * w + px0) * 3
        crop[y * (px1 - px0) * 3:(y + 1) * (px1 - px0) * 3] = \
            rgb[src:src + (px1 - px0) * 3]
    return encode_png(px1 - px0, py1 - py0, 3, crop), [cx0, cy0, cx1, cy1]


def prepare_canvas(input_png, rotate_deg, pad, megapixels):
    """회전(확장)+패딩한 회색 캔버스와 새 영역 마스크를 만든다.

    반환: (canvas_png, mask_png, geometry) — geometry는 축소 전 캔버스
    크기·원본 오프셋이라 편집기가 결과 레이어 위치를 계산할 수 있다.
    """
    try:
        from PIL import Image
        import io
        img = Image.open(io.BytesIO(input_png)).convert("RGB")
        mask = Image.new("L", img.size, 0)
        if rotate_deg:
            # PIL rotate는 반시계 방향, expand로 캔버스를 넓힌다.
            img = img.rotate(rotate_deg, resample=Image.BICUBIC, expand=True,
                             fillcolor=(128, 128, 128))
            mask = mask.rotate(rotate_deg, resample=Image.BILINEAR, expand=True,
                               fillcolor=255)
        src_w, src_h = img.size
        left, top, right, bottom = pad
        canvas = Image.new("RGB", (src_w + left + right, src_h + top + bottom),
                           (128, 128, 128))
        canvas.paste(img, (left, top))
        canvas_mask = Image.new("L", canvas.size, 255)
        canvas_mask.paste(mask, (left, top))
        full_w, full_h = canvas.size
        scale = min(1.0, math.sqrt(megapixels * 1_000_000 / (full_w * full_h)))
        nw = max(64, round(full_w * scale / 32) * 32)
        nh = max(64, round(full_h * scale / 32) * 32)
        if (nw, nh) != canvas.size:
            canvas = canvas.resize((nw, nh), Image.LANCZOS)
            canvas_mask = canvas_mask.resize((nw, nh), Image.BILINEAR)
        buf, mbuf = io.BytesIO(), io.BytesIO()
        canvas.save(buf, "PNG")
        canvas_mask.save(mbuf, "PNG")
        geometry = {"canvasWidth": full_w, "canvasHeight": full_h,
                    "offsetX": left + (src_w - _orig_w(input_png)) / 2,
                    "offsetY": top + (src_h - _orig_h(input_png)) / 2,
                    "rotateDegrees": rotate_deg,
                    "pad": {"left": left, "top": top, "right": right, "bottom": bottom},
                    "processedWidth": nw, "processedHeight": nh}
        return buf.getvalue(), mbuf.getvalue(), geometry
    except ImportError:
        return _prepare_canvas_pure(input_png, rotate_deg, pad, megapixels)


def _orig_w(png):
    return (png_size(png) or (0, 0))[0]


def _orig_h(png):
    return (png_size(png) or (0, 0))[1]


def _prepare_canvas_pure(input_png, rotate_deg, pad, megapixels):
    w, h, channels, pixels = decode_png(input_png)
    rgb = _to_rgb(w, h, channels, pixels)
    mask = bytearray(w * h)  # 0=원본, 255=새 영역
    if rotate_deg:
        rad = math.radians(rotate_deg)
        cos_r, sin_r = abs(math.cos(rad)), abs(math.sin(rad))
        nw, nh = round(w * cos_r + h * sin_r), round(w * sin_r + h * cos_r)
        rotated = bytearray([128]) * (nw * nh * 3)
        rotated_mask = bytearray([255]) * (nw * nh)
        cos_a, sin_a = math.cos(-rad), math.sin(-rad)
        for y in range(nh):
            for x in range(nw):
                dx, dy = x - nw / 2, y - nh / 2
                sx = dx * cos_a - dy * sin_a + w / 2
                sy = dx * sin_a + dy * cos_a + h / 2
                if 0 <= sx < w - 1 and 0 <= sy < h - 1:
                    x0, y0 = int(sx), int(sy)
                    fx, fy = sx - x0, sy - y0
                    for c in range(3):
                        top = rgb[(y0 * w + x0) * 3 + c] * (1 - fx) + rgb[(y0 * w + x0 + 1) * 3 + c] * fx
                        bot = rgb[((y0 + 1) * w + x0) * 3 + c] * (1 - fx) + rgb[((y0 + 1) * w + x0 + 1) * 3 + c] * fx
                        rotated[(y * nw + x) * 3 + c] = round(top * (1 - fy) + bot * fy)
                    rotated_mask[y * nw + x] = 0
        rgb, mask, w, h = rotated, rotated_mask, nw, nh
    left, top, right, bottom = pad
    cw, ch = w + left + right, h + top + bottom
    canvas = bytearray([128]) * (cw * ch * 3)
    canvas_mask = bytearray([255]) * (cw * ch)
    for y in range(h):
        dst = ((y + top) * cw + left) * 3
        canvas[dst:dst + w * 3] = rgb[y * w * 3:(y + 1) * w * 3]
        mdst = (y + top) * cw + left
        canvas_mask[mdst:mdst + w] = mask[y * w:(y + 1) * w]
    scale = min(1.0, math.sqrt(megapixels * 1_000_000 / (cw * ch)))
    nw = max(64, round(cw * scale / 32) * 32)
    nh = max(64, round(ch * scale / 32) * 32)
    if (nw, nh) != (cw, ch):
        canvas = _resize_rgb(cw, ch, canvas, nw, nh)
        gray = bytearray(nw * nh * 3)
        for i, v in enumerate(canvas_mask):
            gray[i * 3:i * 3 + 3] = bytes([v]) * 3
        shrunk = _resize_rgb(cw, ch, gray, nw, nh)
        canvas_mask = bytearray(shrunk[i * 3] for i in range(nw * nh))
    orig = png_size(input_png) or (w, h)
    geometry = {"canvasWidth": cw, "canvasHeight": ch,
                "offsetX": left + (w - orig[0]) / 2,
                "offsetY": top + (h - orig[1]) / 2,
                "rotateDegrees": rotate_deg,
                "pad": {"left": left, "top": top, "right": right, "bottom": bottom},
                "processedWidth": nw, "processedHeight": nh}
    return encode_png(nw, nh, 3, canvas), encode_png(nw, nh, 1, canvas_mask), geometry


# ── 지목 선택·잠금·처리 ──────────────────────────────────────────────────────

class JobError(Exception):
    pass


def list_jobs(exchange):
    """inbox 지목을 만든 순서대로 (createdAtMs, id). 지시 짝짓기의 기준."""
    inbox = exchange / "inbox"
    jobs = []
    if inbox.is_dir():
        for d in inbox.iterdir():
            meta = read_json(d / "job.json") if d.is_dir() else None
            if meta and meta.get("id"):
                jobs.append((d, meta))
    jobs.sort(key=lambda j: (j[1].get("createdAtMs") or 0, j[1]["id"]))
    return jobs


def jpeg_size(data):
    if data[:2] != b"\xff\xd8":
        return None
    pos = 2
    while pos + 9 < len(data):
        if data[pos] != 0xFF:
            pos += 1
            continue
        marker = data[pos + 1]
        if marker in (0xC0, 0xC1, 0xC2):
            h, w = struct.unpack(">HH", data[pos + 5:pos + 9])
            return w, h
        length = struct.unpack(">H", data[pos + 2:pos + 4])[0]
        pos += 2 + length
    return None


def find_reference(job_dir, meta):
    """job에 참조이미지 1개가 있으면 그 파일 경로.

    편집기는 reference.json을 정본으로 남기고(referenceFile 복사본 또는
    referencePath 원본 경로), job.json에도 같은 필드를 넣는다.
    """
    records = [read_json(job_dir / "reference.json") or {}, meta]
    for record in records:
        for key in ("referenceFile", "reference_file", "referenceImage", "reference"):
            name = record.get(key)
            if isinstance(name, str) and name:
                path = job_dir / Path(name).name
                if path.is_file():
                    return path
        path_value = record.get("referencePath")
        if isinstance(path_value, str) and path_value and Path(path_value).is_file():
            return Path(path_value)
    for name in REFERENCE_FILES:
        if (job_dir / name).is_file():
            return job_dir / name
    return None


def find_references(job_dir, meta):
    """참조이미지 목록 (슬롯 순서, 최대 4개). 새 규격 reference.json의
    references 배열이 정본이고, 옛 단일 reference도 받는다."""
    record = read_json(job_dir / "reference.json") or {}
    out = []
    refs = record.get("references") or meta.get("references") or []
    if isinstance(refs, list):
        for item in refs[:4]:
            if isinstance(item, dict) and item.get("referenceFile"):
                path = job_dir / Path(item["referenceFile"]).name
                if path.is_file():
                    out.append(path)
    if not out:
        single = find_reference(job_dir, meta)
        if single:
            out.append(single)
    return out


LOCK_STALE_MS = 60 * 60 * 1000  # 생성 타임아웃(기본 900초)보다 넉넉히 길게


def claim(job_dir, meta):
    """같은 지목 재처리 금지: 잠금 파일을 원자적으로 잡는다.

    반환: 잠금 토큰. 이미 처리 중이면 JobError. 프로세스가 죽어 남은
    잠금은 LOCK_STALE_MS가 지나면 자동으로 회수하고, 그 전에는
    --force-unlock으로 푼다 (상태도 함께 되돌린다).
    """
    lock = job_dir / ".processing.lock"
    token = uuid.uuid4().hex
    for _ in range(2):
        try:
            fd = os.open(lock, os.O_CREAT | os.O_EXCL | os.O_WRONLY)
            break
        except FileExistsError:
            info = read_json(lock) or {}
            started = info.get("startedAtMs") or 0
            if started and now_ms() - started > LOCK_STALE_MS:
                lock.unlink(missing_ok=True)
                continue  # 죽은 잠금 회수 후 다시 잡는다
            raise JobError(f"job {meta['id']} is already being processed "
                           f"(lock: {lock}); refusing to process the same mark twice")
    with os.fdopen(fd, "w") as f:
        json.dump({"token": token, "pid": os.getpid(), "startedAtMs": now_ms()}, f)
    return token


def release(job_dir, token):
    lock = job_dir / ".processing.lock"
    info = read_json(lock)
    if info and info.get("token") == token:
        lock.unlink(missing_ok=True)


def parse_pad(args, meta):
    pad = {"left": 0, "top": 0, "right": 0, "bottom": 0}
    source = meta.get("outpaint") if isinstance(meta.get("outpaint"), dict) else {}
    raw = source.get("pad") or meta.get("pad")
    if isinstance(raw, dict):
        for k in pad:
            pad[k] = int(raw.get(k) or 0)
    elif isinstance(raw, (list, tuple)) and len(raw) == 4:
        pad = dict(zip(pad, (int(v) for v in raw)))
    for k in pad:
        for key in (f"pad{k.capitalize()}", f"pad_{k}"):
            if meta.get(key) is not None:
                pad[k] = int(meta[key])
            if source.get(key) is not None:
                pad[k] = int(source[key])
    if args.pad:
        values = [int(v) for v in args.pad.replace(" ", "").split(",")]
        if len(values) != 4:
            raise JobError("--pad must be left,top,right,bottom")
        pad = dict(zip(pad, values))
    for k in pad:
        value = getattr(args, f"pad_{k}")
        if value is not None:
            pad[k] = value
    if any(v < 0 for v in pad.values()):
        raise JobError("pad values must be >= 0")
    return pad


def job_mode(args, meta, pad, rotate_deg):
    if args.mode:
        return args.mode
    if str(meta.get("kind") or "").lower() == "character_sheet":
        return "character_sheet"
    mode = str(meta.get("mode") or meta.get("kind") or meta.get("task") or "").lower()
    if mode == "character_sheet":
        return "character_sheet"
    # 지난 처리에서 job에 남은 mode=speech가 다음 작업에 새면 안 된다.
    # 텍스트 위치(textBounds/textArea)가 실제로 붙은 지목만 speech다.
    if meta.get("textArea") or _rect(meta.get("textBounds")):
        # 편집 지목에 텍스트 위치만 붙은 경우(bounds != textBounds)는
        # 한 번에 처리하는 edit다. 텍스트만 지목하면 speech 경로
        # (말풍선 강제 없는 텍스트 조판)를 쓴다.
        if _rect(meta.get("textBounds")) and _rect(meta.get("bounds")) \
                and _rect(meta.get("textBounds")) != _rect(meta.get("bounds")):
            return "edit"
        return "speech"
    if mode in ("outpaint", "rotate", "expand", "outpainting"):
        return "outpaint"
    if rotate_deg or any(pad.values()):
        return "outpaint"
    return "generate" if meta.get("blankCanvas") else "edit"


def job_rotate(args, meta):
    if args.rotate is not None:
        return args.rotate
    source = meta.get("outpaint") if isinstance(meta.get("outpaint"), dict) else {}
    for key in ("rotateDegrees", "rotationDegrees", "rotate_degrees", "angle", "rotation"):
        if meta.get(key) is not None:
            return float(meta[key])
        if source.get(key) is not None:
            return float(source[key])
    return 0.0


def process_one(exchange, job_dir, meta, instruction, label, seed, args,
                retry=False, queue_position=1, queue_total=1):
    """지목 1건 처리. 성공 시 result dict, 실패 시 JobError."""
    job_id = meta["id"]
    if not job_id or len(job_id) > 120 or not all(
            c.isalnum() or c in "-_" for c in job_id):
        raise JobError(f"invalid job id: {job_id!r}")
    # Agent image 작업은 에이전트 자기 이미지 도구 몫이다. 이 스크립트
    # (ComfyUI)로 몰래 처리하면 사용자가 고른 백엔드와 품질이 달라진다.
    # 상태는 건드리지 않고 거부한다.
    if str(meta.get("imageBackend") or "comfyui").lower() == "agent":
        raise JobError(
            f"job {job_id} is Agent image (imageBackend=agent): make it "
            "with the agent's own image tool and submit the PNG through "
            "the bridge result endpoint or output/<id>/result.png + "
            "result.json. Do not run the ComfyUI script for it.")
    validate_editor_job(job_dir, meta)
    token = None
    status = None
    started = False
    previous_candidate = None
    try:
        # 잠금과 상태 확인이 먼저다. 중복 처리 거부는 기존 status.json과
        # job 상태를 건드리지 않는다.
        token = claim(job_dir, meta)
        fresh = read_json(job_dir / "job.json") or meta
        if (job_dir / "cancel.json").is_file() and not retry:
            raise Cancelled("cancelled by user")
        state = fresh.get("state", "marked")
        # 잠금을 우리가 잡았으므로 state가 working으로 남아 있으면 죽은
        # 처리가 남긴 것이다. 다시 집어가는 것이 복구다.
        if not retry and state not in ("marked", "queued", "working"):
            raise JobError(
                f"job {job_id} is already '{state}'; the same mark is not "
                "processed twice. Use --retry for another candidate.")
        meta = fresh
        started = True
        attempt = int(meta.get("attempt") or (1 if state in
                                              ("done", "imported", "failed") else 0)) + 1
        # 재시도 후보도 output/<id>에 덮어쓴다. 이전 후보는 이미 레이어로
        # 가져온 뒤에만 다시 뽑는 흐름이라, 편집기 상태 표시와 맞는다.
        output_id = job_id
        out_dir = exchange / "output" / output_id
        # 재시도 후보는 이전 레이어를 지우지 않고 위에 쌓는다.
        # 비교할 수 있어야 하므로 이름에 시도 번호를 붙인다 (편집기도
        # attempt로 같은 규칙을 적용한다).
        name = layer_name(instruction, label)
        if attempt > 1:
            name = f"{name} ({attempt})"
        status = Status(out_dir, output_id,
                        {"sourceJobId": job_id, "attempt": attempt, "seed": seed,
                         "layerName": name, "instruction": instruction,
                         "documentName": meta.get("documentName", ""),
                         "queuePosition": queue_position,
                         "queueTotal": queue_total},
                        mirrors=[job_dir / "status.json"])
        # 이전 후보 백업: 재시도가 실패하면 되돌려서 좋은 후보를 잃지 않는다.
        if (out_dir / "result.png").is_file() and (out_dir / "result.json").is_file():
            previous_candidate = ((out_dir / "result.png").read_bytes(),
                                  (out_dir / "result.json").read_bytes())
        # 편집기가 남긴 재시도 요청은 집어가는 순간 소비한다.
        (job_dir / "retry.json").unlink(missing_ok=True)
        # 지시를 먼저 저장한다: 뒤 단계에서 실패해도 편집기 Retry가
        # 같은 지시로 다시 돌 수 있어야 한다.
        meta.update({"state": "working", "instruction": instruction,
                     "startedAtMs": now_ms(), "error": None})
        write_json_atomic(job_dir / "job.json", meta)
        pad = parse_pad(args, meta)
        rotate_deg = job_rotate(args, meta)
        mode = job_mode(args, meta, pad, rotate_deg)
        ensure_comfy(status)
        # 캐릭터시트 입력은 인물 사진 1장뿐이다 (클로즈업의 <Picture 2>는
        # 완성된 시트). 참조 슬롯은 이 모드에서 쓰지 않는다.
        reference_paths = [] if mode == "character_sheet" else find_references(job_dir, meta)
        reference_path = reference_paths[0] if reference_paths else None
        if mode == "generate" and reference_path:
            raise JobError("reference images are not supported for blank-canvas "
                           "generation yet; remove the reference or mark a photo")
        reference_name, reference_mp = None, 1.0
        references = []
        for slot, ref_path in enumerate(reference_paths):
            ref_bytes = ref_path.read_bytes()
            size = png_size(ref_bytes) or jpeg_size(ref_bytes)
            mp = max(0.05, min(1.0, size[0] * size[1] / 1_000_000)) if size else 1.0
            status.update(state="working", percent=3, stage=f"uploading reference image{slot + 1}")
            ext = ref_path.suffix.lower() or ".png"
            references.append((upload(ref_bytes, f"{output_id}-reference{slot + 1}{ext}"), mp))
        if references:
            reference_name, reference_mp = references[0]

        meta.update({"state": "working", "instruction": instruction,
                     "layerName": name, "seed": seed, "attempt": attempt,
                     "outputId": output_id, "mode": mode, "error": None,
                     "startedAtMs": now_ms(),
                     "referenceFile": reference_path.name if reference_path else None,
                     "referencePath": str(reference_path) if reference_path else None})
        write_json_atomic(job_dir / "job.json", meta)
        status.update(state="working", percent=4, stage="preparing")

        input_png = (job_dir / "input.png").read_bytes() \
            if (job_dir / "input.png").is_file() else b""
        input_size = png_size(input_png) or (meta.get("contextWidth", 0),
                                             meta.get("contextHeight", 0))
        input_mp = input_size[0] * input_size[1] / 1_000_000
        canvas_geometry = None
        context_bounds = None
        bounds = meta.get("bounds")
        if mode == "character_sheet":
            if not input_png:
                raise JobError(f"job {job_id} has no input.png for the character sheet")
            sheet = meta.get("characterSheet") if isinstance(
                meta.get("characterSheet"), dict) else {}
            settings = {}
            try:
                settings = json.loads((Path(args.exchange) / "comfy-settings.json").read_text(encoding="utf-8"))
            except Exception:
                pass
            loras = settings.get("loras") if isinstance(settings.get("loras"), list) else []
            # 배경·안 보이는 복장·표정은 채팅 지시를 에이전트가 옵션으로
            # 넘긴다. --prompt만 왔으면 details로 본다. 재시도 때는
            # job에 저장해 둔 값을 다시 쓴다.
            background = getattr(args, "background", "") or meta.get("characterBackground") or ""
            details = getattr(args, "details", "") or meta.get("characterDetails") or (
                "" if instruction.strip().lower() in ("character sheet", "캐릭터시트")
                else instruction)
            expressions = list(getattr(args, "expression", []) or []) or meta.get("characterExpressions")
            meta.update({"characterBackground": background,
                         "characterDetails": details,
                         "characterExpressions": expressions})
            prompt = character_sheet_prompt(background, details,
                                            bool(sheet.get("headToToe")))
            megapixels = sheet.get("size") or 16
            status.update(percent=4, stage="uploading character photo")
            image_name = upload(character_input_png(input_png, meta),
                                f"{output_id}-character.png")
            try:
                post_json("/free", {"unload_models": True, "free_memory": True})
            except Exception:
                pass
            graph = character_sheet_graph(
                image_name, seed, size_mp=sheet.get("size") or 16,
                body=sheet.get("body") or "regular",
                head_to_toe=bool(sheet.get("headToToe")),
                close_ups=bool(sheet.get("closeUps")),
                expressions=bool(sheet.get("expressions")),
                background=background, details=details,
                expression_texts=expressions,
                fast_lora=bool(settings.get("minimaxFastLora")
                               or "minimax-fast" in loras),
                text_encoder=settings.get("minimaxTextEncoder") or "int8")
        elif mode == "generate" or (mode == "edit" and meta.get("blankCanvas")):
            mode = "generate"
            w = max(512, min(2048, int(meta.get("contextWidth", 1024))))
            h = max(512, min(2048, int(meta.get("contextHeight", 1024))))
            graph = krea_graph(instruction, w - w % 32, h - h % 32, seed)
            prompt = instruction
            megapixels = None
        elif mode == "outpaint":
            prompt = outpaint_prompt(instruction, bool(reference_name))
            # 워크플로 기본은 1.4MP 캔버스. --megapixels로 올릴 수 있다.
            megapixels = args.megapixels if args.megapixels else 1.4
            if rotate_deg or any(pad.values()):
                if not input_png:
                    raise JobError(f"job {job_id} has no input.png for outpainting")
                canvas_png, mask_png, canvas_geometry = prepare_canvas(
                    input_png, rotate_deg,
                    (pad["left"], pad["top"], pad["right"], pad["bottom"]),
                    megapixels)
                # 결과 레이어가 놓일 문서 좌표 bounds (패딩·회전만큼 넓어진다).
                doc = meta.get("documentBounds") or [0, 0, input_size[0], input_size[1]]
                sx = (doc[2] - doc[0]) / max(1, input_size[0])
                sy = (doc[3] - doc[1]) / max(1, input_size[1])
                bounds = [round(doc[0] - canvas_geometry["offsetX"] * sx),
                          round(doc[1] - canvas_geometry["offsetY"] * sy),
                          round(doc[0] + (canvas_geometry["canvasWidth"]
                                          - canvas_geometry["offsetX"]) * sx),
                          round(doc[1] + (canvas_geometry["canvasHeight"]
                                          - canvas_geometry["offsetY"]) * sy)]
            else:
                # 편집기에서 이미 캔버스를 넓힌 경우: 지목 마스크가 새 영역이다.
                canvas_png = input_png
                mask_path = job_dir / "mask.png"
                if not canvas_png or not mask_path.is_file():
                    raise JobError("outpaint job needs pad/rotate values or a "
                                   "mask.png marking the new area")
                mask_png = mask_path.read_bytes()
                canvas_geometry = {"canvasWidth": input_size[0],
                                   "canvasHeight": input_size[1],
                                   "offsetX": 0, "offsetY": 0,
                                   "rotateDegrees": 0, "pad": pad}
                bounds = meta.get("documentBounds") or bounds
            status.update(percent=4, stage="uploading canvas")
            canvas_name = upload(canvas_png, f"{output_id}-canvas.png")
            mask_name = upload(mask_png, f"{output_id}-mask.png")
            graph = outpaint_graph(prompt, canvas_name, mask_name, seed,
                                   lora_name=args.outpaint_lora,
                                   reference_name=reference_name,
                                   reference_mp=reference_mp, references=references)
        else:
            mode = "speech" if mode == "speech" else "edit"
            if not input_png:
                raise JobError(f"job {job_id} has no input.png to edit")
            # 선택보다 넓은 맥락 크롭만 보낸다. 결과 좌표(contextBounds)를
            # 같이 남겨 편집기가 선택 안쪽만 레이어로 얹게 한다.
            cropped = context_crop(input_png, meta)
            send_png, context_bounds = cropped if cropped else (input_png, None)
            prompt = speech_prompt(instruction, meta, context_bounds) if mode == "speech" \
                else edit_prompt(instruction, meta, bool(reference_name), context_bounds)
            # 확정 설정: 맥락 크롭 2MP + Auto prompt + Snapback.
            # --megapixels를 명시할 때만 바꾼다.
            settings = {}
            try:
                settings = json.loads((Path(args.exchange) / "comfy-settings.json").read_text(encoding="utf-8"))
            except Exception:
                pass
            backend = settings.get("backend") or getattr(args, "backend", "ideogram") or "ideogram"
            megapixels = args.megapixels if args.megapixels else (4.0 if backend == "minimax" else 2.0)
            status.update(percent=4, stage="uploading photo")
            image_name = upload(send_png, f"{output_id}-input.png")
            loras = settings.get("loras") if isinstance(settings.get("loras"), list) else []
            if backend == "minimax":
                try:
                    post_json("/free", {"unload_models": True, "free_memory": True})
                except Exception:
                    pass
                graph = minimax_graph(
                    prompt, image_name, seed, megapixels=megapixels,
                    reference_name=reference_name, reference_mp=reference_mp,
                    references=references,
                    steps=settings.get("steps") or 12,
                    sampler=settings.get("sampler") or "euler",
                    scheduler=settings.get("scheduler") or "default",
                    fast_lora=bool(settings.get("minimaxFastLora")
                                   or "minimax-fast" in loras),
                    text_encoder=settings.get("minimaxTextEncoder") or "int8")
            else:
                graph = ideogram_graph(prompt, image_name, seed,
                                       megapixels=megapixels,
                                       reference_name=reference_name,
                                       reference_mp=reference_mp,
                                       references=references,
                                       seedvr=bool(getattr(args, "seedvr", False)
                                                   or meta.get("seedvr")),
                                       auto_prompt=not bool(getattr(args, "no_auto_prompt", False)
                                                            or meta.get("noAutoPrompt")),
                                       steps=settings.get("steps") or 12,
                                       sampler=settings.get("sampler") or "euler",
                                       scheduler=settings.get("scheduler") or "default",
                                       dmd=bool(settings.get("dmdLora") or "dmd" in loras),
                                       skin=bool(settings.get("skinLora") or "skin" in loras))

        meta["prompt"] = prompt
        write_json_atomic(job_dir / "job.json", meta)
        png, elapsed = run_graph(graph, status, STAGE_LABELS,
                                 timeout=args.timeout, job_dir=job_dir)
        out_dir.mkdir(parents=True, exist_ok=True)
        (out_dir / "result.png").write_bytes(png)
        result = {"id": output_id, "sourceJobId": job_id, "state": "done",
                  "documentName": meta.get("documentName", ""),
                  "documentId": meta.get("documentId"),
                  "documentPath": meta.get("documentPath"),
                  "imageBackend": meta.get("imageBackend", "comfyui"),
                  "bounds": union_bounds(meta) if mode in ("edit", "speech") else bounds,
                  "textBounds": _rect(meta.get("textBounds")),
                  "documentBounds": meta.get("documentBounds"),
                  # 지목 당시 값을 그대로 넘긴다. 선택이 있으면 편집기가
                  # 마스크 안쪽만 얹고 선택 밖은 투명하게 막는다.
                  "wholeDocument": True if mode == "outpaint"
                  else bool(meta.get("wholeDocument")),
                  "contextBounds": context_bounds,
                  "resultBounds": context_bounds or meta.get("documentBounds"),
                  "blankCanvas": mode == "generate",
                  "kind": "character_sheet" if mode == "character_sheet" else meta.get("kind"),
                  "characterSheet": meta.get("characterSheet"),
                  "mode": mode, "canvas": canvas_geometry,
                  "instruction": instruction, "prompt": prompt,
                  "layerName": name, "seed": seed, "attempt": attempt,
                  "replacePrevious": False,
                  "referenceFile": reference_path.name if reference_path else None,
                  "megapixels": megapixels,
                  "seedvr": bool(getattr(args, "seedvr", False)
                                 or meta.get("seedvr")),
                  "backend": "minimax" if mode == "character_sheet" else (getattr(args, "backend", "ideogram") or "ideogram"),
                  "autoPrompt": False if (getattr(args, "backend", "") == "minimax")
                  else not bool(getattr(args, "no_auto_prompt", False)
                                or meta.get("noAutoPrompt")),
                  "agent_name": meta.get("agent_name", "일먕이"),
                  "panel_language": meta.get("panel_language", "ko"),
                  "elapsedSeconds": round(elapsed, 1),
                  "createdAtMs": now_ms()}
        write_json_atomic(out_dir / "result.json", result)
        meta.update({"state": "done", "finishedAtMs": now_ms(), "error": None})
        write_json_atomic(job_dir / "job.json", meta)
        status.update(state="done", percent=100, stage="done", error=None)
        return result
    except Cancelled as e:
        if status:
            status.update(state="cancelled", stage="cancelled", error=None)
        if token and started:
            meta.update({"state": "cancelled", "finishedAtMs": now_ms(), "error": None})
            try:
                write_json_atomic(job_dir / "job.json", meta)
            except OSError:
                pass
        raise JobError(str(e))
    except Exception as e:
        reason = str(e)[:1000]
        # 재시도 실패 시 이전 후보를 되돌린다. 후보가 살아 있으면
        # 상태는 done으로 두고 실패 이유는 메시지에 남긴다.
        if previous_candidate and status:
            out_dir = exchange / "output" / job_id
            try:
                (out_dir / "result.png").write_bytes(previous_candidate[0])
                (out_dir / "result.json").write_bytes(previous_candidate[1])
                status.update(state="done", percent=100,
                              stage=f"retry failed, previous candidate kept: {reason}"[:300],
                              error=reason)
                if token and started:
                    meta.update({"state": "done", "error": reason,
                                 "finishedAtMs": now_ms()})
                    write_json_atomic(job_dir / "job.json", meta)
                raise JobError(reason)
            except JobError:
                raise
            except OSError:
                pass
        if status:
            status.update(state="failed", stage="failed", error=reason)
        # 실제로 처리를 시작한 경우에만 job 상태를 failed로 바꾼다.
        # 중복 처리 거부(잠금 실패·이미 done)는 원래 상태를 건드리지 않는다.
        if token and started:
            meta.update({"state": "failed", "error": reason,
                         "finishedAtMs": now_ms()})
            try:
                write_json_atomic(job_dir / "job.json", meta)
            except OSError:
                pass
        raise JobError(reason)
    finally:
        if token:
            release(job_dir, token)


def load_retry_request(exchange, job_dir, meta, args):
    """재시도 요청 파일: inbox/<id>/retry.json, output/<id>/retry.json,
    retry/<id>.json, 또는 --retry-file. {seed, prompt, instruction, label}."""
    candidates = []
    if args.retry_file:
        candidates.append(Path(args.retry_file))
    candidates += [job_dir / "retry.json",
                   exchange / "output" / meta["id"] / "retry.json",
                   exchange / "retry" / f"{meta['id']}.json"]
    for path in candidates:
        data = read_json(path)
        if isinstance(data, dict):
            return data
    return {}


# 기본 claim이 집을 수 있는 지목의 최대 나이. 지목하고 지시하는 흐름은
# 보통 몇 분 안에 끝나므로, 하루 넘게 marked로 남은 지목은 잔재로 본다.
# 옛 지목을 정말 처리하려면 --job으로 명시한다 (2026-12-20 실기:
# 새 지목이 없는데 하루 넘은 character_sheet 잔재를 집어 잘못 생성 시작).
CLAIM_MAX_MARK_AGE_MS = 24 * 60 * 60 * 1000


def select_latest(jobs, states, document="", kind="", max_age_ms=None,
                  now=None, instruction=""):
    """조건에 맞는 가장 최근 지목. 옛 marked 잔재가 큐를 막지 않게
    claim 기본값은 오래된 지목이 아니라 최신 지목이다. 문서·종류를
    주면 그 문서·종류의 최신 지목만 집는다.

    가드:
    - kind를 명시하지 않으면 character_sheet 지목은 집지 않는다.
      일반 편집·텍스트 지시가 캐릭터시트 잔재를 집으면 안 된다.
    - max_age_ms를 주면 그보다 오래된 지목은 집지 않는다.
    - 이미 claim된(queued) 지목은 같은 지시의 재claim일 때만 집는다.
      새 지목 없이 온 다른 지시가 처리 중인 지목을 덮으면 안 된다.
    """
    candidates = [j for j in jobs if j[1].get("state") in states]
    candidates = [j for j in candidates
                  if j[1].get("state") != "queued"
                  or (instruction
                      and j[1].get("instruction") == instruction)]
    if document:
        candidates = [j for j in candidates
                      if j[1].get("documentName") == document]
    if kind:
        candidates = [j for j in candidates
                      if str(j[1].get("kind") or "") == kind]
    else:
        candidates = [j for j in candidates
                      if str(j[1].get("kind") or "") != "character_sheet"]
    if max_age_ms is not None:
        cutoff = (now if now is not None else now_ms()) - max_age_ms
        candidates = [j for j in candidates
                      if (j[1].get("createdAtMs") or 0) >= cutoff]
    return candidates[-1:] if candidates else []


def no_new_mark_error():
    """집을 새 지목이 없을 때의 오류. 큐에 실패 항목을 남기지 않고
    이 오류로 끝난다. 에이전트는 사용자에게 지목해 달라고 말해야 한다."""
    return {"state": "failed", "errorCode": "no_new_mark",
            "error": "no new mark to claim; ask the user to mark an "
                     "area in the editor first (old marks and "
                     "character_sheet marks are only claimed when "
                     "named with --job / --kind character_sheet)"}


def decode_b64_text(value, flag):
    """SSH 명령줄에서 한국어가 깨지는 것을 피하는 UTF-8 base64 입력."""
    try:
        return base64.b64decode(value, validate=True).decode("utf-8")
    except Exception:
        raise JobError(f"{flag} is not valid base64 UTF-8 text")


def process_instruction_queue(exchange, args):
    """큐에 기록된 지시를 순서대로 하나씩 처리한다.

    처리 루프는 하나만 돈다. 이미 돌고 있으면 새 지시는 큐에 남아
    있고, 돌던 루프가 앞 작업을 끝낸 뒤 이어서 집어간다. 그래서
    지시를 겹쳐 받아도 앞 지시가 사라지지 않는다.
    반환: (처리 결과 목록, 실패 수, 다른 루프가 처리 중인지)
    """
    token, lock = _queue_lock(exchange, ".instruction-queue-processing.lock")
    if token is None:
        return [], 0, True
    results, failures = [], 0
    try:
        while True:
            entries = queued_entries(exchange)
            if not entries:
                break
            entry = entries[0]
            jobs = list_jobs(exchange)
            by_id = {meta["id"]: (d, meta) for d, meta in jobs}
            if entry["jobId"] not in by_id:
                update_queue_entry(exchange, entry["seq"], "failed",
                                   "mark folder is gone")
                failures += 1
                results.append({"jobId": entry["jobId"], "state": "failed",
                                "error": "mark folder is gone"})
                continue
            job_dir, meta = by_id[entry["jobId"]]
            retry_requested = (job_dir / "retry.json").is_file()
            effective_retry = bool(entry.get("retry")) or retry_requested
            retry_req = load_retry_request(exchange, job_dir, meta, args) \
                if effective_retry else {}
            instruction = entry.get("instruction") or \
                retry_req.get("prompt") or retry_req.get("instruction") or ""
            label = entry.get("label") or retry_req.get("label") or \
                meta.get("label") or ""
            if args.seed is not None:
                seed = args.seed
            elif retry_req.get("seed") is not None:
                seed = int(retry_req["seed"])
            elif effective_retry:
                seed = int(meta.get("seed") or 42) + int(meta.get("attempt") or 1)
            else:
                seed = 42
            update_queue_entry(exchange, entry["seq"], "working")
            try:
                result = process_one(
                    exchange, job_dir, meta, instruction.strip(), label,
                    seed, args, retry=effective_retry,
                    queue_position=1, queue_total=len(entries))
                update_queue_entry(exchange, entry["seq"], "done")
                results.append(result)
            except JobError as e:
                update_queue_entry(exchange, entry["seq"], "failed", str(e))
                failures += 1
                results.append({"jobId": entry["jobId"], "state": "failed",
                                "error": str(e)})
    finally:
        _queue_unlock(lock, token)
    return results, failures, False


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--exchange", default=r"D:\muse1\photojanmang")
    ap.add_argument("--prompt", action="append", default=[],
                    help="English instruction, refined by the agent. Claim "
                         "each instruction as it arrives; it is recorded "
                         "in the instruction queue with its mark.")
    ap.add_argument("--label", action="append", default=[],
                    help="User's own words for the layer name, paired with --prompt")
    ap.add_argument("--prompt-b64", action="append", default=[],
                    help="--prompt as base64 UTF-8; use over SSH so Korean "
                         "text in the instruction is not mangled")
    ap.add_argument("--label-b64", action="append", default=[],
                    help="--label as base64 UTF-8; use over SSH so the "
                         "Korean layer label is not mangled")
    ap.add_argument("--prompts-file", default="",
                    help="JSON list of strings/{prompt,label} or one instruction per line")
    ap.add_argument("--job", action="append", default=[],
                    help="mark id; repeat to pair with --prompt. Default: latest marked")
    ap.add_argument("--seed", type=int, default=None,
                    help="default 42; for --retry, previous seed + attempt")
    ap.add_argument("--claim", action="store_true",
                    help="claim only: mark the job queued so the editor "
                         "clears its blue check, without generating. Run "
                         "this first when a chat instruction arrives")
    ap.add_argument("--document", default="",
                    help="only claim the latest mark of this document name")
    ap.add_argument("--kind", default="",
                    help="only claim the latest mark of this kind "
                         "(e.g. character_sheet)")
    ap.add_argument("--archive-stale-marked", type=float, default=0,
                    metavar="HOURS",
                    help="archive marked jobs older than HOURS with no "
                         "queued instruction (files stay, state only)")
    ap.add_argument("--process-queue", action="store_true",
                    help="process queued instructions in order, one at a time")
    ap.add_argument("--agent-name", default="일먕이",
                    help="agent name recorded on claim")
    ap.add_argument("--retry", action="store_true",
                    help="draw another candidate for a finished/failed mark with a new seed")
    ap.add_argument("--retry-file", default="",
                    help="retry request JSON ({seed, prompt, instruction, label})")
    ap.add_argument("--mode", choices=["edit", "generate", "outpaint", "speech", "character_sheet"], default="")
    ap.add_argument("--background", default="",
                    help="character sheet background (empty = plain white)")
    ap.add_argument("--details", default="",
                    help="character sheet details the photo does not show, "
                         "e.g. 'blue jeans and white sneakers'")
    ap.add_argument("--expression", action="append", default=[],
                    help="character close-up expression, left to right; repeat 4 times")
    ap.add_argument("--rotate", type=float, default=None, help="degrees, outpaint mode")
    ap.add_argument("--pad", default="", help="left,top,right,bottom pixels, outpaint mode")
    for side in ("left", "top", "right", "bottom"):
        ap.add_argument(f"--pad-{side}", type=int, default=None)
    ap.add_argument("--megapixels", type=float, default=0,
                    help="processing size; 0 = default (edit 2MP, outpaint 1.4MP)")
    ap.add_argument("--no-auto-prompt", action="store_true",
                    help="verbatim prompt: skip Magic Prompt (Auto prompt off)")
    ap.add_argument("--backend", choices=["ideogram", "minimax"], default="ideogram",
                help="edit backend; minimax = MiniMax-H3-Image + Edit Lock + Ostris VAE")
    ap.add_argument("--seedvr", action="store_true",
                    help="SeedVR2 2x tiled upscale after the Ideogram edit")
    ap.add_argument("--outpaint-lora", default="",
                    help="Outpaint LoRA filename as ComfyUI lists it")
    ap.add_argument("--timeout", type=int, default=900)
    ap.add_argument("--force-unlock", action="store_true",
                    help="remove a stale processing lock for --job before running")
    args = ap.parse_args()
    exchange = Path(args.exchange)
    # Windows 콘솔 기본 인코딩에서 한국어 출력이 깨지지 않게 한다.
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass

    prompts = list(args.prompt)
    labels = list(args.label)
    try:
        prompts += [decode_b64_text(v, "--prompt-b64")
                    for v in args.prompt_b64]
        labels += [decode_b64_text(v, "--label-b64")
                   for v in args.label_b64]
    except JobError as e:
        print(json.dumps({"state": "failed", "error": str(e)},
                         ensure_ascii=False))
        return 1
    if args.prompts_file:
        text = Path(args.prompts_file).read_text(encoding="utf-8-sig")
        try:
            data = json.loads(text)
            items = data if isinstance(data, list) else [data]
        except json.JSONDecodeError:
            items = [line for line in text.splitlines() if line.strip()]
        for item in items:
            if isinstance(item, dict):
                prompts.append(item.get("prompt") or item.get("instruction") or "")
                labels.append(item.get("label") or item.get("instruction") or "")
            else:
                prompts.append(str(item))
                labels.append("")

    jobs = list_jobs(exchange)
    by_id = {meta["id"]: (d, meta) for d, meta in jobs}
    if args.archive_stale_marked:
        cutoff = now_ms() - int(args.archive_stale_marked * 3600 * 1000)
        queued_ids = {e["jobId"] for e in queued_entries(exchange)}
        archived = []
        for job_dir, meta in jobs:
            if meta.get("state") == "marked" \
                    and (meta.get("createdAtMs") or 0) < cutoff \
                    and meta["id"] not in queued_ids:
                meta = dict(meta, state="archived", archivedAtMs=now_ms())
                write_json_atomic(job_dir / "job.json", meta)
                archived.append(meta["id"])
        print(json.dumps({"archived": archived}, ensure_ascii=False))
        return 0
    if args.force_unlock:
        for job_id in args.job:
            if job_id in by_id:
                job_dir, meta = by_id[job_id]
                (job_dir / ".processing.lock").unlink(missing_ok=True)
                # 죽은 처리가 남긴 working 상태도 되돌려야 다시 집어간다.
                if meta.get("state") == "working":
                    meta["state"] = "marked"
                    meta["error"] = None
                    write_json_atomic(job_dir / "job.json", meta)

    if args.claim:
        # 지시와 짧은 라벨을 claim 순간 큐에 기록한다. 기록이 없으면
        # 뒤 지시가 앞 지시를 대체해 사라진다.
        if args.job:
            selected = []
            for job_id in args.job:
                if job_id not in by_id:
                    print(json.dumps({"jobId": job_id, "state": "failed",
                                      "error": "no such mark; ask the user "
                                               "to mark it in the editor"},
                                     ensure_ascii=False))
                    return 1
                selected.append(by_id[job_id])
        elif args.retry:
            selected = select_latest(
                jobs, ("done", "imported", "failed", "queued"),
                args.document, args.kind,
                instruction=prompts[0] if prompts else "")
        else:
            selected = select_latest(
                jobs, ("marked", "queued"), args.document, args.kind,
                max_age_ms=CLAIM_MAX_MARK_AGE_MS,
                instruction=prompts[0] if prompts else "")
            if len(prompts) > 1:
                # 여러 지시를 한 번에 claim하면 최근 지목부터 거꾸로
                # 짝짓지 않는다. --job으로 명시해야 순서가 안 꼬인다.
                print(json.dumps(
                    {"state": "failed",
                     "error": "claim one instruction at a time, or repeat "
                              "--job to pair each instruction with its mark"},
                    ensure_ascii=False))
                return 1
        if not selected:
            # 큐에 실패 항목을 남기지 않는다. 새 지목이 없다는 것만 알린다.
            print(json.dumps(no_new_mark_error(), ensure_ascii=False))
            return 1
        failures = 0
        for index, (job_dir, meta) in enumerate(selected):
            instruction = prompts[index] if index < len(prompts) else ""
            label = labels[index] if index < len(labels) else ""
            if not instruction.strip() and args.retry:
                instruction = meta.get("instruction") or ""
                label = label or meta.get("label") or ""
            if not instruction.strip() \
                    and str(meta.get("kind") or "") == "character_sheet":
                instruction = "Character sheet"
                label = label or "Character sheet"
            if not instruction.strip() or not label.strip():
                failures += 1
                print(json.dumps(
                    {"jobId": meta["id"], "state": "failed",
                     "error": "claim needs --prompt and a short --label "
                              "so the instruction is recorded in the queue"},
                    ensure_ascii=False))
                continue
            try:
                print(json.dumps(
                    claim_only(exchange, job_dir, meta, args.agent_name,
                               instruction=instruction, label=label,
                               retry=args.retry),
                    ensure_ascii=False))
            except JobError as e:
                failures += 1
                print(json.dumps({"jobId": meta["id"], "state": "failed",
                                  "error": str(e)}, ensure_ascii=False))
        return 1 if failures else 0

    # 처리도 큐를 거친다: 지시를 먼저 큐에 기록(claim)하고, 큐 순서대로
    # 하나씩 처리한다. --process-queue만 주면 기록된 지시를 이어서 처리한다.
    if prompts or args.job or args.retry:
        if args.job:
            selected = []
            for job_id in args.job:
                if job_id not in by_id:
                    print(json.dumps({"jobId": job_id, "state": "failed",
                                      "error": "no such mark; ask the user "
                                               "to mark it in the editor"},
                                     ensure_ascii=False))
                    return 1
                selected.append(by_id[job_id])
        elif args.retry:
            selected = select_latest(
                jobs, ("done", "imported", "failed", "queued"),
                args.document, args.kind,
                instruction=prompts[0] if prompts else "")
        else:
            selected = select_latest(
                jobs, ("marked", "queued"), args.document, args.kind,
                max_age_ms=CLAIM_MAX_MARK_AGE_MS,
                instruction=prompts[0] if prompts else "")
            if len(prompts) > 1 and not args.job:
                print(json.dumps(
                    {"state": "failed",
                     "error": "one instruction at a time, or repeat --job "
                              "to pair each instruction with its mark"},
                    ensure_ascii=False))
                return 1
        if not selected:
            print(json.dumps(no_new_mark_error(), ensure_ascii=False))
            return 1
        if len(prompts) > len(selected):
            print(json.dumps(
                {"state": "failed",
                 "error": f"only {len(selected)} mark(s) for "
                          f"{len(prompts)} instruction(s); extra "
                          "instructions would be unpaired"},
                ensure_ascii=False))
            return 1
        for index, (job_dir, meta) in enumerate(selected):
            retry_requested = (job_dir / "retry.json").is_file()
            effective_retry = args.retry or retry_requested
            retry_req = load_retry_request(exchange, job_dir, meta, args) \
                if effective_retry else {}
            instruction = (prompts[index] if index < len(prompts) else "") or \
                retry_req.get("prompt") or retry_req.get("instruction") or \
                (meta.get("instruction") if effective_retry else "") or ""
            label = (labels[index] if index < len(labels) else "") or \
                retry_req.get("label") or meta.get("label") or ""
            if not instruction.strip() \
                    and str(meta.get("kind") or "") == "character_sheet":
                instruction = "Character sheet"
                label = label or "Character sheet"
            if not instruction.strip() or not label.strip():
                print(json.dumps(
                    {"jobId": meta["id"], "state": "failed",
                     "error": "processing needs --prompt and a short "
                              "--label so the instruction is recorded "
                              "in the queue"},
                    ensure_ascii=False))
                return 1
            try:
                claim_only(exchange, job_dir, meta, args.agent_name,
                           instruction=instruction, label=label,
                           retry=effective_retry)
            except JobError as e:
                print(json.dumps({"jobId": meta["id"], "state": "failed",
                                  "error": str(e)}, ensure_ascii=False))
                return 1
    elif not args.process_queue and not queued_entries(exchange):
        print(json.dumps(
            {"state": "failed",
             "error": "no queued instruction; claim an instruction first"},
            ensure_ascii=False))
        return 1
    results, failures, busy = process_instruction_queue(exchange, args)
    if busy:
        waiting = queued_entries(exchange)
        print(json.dumps(
            {"state": "queued", "queued": len(waiting),
             "message": "another queue loop is processing; these "
                        "instructions stay queued in order"},
            ensure_ascii=False))
        return 0
    for result in results:
        print(json.dumps(result, ensure_ascii=False))
    return 1 if failures else 0

if __name__ == "__main__":
    sys.exit(main())
