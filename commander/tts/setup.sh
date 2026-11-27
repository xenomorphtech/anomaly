#!/bin/sh
# One-time setup for the local Kokoro server: a venv with kokoro-onnx and the
# v1.0 model files (~340 MB) next to this script. Re-running is cheap.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
py=${PYTHON:-python3}
[ -x "$here/.venv/bin/python" ] || "$py" -m venv "$here/.venv"
"$here/.venv/bin/pip" install -q --upgrade pip
"$here/.venv/bin/pip" install -q "kokoro-onnx>=0.4.7" soundfile
mkdir -p "$here/models"
base=https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0
for f in kokoro-v1.0.onnx voices-v1.0.bin; do
  if [ ! -s "$here/models/$f" ]; then
    curl -fL --progress-bar -o "$here/models/$f.part" "$base/$f"
    mv -f "$here/models/$f.part" "$here/models/$f"
  fi
done
ls -la "$here/models"
echo "ok — run: $here/.venv/bin/python $here/kokoro_server.py"
