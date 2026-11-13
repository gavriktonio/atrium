#!/bin/sh
# The Today widget for macOS (ADR 0027), built with swiftc alone: Xcode is
# not needed, the Command Line Tools' SDK has WidgetKit and AppIntents.
#
#   build.sh                     build target/widget/{AtriumWidget.appex,libAtriumWidget.dylib}
#   build.sh embed Atrium.app    build, put both into the app and sign it
#   build.sh preview [today.json|-] [out-dir]
#                                render the widget to PNGs (invented data with -)
#
# Signing: APPLE_SIGNING_IDENTITY (as for `cargo tauri build`), else ad hoc.
# The extension is signed with Widget.entitlements, then the dylib, then
# the app, so the app's seal covers both.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../../.." && pwd)
out="$root/target/widget"
sdk=$(xcrun --show-sdk-path)
arch=$(uname -m)
version=$(sed -n 's/^ *"version": *"\([^"]*\)".*/\1/p' "$root/apps/edge/app/tauri.conf.json" | head -n 1)
identity=${APPLE_SIGNING_IDENTITY:--}
swiftc() { xcrun swiftc -sdk "$sdk" -O "$@"; }

build() {
  mkdir -p "$out"
  appex="$out/AtriumWidget.appex"
  rm -rf "$appex"
  mkdir -p "$appex/Contents/MacOS" "$appex/Contents/Resources"
  echo "building the widget extension ($arch)"
  # An extension starts in NSExtensionMain (as Xcode links it), not in the
  # binary's own main: without it the system's query crashes at launch.
  swiftc -parse-as-library -application-extension -module-name AtriumWidget \
    -target "$arch-apple-macos14.0" -Xlinker -e -Xlinker _NSExtensionMain \
    "$here"/Sources/*.swift -o "$appex/Contents/MacOS/AtriumWidget"
  # A new build number every build: macOS caches what a widget offers
  # (its sizes) per version and reads it again only when that changes.
  sed -e "s/\$(VERSION)/$version/g" -e "s/\$(BUILD)/$version.$(date +%Y%m%d%H%M%S)/g" \
    "$here/Info.plist" > "$appex/Contents/Info.plist"
  cp -R "$here/Resources/Metadata.appintents" "$appex/Contents/Resources/"
  # The hand-written intent metadata must name the types the binary has.
  for intent in StepTaskIntent CycleFilterIntent ToggleScopeIntent; do
    mangled="12AtriumWidget${#intent}${intent}V"
    grep -q "\"$mangled\"" "$appex/Contents/Resources/Metadata.appintents/extract.actionsdata" ||
      { echo "metadata lacks $mangled"; exit 1; }
    nm "$appex/Contents/MacOS/AtriumWidget" | grep -q "s$mangled" ||
      { echo "the extension has no $intent ($mangled)"; exit 1; }
  done
  echo "building the bridge"
  swiftc -parse-as-library -emit-library -module-name AtriumWidgetBridge \
    -target "$arch-apple-macos13.0" -Xlinker -install_name -Xlinker @rpath/libAtriumWidget.dylib \
    "$here/Bridge.swift" -o "$out/libAtriumWidget.dylib"
}

embed() {
  app=$1
  [ -d "$app/Contents/MacOS" ] || { echo "not an app bundle: $app"; exit 1; }
  build
  mkdir -p "$app/Contents/PlugIns" "$app/Contents/Frameworks"
  rm -rf "$app/Contents/PlugIns/AtriumWidget.appex"
  cp -R "$out/AtriumWidget.appex" "$app/Contents/PlugIns/"
  cp "$out/libAtriumWidget.dylib" "$app/Contents/Frameworks/"
  echo "signing with ${identity}"
  codesign --force --sign "$identity" --entitlements "$here/Widget.entitlements" \
    "$app/Contents/PlugIns/AtriumWidget.appex"
  codesign --force --sign "$identity" "$app/Contents/Frameworks/libAtriumWidget.dylib"
  codesign --force --sign "$identity" "$app"
  codesign --verify --strict --deep "$app"
  # A widget process still running from the old build would answer for the
  # new one (its sizes, its look) until it exits.
  pkill -x AtriumWidget || true
  echo "embedded in $app"
}

preview() {
  json=${1:--}
  dest=${2:-$out/preview}
  mkdir -p "$dest"
  srcs=$(ls "$here"/Sources/*.swift | grep -v '/Widget.swift$')
  # shellcheck disable=SC2086
  swiftc -parse-as-library -module-name AtriumWidget -target "$arch-apple-macos14.0" -D PREVIEW \
    $srcs "$here/preview/Render.swift" -o "$out/render"
  "$out/render" "$json" "$dest"
}

case "${1:-build}" in
  build) build ;;
  embed) embed "${2:?usage: build.sh embed path/to/Atrium.app}" ;;
  preview) shift; preview "$@" ;;
  *) echo "usage: build.sh [build | embed Atrium.app | preview [today.json] [out-dir]]"; exit 2 ;;
esac
