#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_NAME="Pipit Term"
BIN_NAME="pipit-term"
MCP_BIN_NAME="pipit-mcp"
WORKSPACE_VERSION="$(sed -nE 's/^version[[:space:]]*=[[:space:]]*"([^"]+)"/\1/p' "${ROOT_DIR}/Cargo.toml" | head -n 1)"
VERSION="${PIPIT_VERSION:-${WORKSPACE_VERSION:-0.1.0}}"
export PIPIT_VERSION="$VERSION"
VERSION="${VERSION#v}"
if [[ ! "${VERSION}" =~ ^[A-Za-z0-9][A-Za-z0-9.+_-]*$ ]]; then
    echo "Error: invalid release version label: ${VERSION}" >&2
    exit 1
fi
BUNDLE_ID="com.pipit.tty"
ICONSET_ROOT=""
STAGING_DIR=""
cleanup() {
    [[ -n "${ICONSET_ROOT}" ]] && rm -rf "${ICONSET_ROOT}"
    [[ -n "${STAGING_DIR}" ]] && rm -rf "${STAGING_DIR}"
}
trap cleanup EXIT
MACOS_TARGET="${PIPIT_MACOS_TARGET:-}"
if [[ -n "${MACOS_TARGET}" ]]; then
    case "${MACOS_TARGET}" in
        aarch64-apple-darwin) ARCH="arm64" ;;
        x86_64-apple-darwin) ARCH="x86_64" ;;
        *)
            echo "Error: unsupported macOS target triple: ${MACOS_TARGET}" >&2
            exit 1
            ;;
    esac
else
    ARCH="$(uname -m)"
fi

DIST_DIR="${PIPIT_DIST_DIR:-${ROOT_DIR}/dist}"
APP_DIR="${DIST_DIR}/${APP_NAME}.app"
CONTENTS_DIR="${APP_DIR}/Contents"
MACOS_DIR="${CONTENTS_DIR}/MacOS"
RESOURCES_DIR="${CONTENTS_DIR}/Resources"
DMG_PATH="${DIST_DIR}/Pipit-Term-${VERSION}-macos-${ARCH}.dmg"

CARGO_FLAGS=(--release --locked --package pipit-app --bin "${BIN_NAME}" --manifest-path "${ROOT_DIR}/Cargo.toml")
if [[ -n "${MACOS_TARGET}" ]]; then
    CARGO_FLAGS+=(--target "${MACOS_TARGET}")
fi
if [[ "${PIPIT_OFFLINE:-0}" == "1" ]]; then
    CARGO_FLAGS+=(--offline)
fi

if [[ -n "${MACOS_TARGET}" ]]; then
    echo "==> Building release binary (${BIN_NAME}) for ${MACOS_TARGET}..."
else
    echo "==> Building release binary (${BIN_NAME})..."
fi
cargo build "${CARGO_FLAGS[@]}"

if [[ -n "${MACOS_TARGET}" ]]; then
    BIN_PATH="${ROOT_DIR}/target/${MACOS_TARGET}/release/${BIN_NAME}"
else
    BIN_PATH="${ROOT_DIR}/target/release/${BIN_NAME}"
fi
if [[ ! -f "${BIN_PATH}" ]]; then
    echo "Error: release binary not found at ${BIN_PATH}" >&2
    exit 1
fi

echo "==> Assembling ${APP_DIR}..."
rm -rf "${APP_DIR}"
mkdir -p "${MACOS_DIR}" "${RESOURCES_DIR}"

cp "${BIN_PATH}" "${MACOS_DIR}/${BIN_NAME}"
chmod +x "${MACOS_DIR}/${BIN_NAME}"
ln -sf "${BIN_NAME}" "${MACOS_DIR}/${MCP_BIN_NAME}"

PREBUILT_ICNS="${ROOT_DIR}/assets/icons/pipit-term.icns"
ICON_PNG="${ROOT_DIR}/assets/icons/pipit-term-1024.png"
ICON_ICNS="${RESOURCES_DIR}/AppIcon.icns"
if [[ -f "${PREBUILT_ICNS}" ]]; then
    echo "==> Using prebuilt macOS HIG AppIcon.icns from ${PREBUILT_ICNS}..."
    cp "${PREBUILT_ICNS}" "${ICON_ICNS}"
