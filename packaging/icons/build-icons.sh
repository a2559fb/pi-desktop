#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SVG="${ROOT_DIR}/assets/icons/app-icon.svg"
OUT_DIR="${ROOT_DIR}/assets/icons/app"
ICON_NAME="pi-coding-agent-desktop"
mkdir -p "${OUT_DIR}"

for size in 16 24 32 48 64 128 256 512 1024; do
  rsvg-convert -w "${size}" -h "${size}" "${SVG}" -o "${OUT_DIR}/${ICON_NAME}-${size}.png"
done

magick \
  "${OUT_DIR}/${ICON_NAME}-16.png" \
  "${OUT_DIR}/${ICON_NAME}-24.png" \
  "${OUT_DIR}/${ICON_NAME}-32.png" \
  "${OUT_DIR}/${ICON_NAME}-48.png" \
  "${OUT_DIR}/${ICON_NAME}-64.png" \
  "${OUT_DIR}/${ICON_NAME}-128.png" \
  "${OUT_DIR}/${ICON_NAME}-256.png" \
  "${OUT_DIR}/${ICON_NAME}.ico"

python3 - "${OUT_DIR}" "${ICON_NAME}" <<'PY'
import struct
import sys
from pathlib import Path

out_dir = Path(sys.argv[1])
name = sys.argv[2]
chunks = [
    (b"icp4", 16),
    (b"icp5", 32),
    (b"ic07", 128),
    (b"ic08", 256),
    (b"ic09", 512),
    (b"ic10", 1024),
    (b"ic11", 32),
    (b"ic12", 64),
    (b"ic13", 256),
    (b"ic14", 512),
]
payload = bytearray()
for kind, size in chunks:
    data = (out_dir / f"{name}-{size}.png").read_bytes()
    payload += kind + struct.pack(">I", len(data) + 8) + data
icns = b"icns" + struct.pack(">I", len(payload) + 8) + bytes(payload)
(out_dir / f"{name}.icns").write_bytes(icns)
PY

echo "Generated app icons in ${OUT_DIR}"
