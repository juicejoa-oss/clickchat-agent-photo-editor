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
| `POST /muse/jobs/<id>/claim` | Claim a `marked`/`queued` job. Body may carry `agent_name`. Grants a 30-minute lease; another agent claiming the same job gets `409`. Re-claiming renews the lease. |
| `POST /muse/jobs/<id>/status` | Report progress: `{ "state": "working", "progressPercent": 42, "message": "Generating" }`. States: `queued`, `working`, `done`, `failed` (needs `error`), `cancelled`. Each report renews the lease. The editor shows the percent, message and failure reason. |
| `POST /muse/jobs/<id>/result` | Submit the result: `{ "resultPngBase64": "...", "layerName": "...", "instruction": "..." }`. The bridge writes `output/<id>/result.png` + `result.json` (metadata inherited from `job.json`) and marks the job `done`; the editor imports it as a layer, or as a new document for a character sheet. |
| `POST /muse/disconnect` | End the pairing (token required). |

Rules that keep the queue honest:

- Only the agent that claimed a job can report status or submit a
  result for it (`409` otherwise). Jobs claimed through the folder
  flow (no bridge claim recorded) are not blocked.
- A cancelled job cannot be claimed.
- Results must be PNG. Selection results are composited inside the
  marked area only, so pixels outside the mark stay untouched
  (feather edge default 0).
- The bridge never starts work by itself. It only answers when the
  paired agent asks; there is no polling watcher and no token cost
  while idle.
