#!/bin/sh
# Builds the Prism desktop app on this Mac and installs it into /Applications, replacing the
# copy there. Only the app bundle is built, without the disk image, so no Finder window opens.
# Every run raises the patch number of the version (`version` in Cargo.toml and in
# src-tauri/tauri.conf.json; the build updates Cargo.lock) and prints the installed version at
# the end. A failed build puts the old version back; the installed copy is replaced only after
# the build succeeded.
# Usage: app/install-macos.sh
set -eu

APP_DIR=$(cd "$(dirname "$0")" && pwd)
APP_NAME=Prism.app
APP_PROCESS=prism-app
APP_IDENTIFIER=local.prism.desktop
BUILT="$APP_DIR/target/release/bundle/macos/$APP_NAME"
INSTALLED="/Applications/$APP_NAME"
QUIT_ATTEMPTS=50
# The files that carry the version, relative to the app directory.
VERSION_FILES="Cargo.toml Cargo.lock src-tauri/tauri.conf.json"

STEP="start"
BACKUP=""
report() {
  status=$?
  if [ "$status" -ne 0 ]; then
    # A version without an installed build is not kept.
    if [ -n "$BACKUP" ] && [ -z "${REPLACED:-}" ]; then
      for file in $VERSION_FILES; do
        cp "$BACKUP/$(basename "$file")" "$APP_DIR/$file"
      done
    fi
    echo "ERROR: failed while: $STEP (exit $status). /Applications was ${REPLACED:-not} changed." >&2
  fi
  if [ -n "$BACKUP" ]; then
    rm -rf "$BACKUP"
  fi
}
trap report EXIT

# Replaces the one line of `file` that matches `pattern` (a sed expression) and fails otherwise.
replace_line() {
  file=$1
  pattern=$2
  [ "$(sed -n "$pattern"p "$file" | wc -l)" -eq 1 ]
  sed "$pattern" "$file" > "$file.new"
  mv "$file.new" "$file"
}

STEP="check that this is a Mac"
[ "$(uname -s)" = "Darwin" ]

STEP="read the version in Cargo.toml"
OLD_VERSION=$(sed -n 's/^version = "\([0-9]*\.[0-9]*\.[0-9]*\)"$/\1/p' "$APP_DIR/Cargo.toml")
[ -n "$OLD_VERSION" ]
NEW_VERSION="${OLD_VERSION%.*}.$((${OLD_VERSION##*.} + 1))"

STEP="raise the version from $OLD_VERSION to $NEW_VERSION"
BACKUP=$(mktemp -d)
for file in $VERSION_FILES; do
  cp "$APP_DIR/$file" "$BACKUP/$(basename "$file")"
done
replace_line "$APP_DIR/Cargo.toml" "s/^version = \"$OLD_VERSION\"\$/version = \"$NEW_VERSION\"/"
replace_line "$APP_DIR/src-tauri/tauri.conf.json" "s/^  \"version\": \"$OLD_VERSION\",\$/  \"version\": \"$NEW_VERSION\",/"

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

STEP="read the installed version"
VERSION=$(/usr/libexec/PlistBuddy -c "Print :CFBundleShortVersionString" "$INSTALLED/Contents/Info.plist")
[ "$VERSION" = "$NEW_VERSION" ]

echo "All done: $INSTALLED is the new build, version $VERSION."
