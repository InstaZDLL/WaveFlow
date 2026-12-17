#!/usr/bin/env bash
# Test bench for scripts/release/notarize-dmg.sh, runnable on Linux or Git Bash:
#
#   bash scripts/tests/notarize-dmg.test.sh
#
# No Mac and no Apple credentials: xcrun (notarytool, stapler), codesign,
# spctl and sleep are replaced by fakes in a temporary PATH, each told how to
# answer through FAKE_* variables and logging every call. What this proves is
# the script's logic: which verdicts it accepts, when it asks for the notary
# log, how often it tries to staple, and that only Gatekeeper's "Notarized
# Developer ID" lets it pass. What it cannot prove is how Apple's tools really
# answer; that happens in the release run. python3 is the real one.

set -u

HERE=$(cd "$(dirname "$0")" && pwd)
SCRIPT="$HERE/../release/notarize-dmg.sh"
ROOT=$(mktemp -d "${TMPDIR:-/tmp}/waveflow-notarize-test.XXXXXX")
trap 'rm -rf "$ROOT"' EXIT

FAKEBIN="$ROOT/bin"
mkdir -p "$FAKEBIN"

fake() {
  cat >"$FAKEBIN/$1"
  chmod +x "$FAKEBIN/$1"
}

fake codesign <<'EOF'
#!/usr/bin/env bash
echo "codesign $*" >>"$FAKE_LOG"
exit "${FAKE_CODESIGN_RC:-0}"
EOF

fake sleep <<'EOF'
#!/usr/bin/env bash
echo "sleep $*" >>"$FAKE_LOG"
EOF

# FAKE_SUBMIT: accepted | invalid | timeout | upload
# FAKE_STAPLE_FAILS: how many staple calls fail before one succeeds
fake xcrun <<'EOF'
#!/usr/bin/env bash
echo "xcrun $*" >>"$FAKE_LOG"
case "$1 $2" in
  "notarytool submit")
    case "${FAKE_SUBMIT:-accepted}" in
      accepted) echo '{"id":"sub-1","status":"Accepted","message":"Processing complete"}' ;;
      invalid) echo '{"id":"sub-1","status":"Invalid","message":"Processing complete"}' ;;
      timeout)
        echo '{"id":"sub-1","message":"Timeout of 3600 second(s) was reached before processing completed."}'
        exit 124
        ;;
      upload)
        echo 'Error: HTTP status code: 401. Unable to authenticate.' >&2
        exit 69
        ;;
    esac
    ;;
  "notarytool log") echo '{"status":"Invalid","issues":[{"message":"fake issue"}]}' ;;
  "stapler staple")
    tries=$(grep -c "stapler staple" "$FAKE_LOG")
    if [ "$tries" -le "${FAKE_STAPLE_FAILS:-0}" ]; then
      echo "The staple and validate action failed! Error 65." >&2
      exit 65
    fi
    echo "The staple and validate action worked!"
    ;;
  "stapler validate") echo "The validate action worked!" ;;
esac
EOF

# FAKE_GATEKEEPER: notarized | unnotarized
fake spctl <<'EOF'
#!/usr/bin/env bash
echo "spctl $*" >>"$FAKE_LOG"
if [ "${FAKE_GATEKEEPER:-notarized}" = notarized ]; then
  echo "WaveFlow.dmg: accepted" >&2
  echo "source=Notarized Developer ID" >&2
else
  echo "WaveFlow.dmg: rejected" >&2
  echo "source=Unnotarized Developer ID" >&2
  exit 3
fi
EOF

PASS=0
FAIL=0
CASE=""
CASE_NAME=""
RC=0

# new_case <name> [number of DMGs, default 1]
new_case() {
  CASE_NAME=$1
  CASE="$ROOT/case-$PASS-$FAIL-$RANDOM"
  mkdir -p "$CASE/bundle/dmg"
  local i
  for ((i = 1; i <= ${2:-1}; i++)); do
    touch "$CASE/bundle/dmg/WaveFlow_$i.dmg"
  done
  : >"$CASE/log"
}