elif [[ -f "${ICON_PNG}" ]] && command -v sips >/dev/null 2>&1; then
    echo "==> Generating macOS AppIcon.icns from ${ICON_PNG}..."
    ICONSET_ROOT="$(mktemp -d /tmp/pipit-iconset.XXXXXX)"
    ICONSET_DIR="${ICONSET_ROOT}/AppIcon.iconset"
    mkdir -p "${ICONSET_DIR}"
    sips -s format png -z 16 16     "${ICON_PNG}" --out "${ICONSET_DIR}/icon_16x16.png" >/dev/null
    sips -s format png -z 32 32     "${ICON_PNG}" --out "${ICONSET_DIR}/icon_16x16@2x.png" >/dev/null
    sips -s format png -z 32 32     "${ICON_PNG}" --out "${ICONSET_DIR}/icon_32x32.png" >/dev/null
    sips -s format png -z 64 64     "${ICON_PNG}" --out "${ICONSET_DIR}/icon_32x32@2x.png" >/dev/null
    sips -s format png -z 128 128   "${ICON_PNG}" --out "${ICONSET_DIR}/icon_128x128.png" >/dev/null
    sips -s format png -z 256 256   "${ICON_PNG}" --out "${ICONSET_DIR}/icon_128x128@2x.png" >/dev/null
    sips -s format png -z 256 256   "${ICON_PNG}" --out "${ICONSET_DIR}/icon_256x256.png" >/dev/null
    sips -s format png -z 512 512   "${ICON_PNG}" --out "${ICONSET_DIR}/icon_256x256@2x.png" >/dev/null
    sips -s format png -z 512 512   "${ICON_PNG}" --out "${ICONSET_DIR}/icon_512x512.png" >/dev/null
    cp "${ICON_PNG}" "${ICONSET_DIR}/icon_512x512@2x.png"

    if ! (command -v iconutil >/dev/null 2>&1 && iconutil -c icns "${ICONSET_DIR}" -o "${ICON_ICNS}" 2>/dev/null); then
        python3 - "${ICONSET_DIR}" "${ICON_ICNS}" <<'PYEOF'
import os, struct, sys
iconset, out_path = sys.argv[1], sys.argv[2]
slots = [
    (b"icp4", "icon_16x16.png"),
    (b"ic11", "icon_16x16@2x.png"),
    (b"icp5", "icon_32x32.png"),
    (b"ic12", "icon_32x32@2x.png"),
    (b"ic07", "icon_128x128.png"),
    (b"ic13", "icon_128x128@2x.png"),
    (b"ic08", "icon_256x256.png"),
    (b"ic14", "icon_256x256@2x.png"),
    (b"ic09", "icon_512x512.png"),
    (b"ic10", "icon_512x512@2x.png"),
]
chunks = []
for ostype, fname in slots:
    data = open(os.path.join(iconset, fname), "rb").read()
    chunks.append(ostype + struct.pack(">I", len(data) + 8) + data)
body = b"".join(chunks)
with open(out_path, "wb") as f:
    f.write(b"icns" + struct.pack(">I", len(body) + 8) + body)
PYEOF
    fi
    rm -rf "${ICONSET_ROOT}"
fi

cat > "${CONTENTS_DIR}/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>${APP_NAME}</string>
    <key>CFBundleExecutable</key>
    <string>${BIN_NAME}</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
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
    <key>CFBundleURLTypes</key>
    <array>
        <dict>
            <key>CFBundleURLName</key>
            <string>${BUNDLE_ID}.connection</string>
            <key>CFBundleTypeRole</key>
            <string>Viewer</string>
            <key>CFBundleURLSchemes</key>
            <array><string>pipit</string><string>ssh</string><string>telnet</string></array>
        </dict>
    </array>
    <key>CFBundleVersion</key>
    <string>${VERSION}</string>
    <key>LSMinimumSystemVersion</key>
    <string>13.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key>
    <true/>
</dict>
</plist>
EOF

echo "==> Ad-hoc code signing ${APP_DIR}..."
if command -v codesign >/dev/null 2>&1; then
    codesign --force --deep --sign - "${APP_DIR}"
fi

echo "==> Creating DMG image at ${DMG_PATH}..."
rm -f "${DMG_PATH}"
if command -v hdiutil >/dev/null 2>&1; then
    STAGING_DIR="$(mktemp -d /tmp/pipit-dmg.XXXXXX)"
    cp -R "${APP_DIR}" "${STAGING_DIR}/"
    ln -s /Applications "${STAGING_DIR}/Applications"
    hdiutil create -volname "${APP_NAME}" -srcfolder "${STAGING_DIR}" -ov -format ULMO "${DMG_PATH}"
fi

echo ""
echo "Packaging complete:"
echo "  App Bundle: ${APP_DIR}"
if [[ -f "${DMG_PATH}" ]]; then
    echo "  DMG Image:  ${DMG_PATH}"
fi
