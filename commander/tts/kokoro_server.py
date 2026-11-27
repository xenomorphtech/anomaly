#!/usr/bin/env python3
"""Local Kokoro text-to-speech for the Commander frontend.

Speaks the OpenAI-style speech API that Kokoro-FastAPI also serves, so either
one can serve the Commander frontend, which looks for it on the daemon's host
at port 8880:

    POST /v1/audio/speech   {"input": "...", "voice": "af_heart",
                             "speed": 1.0, "response_format": "wav"}
                            -> audio/wav (16-bit mono, 24 kHz)
    GET  /v1/audio/voices   -> {"voices": [...]}
    GET  /health            -> {"ok": true}

Listens on 127.0.0.1:8880 by default (KOKORO_HOST / KOKORO_PORT). The model
files come from ./setup.sh (KOKORO_MODEL / KOKORO_VOICES override them).
Text is never logged.
"""

import io
import json
import os
import sys
import threading
import wave
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import numpy as np
from kokoro_onnx import Kokoro

HERE = os.path.dirname(os.path.abspath(__file__))
MODEL = os.environ.get("KOKORO_MODEL", os.path.join(HERE, "models", "kokoro-v1.0.onnx"))
VOICES = os.environ.get("KOKORO_VOICES", os.path.join(HERE, "models", "voices-v1.0.bin"))
HOST = os.environ.get("KOKORO_HOST", "127.0.0.1")
PORT = int(os.environ.get("KOKORO_PORT", "8880"))
DEFAULT_VOICE = os.environ.get("KOKORO_VOICE", "af_heart")
MAX_CHARS = 4000

kokoro = Kokoro(MODEL, VOICES)
VOICE_NAMES = sorted(kokoro.get_voices())
# onnxruntime sessions are thread-safe, but one synth at a time keeps the CPU
# free for everything else and keeps requests in arrival order
synth_lock = threading.Lock()


def lang_for(voice: str) -> str:
    # kokoro voice ids start with a language letter: a=US, b=UK English, ...
    return {
        "a": "en-us", "b": "en-gb", "e": "es", "f": "fr-fr", "h": "hi",
        "i": "it", "j": "ja", "p": "pt-br", "z": "cmn",
    }.get(voice[:1], "en-us")


def to_wav(samples: np.ndarray, rate: int) -> bytes:
    pcm = (np.clip(samples, -1.0, 1.0) * 32767.0).astype("<i2").tobytes()
    buf = io.BytesIO()
    with wave.open(buf, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(pcm)
    return buf.getvalue()


class Handler(BaseHTTPRequestHandler):
    server_version = "kokoro-commander/1"

    def log_message(self, fmt, *args):  # no request log: it would carry nothing useful
        pass

    def send_json(self, code: int, obj) -> None:
        body = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/health":
            self.send_json(200, {"ok": True, "voice": DEFAULT_VOICE})
        elif self.path.startswith("/v1/audio/voices"):
            self.send_json(200, {"voices": VOICE_NAMES})
        else:
            self.send_json(404, {"error": "not found"})

    def do_POST(self):
        if not self.path.startswith("/v1/audio/speech"):
            self.send_json(404, {"error": "not found"})
            return
        try:
            n = int(self.headers.get("Content-Length") or 0)
            req = json.loads(self.rfile.read(n) or b"{}")
        except (ValueError, json.JSONDecodeError):
            self.send_json(400, {"error": "body must be JSON"})
            return
        text = str(req.get("input") or "").strip()[:MAX_CHARS]
        voice = str(req.get("voice") or DEFAULT_VOICE)
        fmt = str(req.get("response_format") or "wav")
        try:
            speed = min(4.0, max(0.25, float(req.get("speed") or 1.0)))
        except (TypeError, ValueError):
            speed = 1.0
        if not text:
            self.send_json(400, {"error": "input is empty"})
            return
        if voice not in VOICE_NAMES:
            self.send_json(400, {"error": f"unknown voice {voice!r}", "voices": VOICE_NAMES})
            return
        if fmt not in ("wav", "pcm"):
            self.send_json(400, {"error": "response_format must be wav or pcm"})
            return
        try:
            with synth_lock:
                samples, rate = kokoro.create(text, voice=voice, speed=speed, lang=lang_for(voice))
        except Exception as e:  # a phonemizer/model failure must not kill the server
            self.send_json(500, {"error": f"synthesis failed: {e}"})
            return
        if fmt == "wav":
            body, ctype = to_wav(samples, rate), "audio/wav"
        else:
            body, ctype = (np.clip(samples, -1, 1) * 32767).astype("<i2").tobytes(), "audio/pcm"
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def main() -> None:
    srv = ThreadingHTTPServer((HOST, PORT), Handler)
    print(f"kokoro: {len(VOICE_NAMES)} voices, listening on http://{HOST}:{PORT}", file=sys.stderr, flush=True)
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
