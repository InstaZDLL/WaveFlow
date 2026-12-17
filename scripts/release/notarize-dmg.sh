#!/usr/bin/env bash
# Notarize the macOS disk image and staple its ticket.
#
# `tauri build` notarizes and staples WaveFlow.app, then builds the DMG from
# that app and signs the DMG with the Developer ID, but never submits the DMG
# itself. The app inside passes Gatekeeper on its own ticket; the image a
# browser downloads carries none, and Gatekeeper's assessment of it fails.
# This script submits the DMG, waits for Apple's verdict, staples the ticket
# into the file the release ships, and fails unless Gatekeeper then accepts
# the image as notarized.
#
# Usage: notarize-dmg.sh <bundle dir>   the bundler's output, holding dmg/
# Env:   APPLE_ID, APPLE_PASSWORD (an app-specific password), APPLE_TEAM_ID
#
# Run by release.yml and by the standby .gitlab-ci.yml, both only when
# MACOS_NOTARIZE is true, after the app's signature has been verified and
# before prepare-assets.py copies the DMG into dist-release/.
set -euo pipefail

bundle_dir=${1:?usage: notarize-dmg.sh <bundle dir>}
: "${APPLE_ID:?APPLE_ID is not set}"
: "${APPLE_PASSWORD:?APPLE_PASSWORD is not set}"
: "${APPLE_TEAM_ID:?APPLE_TEAM_ID is not set}"

shopt -s nullglob
dmgs=("$bundle_dir"/dmg/*.dmg)
shopt -u nullglob
if [ "${#dmgs[@]}" -ne 1 ]; then
  echo "::error::Expected one .dmg under $bundle_dir/dmg, found ${#dmgs[@]}" >&2
  exit 1
fi
dmg=${dmgs[0]}
echo "[notarize] $dmg"

# Apple accepts an unsigned image too, but Gatekeeper's assessment below
# reads the image's own signature: check it is there before the upload.
codesign --verify --strict --verbose=2 "$dmg"

auth=(--apple-id "$APPLE_ID" --password "$APPLE_PASSWORD" --team-id "$APPLE_TEAM_ID")

# `submit --wait` exits 0 on an Invalid verdict, and a timeout leaves no
# status at all, so the verdict is read from the JSON, never from the exit
# code. `|| true` keeps the output of a failed upload for the message below.
result=$(xcrun notarytool submit "$dmg" "${auth[@]}" --wait --timeout 1h --output-format json || true)
read -r submission_id status < <(
  printf '%s' "$result" | python3 -c '
import json, sys
try:
    d = json.load(sys.stdin)
except ValueError:
    d = {}
print(d.get("id") or "-", d.get("status") or "-")
'
) || true
# An interpreter that ends its lines with CRLF would leave a carriage return
# on the status, which then never equals "Accepted".
status=${status%$'\r'}
submission_id=${submission_id:--} status=${status:--}
echo "[notarize] submission $submission_id: $status"
if [ "$status" != "Accepted" ]; then
  printf '%s\n' "$result" >&2
  if [ "$submission_id" != "-" ]; then
    xcrun notarytool log "$submission_id" "${auth[@]}" >&2 || true
  fi
  echo "::error::The DMG was not notarized (status: $status)" >&2
  exit 1
fi

# The ticket can take a moment to be served after the verdict; a first
# "Record not found" from the stapler is that delay, not a refusal.
for attempt in 1 2 3; do
  if xcrun stapler staple "$dmg"; then
    break
  fi
  if [ "$attempt" -eq 3 ]; then
    echo "::error::Could not staple the notarization ticket to the DMG" >&2
    exit 1
  fi
  sleep 30
done
xcrun stapler validate "$dmg"

# `|| true`: a refusal must reach the message below, not stop the script
# before the assessment is printed.
assessment=$(spctl --assess --type open --context context:primary-signature --verbose=4 "$dmg" 2>&1 || true)
echo "$assessment"
if ! printf '%s\n' "$assessment" | grep -Fx "source=Notarized Developer ID" >/dev/null; then
  echo "::error::Gatekeeper does not accept the DMG as notarized" >&2
  exit 1
fi
