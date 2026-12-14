#!/usr/bin/env bash
set -euo pipefail

REPO_DIR="$(cd "$(dirname "$0")/.." && pwd)"
APP_PATH="${1:-$REPO_DIR/VortexMac.app}"

APP_BASE="$(basename "$APP_PATH")"
case "$APP_PATH" in
  */)
    echo "error: app bundle path must not end with '/': $APP_PATH" >&2
    exit 1
    ;;
  *.app) ;;
  *)
    echo "error: app bundle path must end with .app: $APP_PATH" >&2
    exit 1
    ;;
esac
case "$APP_BASE" in
  ""|".app"|"..app"|*[[:space:]]".app")
    echo "error: invalid app bundle name: $APP_PATH" >&2
    exit 1
    ;;
esac

if [ "${SKIP_CARGO_BUILD:-0}" != "1" ]; then
  (cd "$REPO_DIR" && cargo build --release --bin vortex-mac && cargo build --release --features bridge --bin vortex-mac-bridge)
fi

CLI_BIN="$REPO_DIR/target/release/vortex-mac"
BRIDGE_BIN="$REPO_DIR/target/release/vortex-mac-bridge"
if [ ! -x "$CLI_BIN" ] || [ ! -x "$BRIDGE_BIN" ]; then
  echo "error: release binaries missing; run cargo build --release" >&2
  exit 1
fi

mkdir -p "$(dirname "$APP_PATH")"
rm -rf "$APP_PATH"
mkdir -p "$APP_PATH/Contents/MacOS" "$APP_PATH/Contents/Resources"

cp "$CLI_BIN" "$APP_PATH/Contents/MacOS/vortex-mac"
cp "$BRIDGE_BIN" "$APP_PATH/Contents/MacOS/vortex-mac-bridge"
cp "$REPO_DIR/packaging/macos/Info.plist" "$APP_PATH/Contents/Info.plist"

TMP_BUILD_DIR="$(mktemp -d /tmp/vortex-mac-appbuild.XXXXXX)"
trap 'rm -rf "$TMP_BUILD_DIR"' EXIT

SWIFT_ARCH="$(uname -m)"
/usr/bin/swiftc -O -parse-as-library \
  -target "${SWIFT_ARCH}-apple-macosx14.0" \
  -framework SwiftUI -framework AppKit -framework UniformTypeIdentifiers \
  -module-cache-path "$TMP_BUILD_DIR/swift-cache" \
  "$REPO_DIR/packaging/macos/VortexMacApp.swift" \
  -o "$APP_PATH/Contents/MacOS/VortexMac"

# Generate minimal native .icns icon using Python stdlib (ic07/ic08/ic09 PNG chunks).
python3 - "$APP_PATH/Contents/Resources/AppIcon.icns" <<'PY'
import math, struct, sys, zlib

def png_chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xffffffff)

def make_icon(size):
    rows = []
    half = size / 2.0
    for y in range(size):
        row = bytearray([0])
        dy = (y + 0.5 - half) / half
        for x in range(size):
            dx = (x + 0.5 - half) / half
            sq = (abs(dx) ** 4 + abs(dy) ** 4) ** 0.25
            if sq > 0.92:
                row.extend((0, 0, 0, 0))
                continue
            bg_r = int(24 + 14 * (1.0 - (dy + 1.0) * 0.5))
            bg_g = int(28 + 16 * (1.0 - (dy + 1.0) * 0.5))
            bg_b = int(42 + 24 * (1.0 - (dy + 1.0) * 0.5))
            def seg_dist(px, py, ax, ay, bx, by):
                vx, vy = bx - ax, by - ay
                wx, wy = px - ax, py - ay
                t = max(0.0, min(1.0, (wx * vx + wy * vy) / (vx * vx + vy * vy)))
                return math.hypot(px - (ax + t * vx), py - (ay + t * vy))
            d = min(
                seg_dist(dx, dy, -0.40, -0.36, 0.0, 0.42),
                seg_dist(dx, dy, 0.40, -0.36, 0.0, 0.42),
            )
            if d < 0.135:
                row.extend((242, 132, 46, 255))
            else:
                row.extend((bg_r, bg_g, bg_b, 255))
        rows.append(bytes(row))
    raw = b"".join(rows)
    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + png_chunk(b"IHDR", ihdr) + png_chunk(b"IDAT", zlib.compress(raw, 6)) + png_chunk(b"IEND", b"")

body = bytearray()
for tag, size in [(b"ic07", 128), (b"ic08", 256), (b"ic09", 512)]:
    png = make_icon(size)
    body.extend(tag + struct.pack(">I", 8 + len(png)) + png)
icns = b"icns" + struct.pack(">I", 8 + len(body)) + bytes(body)
with open(sys.argv[1], "wb") as f:
    f.write(icns)
PY

if [ "${REGISTER_NXM:-1}" = "1" ]; then
  LSREGISTER="/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"
  "$LSREGISTER" -f "$APP_PATH"
fi

echo "built $APP_PATH (CLI + GUI + nxm:// handler)"
