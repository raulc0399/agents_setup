#!/bin/sh
# Builds the Prism desktop app on this Mac and installs it into /Applications, replacing the
# copy there. Only the app bundle is built, without the disk image, so no Finder window opens.
# The installed copy is replaced only after the build succeeded.
# Usage: app/install-macos.sh
set -eu

APP_DIR=$(cd "$(dirname "$0")" && pwd)
APP_NAME=Prism.app
APP_PROCESS=prism-app
APP_IDENTIFIER=local.prism.desktop
BUILT="$APP_DIR/target/release/bundle/macos/$APP_NAME"
INSTALLED="/Applications/$APP_NAME"
QUIT_ATTEMPTS=50

STEP="start"
report() {
  status=$?
  if [ "$status" -ne 0 ]; then
    echo "ERROR: failed while: $STEP (exit $status). /Applications was ${REPLACED:-not} changed." >&2
  fi
}
trap report EXIT

STEP="check that this is a Mac"
[ "$(uname -s)" = "Darwin" ]

STEP="build the app bundle"
(cd "$APP_DIR/src-tauri" && cargo tauri build --bundles app)

STEP="find the built app at $BUILT"
[ -d "$BUILT" ]

STEP="quit the running Prism"
if pgrep -x "$APP_PROCESS" >/dev/null; then
  osascript -e "tell application id \"$APP_IDENTIFIER\" to quit"
  attempt=0
  while pgrep -x "$APP_PROCESS" >/dev/null; do
    attempt=$((attempt + 1))
    [ "$attempt" -lt "$QUIT_ATTEMPTS" ]
    sleep 0.2
  done
fi

STEP="replace $INSTALLED"
REPLACED="already"
rm -rf "$INSTALLED"
ditto "$BUILT" "$INSTALLED"

STEP="check the installed app"
[ -x "$INSTALLED/Contents/MacOS/$APP_PROCESS" ]

echo "All done: $INSTALLED is the new build."
