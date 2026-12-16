#!/bin/sh
set -eu

repo_root=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
source_app="$repo_root/build/Chat.app"
install_dir="${CHAT_INSTALL_DIR:-/Applications}"
destination="$install_dir/Chat.app"

usage() {
  cat <<USAGE
Usage: $(basename "$0") [--choose-identity]

Builds Chat.app, signs it and installs it to \$CHAT_INSTALL_DIR (default /Applications).

  --choose-identity  List the code-signing identities in your keychain and pick
                     the one to sign with. The choice is saved to
                     .signing-identity and reused by later builds.
  -h, --help         Show this help.

\$CHAT_SIGN_IDENTITY, if set, overrides the saved choice. With neither, the build
signs with the first Developer ID or Apple Development certificate it finds.
USAGE
}

choose_identity=false
for arg in "$@"; do
  case "$arg" in
    --choose-identity) choose_identity=true ;;
    -h|--help) usage; exit 0 ;;
    *) printf 'Unknown option: %s\n\n' "$arg" >&2; usage >&2; exit 1 ;;
  esac
done

if [ "$(uname -s)" != "Darwin" ]; then
  printf 'Chat can only be installed as an app on macOS.\n' >&2
  exit 1
fi

# Prints the team (OU) and organisation (O) of the certificate with SHA-1 $1,
# since two identities can share a name across teams.
certificate_team() {
  security find-certificate -a -Z -p 2>/dev/null \
    | awk -v h="$1" '/^SHA-1 hash:/ { p = ($3 == h); next } p { print } p && /-----END/ { exit }' \
    | openssl x509 -noout -subject -nameopt sep_multiline,utf8 2>/dev/null \
    | awk -F= '/^ *OU=/ { ou = $2 } /^ *O=/ { o = $2 } END { if (ou != "") printf "team %s%s", ou, (o != "" ? ", " o : "") }'
}

pick_identity() {
  list=$(security find-identity -v -p codesigning 2>/dev/null \
    | sed -n 's/^ *[0-9][0-9]*) \([0-9A-F]\{40\}\) "\(.*\)"$/\1 \2/p')
  if [ -z "$list" ]; then
    printf 'No code-signing identities found in your keychain; the app will be signed ad hoc.\n' >&2
    return
  fi
  current=""
  [ -f "$repo_root/.signing-identity" ] && current=$(tr -d '[:space:]' < "$repo_root/.signing-identity")
  printf 'Code-signing identities:\n'
  count=0
  while IFS= read -r line; do
    count=$((count + 1))
    hash=${line%% *}
    name=${line#* }
    team=$(certificate_team "$hash")
    marker=""
    [ "$hash" = "$current" ] && marker=" (current)"
    printf '  %d) %s%s\n     %s%s\n' "$count" "$name" "$marker" "$hash" "${team:+  [$team]}"
  done <<EOF_LIST
$list
EOF_LIST
  while :; do
    printf 'Sign with [1-%d]: ' "$count"
    read -r choice < /dev/tty || exit 1
    case "$choice" in
      ''|*[!0-9]*) ;;
      *) [ "$choice" -ge 1 ] && [ "$choice" -le "$count" ] && break ;;
    esac
    printf 'Enter a number between 1 and %d.\n' "$count"
  done
  chosen=$(printf '%s\n' "$list" | sed -n "${choice}p")
  CHAT_SIGN_IDENTITY="${chosen%% *}"
  export CHAT_SIGN_IDENTITY
  printf '%s\n' "$CHAT_SIGN_IDENTITY" > "$repo_root/.signing-identity"
  printf 'Saved %s; later builds will sign with it.\n' "${chosen#* }"
}

if $choose_identity; then
  pick_identity
fi

printf '%s\n' 'CHAT_BUILD_STAGE Check'
# Do not replace a verified signed installation with an ad-hoc build: doing so
# changes its identity and discards macOS privacy grants. Preserve its signer
# when that certificate is still available, otherwise fail before overwrite.
if [ -d "$destination" ] && codesign --verify --deep --strict "$destination" 2>/dev/null; then
  installed_signature=$(codesign -dvvv "$destination" 2>&1)
  installed_identity=$(printf '%s\n' "$installed_signature" | sed -nE 's/^Authority=(Developer ID Application: .+|Apple Development: .+)$/\1/p' | head -n 1)
  if [ -z "$installed_identity" ] && ! printf '%s\n' "$installed_signature" | grep -q '^Signature=adhoc$'; then
    printf 'Verified installed Chat.app uses an unrecognized signing identity; refusing to replace it with a different signature.\n' >&2
    exit 1
  fi
  if [ -n "$installed_identity" ] && [ -z "${CHAT_SIGN_IDENTITY:-}" ]; then
    CHAT_SIGN_IDENTITY="$installed_identity"
    export CHAT_SIGN_IDENTITY
  fi
  if [ -n "$installed_identity" ]; then
    CHAT_REQUIRE_SIGN_IDENTITY=1
    export CHAT_REQUIRE_SIGN_IDENTITY
  fi
fi

"$repo_root/scripts/build-app.sh"
codesign --verify --deep --strict "$source_app"

printf '%s\n' 'CHAT_BUILD_STAGE Install'
if [ ! -d "$install_dir" ]; then
  if ! mkdir -p "$install_dir" 2>/dev/null; then
    printf 'Creating %s requires administrator access.\n' "$install_dir"
    sudo mkdir -p "$install_dir"
  fi
fi

if [ -w "$install_dir" ] && { [ ! -e "$destination" ] || [ -w "$destination" ]; }; then
  ditto "$source_app" "$destination"
else
  printf 'Installing to %s requires administrator access.\n' "$install_dir"
  sudo ditto "$source_app" "$destination"
fi

printf '%s\n' 'CHAT_BUILD_STAGE Verify'
codesign --verify --deep --strict "$destination"
printf 'Installed %s\n' "$destination"

# The old build keeps running until it is restarted. Offer to do that in a
# small panel. Later, Escape, no answer within a minute, or no screen to show
# it on all leave Chat as it is.
if pgrep -xf "$destination/Contents/MacOS/chat" >/dev/null 2>&1; then
  build_line=""
  if commit=$(git -C "$repo_root" rev-parse --short HEAD 2>/dev/null); then
    branch=$(git -C "$repo_root" branch --show-current 2>/dev/null || true)
    build_line="${branch:+$branch · }$commit"
  fi
  answer=$(osascript -l JavaScript "$repo_root/scripts/restart-prompt.js" \
    "$destination/Contents/Resources/AppIcon.icns" "$build_line" 2>/dev/null) || answer=""
  if [ "$answer" = restart ]; then
    # A normal quit, as with Cmd-Q, so Chat cleans up after itself.
    osascript -e 'tell application id "uk.co.degreat.chat" to quit' >/dev/null 2>&1 || true
    tries=0
    while pgrep -xf "$destination/Contents/MacOS/chat" >/dev/null 2>&1 && [ "$tries" -lt 20 ]; do
      sleep 0.5
      tries=$((tries + 1))
    done
    if pgrep -xf "$destination/Contents/MacOS/chat" >/dev/null 2>&1; then
      printf 'Chat did not quit. Quit it yourself, then open it again.\n' >&2
    else
      open "$destination"
      printf 'Reopened Chat.\n'
    fi
  else
    printf 'Reopen Chat to use the new build.\n'
  fi
fi
