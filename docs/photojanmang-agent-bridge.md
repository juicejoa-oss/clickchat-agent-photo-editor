# PhotoJanMang agent bridge

PhotoJanMang runs a small bridge server for agents, in the style of
VectorJanMang's numeric pairing. The folder exchange (`inbox/` /
`output/` under the agent exchange folder) stays the source of truth;
the bridge is a door into the same folders.

- The bridge listens on **127.0.0.1:8792 only**. It is never exposed on
  other interfaces. An agent reaches it from the same computer, or
  through an SSH tunnel to the user's PC.
- The server starts with the editor. The right icon column has an
  **Agent connect** button with a status dot (grey = waiting,
  green = paired, red = bridge unavailable).

## Pairing

1. The user clicks **Agent connect** and reads the 6-digit pairing
   code. The code works once, expires after 10 minutes, and is
   replaced after 5 wrong attempts or when the user presses
   **New code**.
2. The agent pairs with its name:

   ```http
   POST /muse/pair
   Content-Type: application/json

   { "code": "123456", "agent_name": "My Agent" }
   ```

   Response: `{ "ok": true, "agentId": "...", "agentName": "...",
   "token": "..." }`. The token is shown once. The editor stores only
   a hash of it (`%LOCALAPPDATA%\PhotoJanMang\bridge.json`), so the
   pairing survives editor restarts. Pairing again with a new code
   replaces the previous agent. The user can disconnect from the
   Agent connect panel at any time; the token stops working
   immediately.
3. Every other request carries `Authorization: Bearer <token>`.

`GET /muse/ping` needs no token and reports whether an agent is
paired: `{ "ok": true, "service": "photojanmang-bridge", "paired":
true, "agentName": "..." }`.

## Jobs

| Request | Meaning |
| --- | --- |
| `GET /muse/jobs` | All marked jobs with merged state (`marked`, `queued`, `working`, `done`, `failed`, `imported`, `cancelled`), progress percent, message and error. |
| `GET /muse/jobs/<id>` | The full `job.json`, merged status, file list, and the local `inboxDir` / `outputDir` paths. |
| `GET /muse/jobs/<id>/files/<name>` | `input.png`, `mask.png`, `job.json`, `speech.json`, `reference.json`, or a `reference*` image. |
| `POST /muse/jobs/<id>/claim` | Claim a job as soon as the chat instruction arrives, before preparing anything: the editor clears its blue mark and shows the job as queued. Works for `marked` jobs and for reprocessing a `done`/`imported`/`failed` job. Body may carry `agent_name`, and should carry `instruction` plus a short `label`: the claim records "this instruction = this mark" in `instruction-queue.json`, in arrival order, so a later instruction never replaces an earlier one. Process queued instructions one at a time, in queue order. Grants a 30-minute lease; another agent claiming the same job gets `409`. Re-claiming renews the lease. Folder-flow agents do the same with `photojanmang-agent.py --claim`. |
| `POST /muse/jobs/<id>/status` | Report progress: `{ "state": "working", "progressPercent": 42, "message": "Generating" }`. States: `queued`, `working`, `done`, `failed` (needs `error`), `cancelled`. Each report renews the lease. The editor shows the percent, message and failure reason. |
| `POST /muse/jobs/<id>/result` | Submit the result: `{ "resultPngBase64": "...", "layerName": "<short label>", "instruction": "..." }`. The bridge writes `output/<id>/result.png` + `result.json` (metadata inherited from `job.json`) and marks the job `done`; the editor imports it as a layer, or as a new document for a character sheet. |
| `POST /muse/disconnect` | End the pairing (token required). |

Rules that keep the queue honest:

- Only the agent that claimed a job can report status or submit a
  result for it (`409` otherwise). Jobs claimed through the folder
  flow (no bridge claim recorded) are not blocked.
- A cancelled job cannot be claimed.
- Retry candidates stack as new layers above the previous result
  (attempt number in the layer name) so they can be compared; they
  never replace or delete the previous layer. Whole-document results
  import as a full opaque layer, not a transparent diff layer.
- Results must be PNG. Selection results are composited inside the
  marked area only, so pixels outside the mark stay untouched
  (feather edge default 0).
- The bridge never starts work by itself. It only answers when the
  paired agent asks; there is no polling watcher and no token cost
  while idle.

## Agent image

The Agent connect panel has an **Image generation** choice:
`ComfyUI (local)` (default) or `Agent image`. The choice is stored in
`comfy-settings.json` (`imageBackend`) and copied into every new
`job.json` as `imageBackend: "comfyui" | "agent"`.

- `comfyui`: the local ComfyUI models make the image (the agent runs
  `photojanmang-agent.py` as before).
- `agent`: for users without ComfyUI. The paired agent makes the image
  with its own image tool and submits the PNG through the result
  endpoint (or `output/<id>/result.png` + `result.json`). Layouts still
  apply — character-sheet views, text place, marked-area compositing —
  but resolution and quality follow the agent's model; a 16MP
  character sheet is not guaranteed. The ComfyUI script refuses
  `imageBackend: "agent"` jobs instead of silently using local models.
- There is no automatic fallback: if ComfyUI is missing, the editor
  does not switch to Agent image by itself. The user picks it.

Claiming a job (or reporting `queued`/`working`) clears the blue mark
in the editor right away, so the user can move to the next file while
the agent works. Results import into their source document tab even
while another tab is active; a character sheet opens as a new document
tab without stealing the tab the user is working in.
