#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
mode="${CHAT_BUILD_MODE:-local}"
shader_features=""
# GPUI normally compiles Metal shaders during the build. A cached Cargo tree can
# still make a usable local build without an installed Metal SDK by stitching
# the verified runtime shader source instead. Do not use this fallback when
# Metal is available: precompiled shaders remain the normal release path.
if ! xcrun --sdk macosx metal -v >/dev/null 2>&1; then
  shader_features="--features gpui/runtime_shaders"
  printf 'Metal SDK unavailable; using GPUI runtime shaders.\n' >&2
fi
printf '%s\n' 'CHAT_BUILD_STAGE Compile'
case "$mode" in
  debug) cargo build --locked $shader_features ;;
  local) cargo build --profile local --locked $shader_features ;;
  release) cargo build --release --locked $shader_features ;;
  *) printf "Unknown build mode: %s\n" "$mode" >&2; exit 1 ;;
esac
printf '%s\n' 'CHAT_BUILD_STAGE Bundle'
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
app="build/Chat.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "target/$mode/chat" "$app/Contents/MacOS/chat"
icon_key=""
if [ -f assets/AppIcon.icns ]; then
  cp assets/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
  icon_key="<key>CFBundleIconFile</key><string>AppIcon</string>"
fi
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>chat</string>
<key>CFBundleIdentifier</key><string>uk.co.degreat.Chat</string>
<key>CFBundleName</key><string>Chat</string>
<key>CFBundleDisplayName</key><string>Chat</string>
$icon_key
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleVersion</key><string>1</string>
<key>LSMinimumSystemVersion</key><string>12.0</string>
<key>NSHighResolutionCapable</key><true/>
<key>CFBundleURLTypes</key><array><dict>
<key>CFBundleURLName</key><string>uk.co.degreat.chat</string>
<key>CFBundleURLSchemes</key><array><string>uk.co.degreat.chat</string></array>
</dict></array>
<key>NSAppleEventsUsageDescription</key><string>Chat uses Automation and Accessibility to run workflows and assist across apps on your Mac.</string>
</dict></plist>
PLIST
# macOS remembers privacy grants (Documents, Screen Recording, ...) by the
# app's signature. An ad-hoc signature is just a hash of this build, so every
# update would look like a new app and ask again. A real identity keeps the
# grants across builds. In order: CHAT_SIGN_IDENTITY if set, else the identity
# saved by `install-app.sh --choose-identity` (if still in the keychain), else
# the first Developer ID or Apple Development certificate.
printf '%s\n' 'CHAT_BUILD_STAGE Sign'
saved_identity_file=".signing-identity"
identity="${CHAT_SIGN_IDENTITY:-}"
identities=$(security find-identity -v -p codesigning 2>/dev/null || true)
if [ -z "$identity" ] && [ -f "$saved_identity_file" ]; then
  saved=$(tr -d '[:space:]' < "$saved_identity_file")
  if [ -n "$saved" ] && printf '%s\n' "$identities" | grep -qF "$saved"; then
    identity="$saved"
  else
    printf 'Saved signing identity %s is no longer in the keychain; run install-app.sh --choose-identity to pick another.\n' "$saved" >&2
  fi
fi
if [ -z "$identity" ]; then
  for kind in "Developer ID Application" "Apple Development"; do
    identity=$(printf '%s\n' "$identities" | sed -n "s/.*\"\($kind: .*\)\"/\1/p" | head -n 1)
    [ -n "$identity" ] && break
  done
fi
if [ -z "$identity" ]; then
  identity="-"
fi
if [ "$identity" = "-" ]; then
  if [ "${CHAT_REQUIRE_SIGN_IDENTITY:-}" = "1" ]; then
    printf 'Replacing the signed Chat app requires a signing identity. Choose it with install-app.sh --choose-identity or set CHAT_SIGN_IDENTITY.\n' >&2
    exit 1
  fi
  printf 'No signing identity found: signing ad hoc, so macOS will ask for permissions again after each update.\n' >&2
fi
codesign --force --deep --sign "$identity" "$app"
printf 'Built %s (signed by %s)\n' "$app" "$identity"
