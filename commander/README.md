# Commander

An RTS-style context HQ: map buildings are projects, pylons are goals, sensor
arrays are open questions, and units are real `codex exec` processes working
in a repository. Buildings can also run wasm programs on a budget.

Single user, multi instance: one **daemon** owns a space, any number of
**frontends** look at it.

```
commander/
  core/     commander-core   model, persistence, wire protocol; with the `host`
                             feature also the engine (wasm host, codex units)
  daemon/   commanderd       the backend: owns space.jsonl, runs the engine,
                             serves HTTP on COMMANDER_HTTP (127.0.0.1:7700)
  ui/       commander        the egui frontend: mirrors the daemon's world,
                             keeps camera/selection/rooms/toasts to itself
  mods/                      sample wasm building programs (.wat)
```

## Running

```sh
cargo build
./target/debug/commander          # attaches to http://127.0.0.1:7700, or starts
                                  # commanderd detached (same cwd) if nothing answers
./target/debug/commanderd         # or run the daemon yourself, e.g. under a supervisor
```

Env:

| var                  | who      | default                 | meaning                                  |
|----------------------|----------|-------------------------|------------------------------------------|
| `COMMANDER_SPACE`    | daemon   | `space.jsonl`           | the space file (relative to the cwd)     |
| `COMMANDER_HTTP`     | daemon   | `127.0.0.1:7700`        | daemon listen address                    |
| `COMMANDER_CODEX`    | daemon   | `codex`                 | codex binary for units                   |
| `COMMANDER_ADJUTANT` | daemon   | `zai`                   | adjutant backend: `zai` or `codex`       |
| `COMMANDER_ADJUTANT_MODEL` | daemon | `glm-5.4`         | adjutant model (api backend)             |
| `COMMANDER_ADJUTANT_URL`   | daemon | `https://api.z.ai/api/coding/paas/v4` | OpenAI-style chat endpoint |
| `ZAI_API_KEY`        | daemon   | `~/.config/commander/zai_api_key` | api key (else read from that file, per message) |
| `COMMANDER_API`      | frontend | `http://127.0.0.1:7700` | daemon to attach to                      |
| `COMMANDER_UI_HTTP`  | frontend | `127.0.0.1:7701`        | this frontend's control api              |
| `COMMANDER_SPAWN`    | frontend | `1`                     | `0`: never start a daemon                |

Wasm module paths in a space are relative to the daemon's working directory.
Closing a frontend never stops the daemon: units keep working, modules keep
ticking, the space keeps saving. `/shutdown` (or SIGTERM) saves and stops it.

Two spaces at once: two daemons on two ports, a frontend on each
(`COMMANDER_API=http://127.0.0.1:7790 COMMANDER_UI_HTTP=127.0.0.1:7791`).

## Adjutant chat

**C** opens the comms link: a room (styled like a structure room) where you
talk to the *adjutant*, one conversation the daemon keeps for the
commander. It runs on z.ai's `glm-5.4` by default, called directly on the
chat-completions endpoint (codex can't drive z.ai: it dropped the chat wire
api and z.ai has no `/responses`); `COMMANDER_ADJUTANT=codex` puts it back on
a codex thread. Every message carries a fresh situation report (bases, pylons,
sensor arrays, units and their last reports, recent events), so it can answer
"what is cx-2 doing?" or "what should we tackle next?". On codex it runs
read-only in the daemon's directory and can read the bases' repos; on glm it
knows only the report and the conversation (send a unit for anything deeper). Asked to *do* something
("set vampir to /path", "add a pylon", "dispatch a unit on it"), it answers
with `ACTION: /endpoint?…` lines that the daemon runs as ordinary commands and
logs in the transcript (✓ / ✗). Only non-destructive commands are allowed:
base repo/model/effort (not sandbox), pylons, sensor arrays, structure edits,
dispatch/continue/tell/halt, captures, decisions. Destroy, demolish, fire,
wasm modules and shutdown stay with you. **Enter** sends, **esc** closes; **shift+C** is quick capture.

The transcript (and, on codex, the thread) is kept in the space (all frontends
see the same conversation); on glm the last 40 transcript lines are replayed
as the conversation, so it survives a daemon restart. Answers are read aloud when voice is on, and show up
as a toast when the room is closed. The room has ■ HALT while it answers and
✕ NEW CONVERSATION (press twice) to forget the thread. Daemon endpoints:
`/chat?s=..`, `/chat_halt`, `/chat_clear`.

## Voice

The frontend can read daemon notices aloud (unit reports, bases, pylons, …)
through a local [Kokoro](https://huggingface.co/hexgrad/Kokoro-82M) server.
Speech is a frontend thing: the voice plays where the window is. The
frontend looks for Kokoro on the daemon's host (port 8880), so run the
server next to the daemon, bound to an address the frontends can reach.

```sh
tts/setup.sh                            # once: venv + kokoro-onnx + model (~340 MB)
tts/.venv/bin/python tts/kokoro_server.py   # http://127.0.0.1:8880
KOKORO_HOST=192.168.2.7 tts/.venv/bin/python tts/kokoro_server.py  # on the LAN
```

Voice is on by default and says "Link online." once the frontend reaches its
daemon. **V** (or the 🔊 VOICE chip in the top bar) mutes it; the choice is
saved in `frontend.json`. The server speaks the OpenAI-style
`POST /v1/audio/speech` API, so Kokoro-FastAPI works in its place.

| var                    | default                 | meaning                                     |
|------------------------|-------------------------|---------------------------------------------|
| `COMMANDER_TTS_VOICE`  | `af_heart`              | voice id (`GET /v1/audio/voices` lists them)|
| `COMMANDER_TTS_PLAYER` | first of pw-play, paplay, aplay, afplay, ffplay | plays a wav given as its last argument |

Control api: `/tts?on=1`, `/tts?say=hello`, `/tts?voice=bm_george`, `/tts?hush=1`.

## How the halves talk

The daemon publishes a versioned `Snapshot` (world, staleness, module status,
running units, codex usage, notices) whenever anything changes; frontends
long-poll `GET /snapshot?since=N`. Everything that changes the world is one
HTTP command (`core/src/proto.rs` lists them all — `/place`, `/pylon`,
`/struct`, `/dispatch`, `/tell`, …). Replies carry `"v"`, the version of the
snapshot that includes the change, so a frontend knows when its optimistic
local edit (a drag, a brief being typed) has landed and can stop overlaying it.

Toasts and map pings for anything that touched the world come from the
daemon as *notices*, so every attached frontend sees them; only view-local
feedback ("select a base first", the destroy confirmation) stays in the
frontend.

The frontend's control api answers `/key /text /click /band /state` itself
(`/state` merges its view — selection, camera, open room — into the daemon's
document) and forwards every other path to the daemon, so `test-api.sh` drives
both through one port.

## Testing headless

```sh
./test-weston.sh                       # weston kiosk + frontend (+ daemon if needed)
./test-api.sh                          # drive it through 127.0.0.1:7701
env -u DISPLAY WAYLAND_DISPLAY=commander-test weston-screenshooter
```

Keep the real space untouched by pointing a test daemon elsewhere:
`COMMANDER_SPACE=/tmp/x/space.jsonl COMMANDER_HTTP=127.0.0.1:7790 commanderd`.
