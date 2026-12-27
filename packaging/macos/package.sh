#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
APP_ID="pi-coding-agent-desktop"
APP_NAME="Pi Coding Agent Desktop"
BUNDLE_ID="io.github.a2559fb.pi-coding-agent-desktop"
ARM64_BINARY="${1:-${ROOT_DIR}/target/aarch64-apple-darwin/release/${APP_ID}}"
X64_BINARY="${2:-${ROOT_DIR}/target/x86_64-apple-darwin/release/${APP_ID}}"
OUT_DIR="${3:-${ROOT_DIR}/dist}"

if [[ "${ARM64_BINARY}" != /* ]]; then
  ARM64_BINARY="${ROOT_DIR}/${ARM64_BINARY}"
fi
if [[ "${X64_BINARY}" != /* ]]; then
  X64_BINARY="${ROOT_DIR}/${X64_BINARY}"
fi
if [[ "${OUT_DIR}" != /* ]]; then
  OUT_DIR="${ROOT_DIR}/${OUT_DIR}"
fi
if [[ ! -f "${ARM64_BINARY}" ]]; then
  echo "arm64 release binary not found: ${ARM64_BINARY}" >&2
  exit 1
fi
if [[ ! -f "${X64_BINARY}" ]]; then
  echo "x86_64 release binary not found: ${X64_BINARY}" >&2
  exit 1
fi
if ! command -v lipo >/dev/null 2>&1; then
  echo "lipo is required to build the universal macOS binary" >&2
  exit 1
fi
if ! command -v hdiutil >/dev/null 2>&1; then
  echo "hdiutil is required to build the macOS DMG" >&2
  exit 1
fi

VERSION="$(
  awk -F'"' '
    /^\[package\]/ { in_package = 1; next }
    /^\[/ { in_package = 0 }
    in_package && /^version[[:space:]]*=/ { print $2; exit }
  ' "${ROOT_DIR}/Cargo.toml"
)"
if [[ -z "${VERSION}" ]]; then
  echo "Unable to read package version from Cargo.toml" >&2
  exit 1
fi
MAC_VERSION="${VERSION//-/.}"
WORK_DIR="$(mktemp -d)"
trap 'rm -rf "${WORK_DIR}"' EXIT
mkdir -p "${OUT_DIR}"

UNIVERSAL_BINARY="${WORK_DIR}/${APP_ID}"
lipo -create "${ARM64_BINARY}" "${X64_BINARY}" -output "${UNIVERSAL_BINARY}"
chmod 755 "${UNIVERSAL_BINARY}"

APP_DIR="${WORK_DIR}/${APP_NAME}.app"
mkdir -p "${APP_DIR}/Contents/MacOS" "${APP_DIR}/Contents/Resources"
install -m755 "${UNIVERSAL_BINARY}" "${APP_DIR}/Contents/MacOS/${APP_ID}"

mkdir -p "${APP_DIR}/Contents/Resources/extensions/pi-desktop-bridge"
install -m644 "${ROOT_DIR}/extensions/pi-desktop-bridge/package.json" \
  "${APP_DIR}/Contents/Resources/extensions/pi-desktop-bridge/package.json"
cp -R "${ROOT_DIR}/extensions/pi-desktop-bridge/src" \
  "${APP_DIR}/Contents/Resources/extensions/pi-desktop-bridge/src"
find "${APP_DIR}/Contents/Resources/extensions/pi-desktop-bridge" -type d -exec chmod 755 {} +
find "${APP_DIR}/Contents/Resources/extensions/pi-desktop-bridge" -type f -exec chmod 644 {} +

install -m644 "${ROOT_DIR}/assets/icons/app/${APP_ID}.icns" \
  "${APP_DIR}/Contents/Resources/${APP_ID}.icns"

cat > "${APP_DIR}/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>${APP_NAME}</string>
  <key>CFBundleExecutable</key>
  <string>${APP_ID}</string>
  <key>CFBundleIconFile</key>
  <string>${APP_ID}.icns</string>
  <key>CFBundleIdentifier</key>
  <string>${BUNDLE_ID}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>${APP_NAME}</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${MAC_VERSION}</string>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.developer-tools</string>
  <key>LSMinimumSystemVersion</key>
  <string>11.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSPrincipalClass</key>
  <string>NSApplication</string>
</dict>
</plist>
PLIST
printf 'APPL????' > "${APP_DIR}/Contents/PkgInfo"

if command -v codesign >/dev/null 2>&1; then
  codesign --force --deep --sign - "${APP_DIR}" >/dev/null 2>&1 || true
fi

DMG_STAGE="${WORK_DIR}/dmg"
mkdir -p "${DMG_STAGE}"
cp -R "${APP_DIR}" "${DMG_STAGE}/"
ln -s /Applications "${DMG_STAGE}/Applications"

hdiutil create \
  -volname "${APP_NAME}" \
  -srcfolder "${DMG_STAGE}" \
  -ov -format UDZO \
  "${OUT_DIR}/${APP_ID}-${VERSION}-macos-universal.dmg" >/dev/null

echo "macOS DMG written to ${OUT_DIR}/${APP_ID}-${VERSION}-macos-universal.dmg"