# run [VAR=value ...]: the script, with the credentials set unless a case
# blanks them, and the fakes first in PATH.
run() {
  env FAKE_LOG="$CASE/log" PATH="$FAKEBIN:$PATH" \
    APPLE_ID=dev@example.invalid APPLE_PASSWORD=fake APPLE_TEAM_ID=TEAM000000 \
    "$@" bash "$SCRIPT" "$CASE/bundle" >"$CASE/out" 2>"$CASE/err"
  RC=$?
}

check() {
  local what=$1
  shift
  if "$@"; then
    PASS=$((PASS + 1))
  else
    FAIL=$((FAIL + 1))
    echo "FAIL [$CASE_NAME] $what"
    echo "  stdout: $(tr '\n' '|' <"$CASE/out")"
    echo "  stderr: $(tr '\n' '|' <"$CASE/err")"
    echo "  calls:  $(tr '\n' '|' <"$CASE/log")"
  fi
}

calls() { grep -c -- "$1" "$CASE/log"; }
says() { grep -q -- "$1" "$CASE/out" "$CASE/err"; }

new_case "accepted"
run
check "exit 0" [ "$RC" = 0 ]
check "checks the image's signature first" [ "$(head -n 1 "$CASE/log" | cut -c1-17)" = "codesign --verify" ]
check "waits for the verdict" says "submission sub-1: Accepted"
check "staples once" [ "$(calls 'stapler staple')" = 1 ]
check "validates the ticket" [ "$(calls 'stapler validate')" = 1 ]
check "asks Gatekeeper about the image" [ "$(calls 'spctl --assess --type open')" = 1 ]
check "no notary log on success" [ "$(calls 'notarytool log')" = 0 ]

new_case "invalid verdict"
run FAKE_SUBMIT=invalid
check "exit 1" [ "$RC" = 1 ]
check "says the status" says "not notarized (status: Invalid)"
check "prints the notary log" says "fake issue"
check "does not staple" [ "$(calls 'stapler staple')" = 0 ]

new_case "timeout"
run FAKE_SUBMIT=timeout
check "exit 1" [ "$RC" = 1 ]
check "a missing status is not a verdict" says "not notarized (status: -)"
check "asks the log of the submission" [ "$(calls 'notarytool log sub-1')" = 1 ]
check "does not staple" [ "$(calls 'stapler staple')" = 0 ]

new_case "failed upload"
run FAKE_SUBMIT=upload
check "exit 1" [ "$RC" = 1 ]
check "keeps the tool's message" says "Unable to authenticate"
check "no submission, no log asked" [ "$(calls 'notarytool log')" = 0 ]

new_case "ticket served on the second try"
run FAKE_STAPLE_FAILS=1
check "exit 0" [ "$RC" = 0 ]
check "staples twice" [ "$(calls 'stapler staple')" = 2 ]
check "waits once between them" [ "$(calls 'sleep 30')" = 1 ]

new_case "ticket never served"
run FAKE_STAPLE_FAILS=3
check "exit 1" [ "$RC" = 1 ]
check "three tries" [ "$(calls 'stapler staple')" = 3 ]
check "two waits" [ "$(calls 'sleep 30')" = 2 ]
check "says it could not staple" says "Could not staple"
check "Gatekeeper not asked" [ "$(calls 'spctl')" = 0 ]

new_case "Gatekeeper refuses"
run FAKE_GATEKEEPER=unnotarized
check "exit 1" [ "$RC" = 1 ]
check "prints the assessment" says "source=Unnotarized Developer ID"
check "says why" says "does not accept the DMG as notarized"

new_case "unsigned image"
run FAKE_CODESIGN_RC=1
check "exit non-zero" [ "$RC" != 0 ]
check "nothing submitted" [ "$(calls 'notarytool')" = 0 ]

new_case "no image" 0
run
check "exit 1" [ "$RC" = 1 ]
check "says so" says "found 0"
check "nothing submitted" [ "$(calls 'notarytool')" = 0 ]

new_case "two images" 2
run
check "exit 1" [ "$RC" = 1 ]
check "says so" says "found 2"

new_case "missing credentials"
run APPLE_PASSWORD=
check "exit non-zero" [ "$RC" != 0 ]
check "names the variable" says "APPLE_PASSWORD is not set"
check "nothing submitted" [ "$(calls 'notarytool')" = 0 ]

echo "notarize-dmg: $PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]
