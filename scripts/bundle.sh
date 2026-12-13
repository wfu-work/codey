#!/bin/sh
# Build a debug (or `release`) app bundle at the requested path.
set -e
APP=${2:-}
cd "$(dirname "$0")/.."
PROFILE=${1:-debug}
if [ "$PROFILE" = release ]; then
    cargo build --release
    ICON=codey
    BUNDLE_ID=ai.codey.desktop
    NAME=Codey
else
    cargo build
    ICON=codey-dev
    # A separate identity so macOS never mixes the dev build up with the
    # installed app (Dock, `open`, permissions).
    BUNDLE_ID=ai.codey.desktop.dev
    NAME="Codey Dev"
fi
APP=${APP:-target/codey.app}
case "$APP" in
    *.app) ;;
    *) echo 'Expected an output path ending in .app' >&2; exit 1 ;;
esac
VERSION=$(cargo pkgid -p codey --locked | sed 's/.*[#@]//')
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "target/$PROFILE/codey" "$APP/Contents/MacOS/codey"
IMC_BIN="${CODEY_IMC_BIN:-$HOME/.codey/bin/imc}"
if [ -f "$IMC_BIN" ]; then
    cp "$IMC_BIN" "$APP/Contents/MacOS/imc"
    chmod +x "$APP/Contents/MacOS/imc"
fi
cp "assets/$ICON.icns" "$APP/Contents/Resources/"
ICON_ENTRY="<key>CFBundleIconFile</key><string>$ICON</string>"
if [ -d "assets/$ICON.icon" ] && command -v xcrun >/dev/null 2>&1 && xcrun --find actool >/dev/null 2>&1; then
    PARTIAL_PLIST=$(mktemp)
    case "$APP" in
        /*) APP_ABS="$APP" ;;
        *) APP_ABS="$PWD/$APP" ;;
    esac
    xcrun actool "$PWD/assets/$ICON.icon" \
        --compile "$APP_ABS/Contents/Resources" \
        --app-icon "$ICON" \
        --include-all-app-icons \
        --enable-on-demand-resources NO \
        --development-region en \
        --target-device mac \
        --minimum-deployment-target 11.0 \
        --platform macosx \
        --output-partial-info-plist "$PARTIAL_PLIST" >/dev/null
    rm -f "$PARTIAL_PLIST"
    ICON_ENTRY="$ICON_ENTRY<key>CFBundleIconName</key><string>$ICON</string>"
fi
sed -e "s|@NAME@|$NAME|g" -e "s|@BUNDLE_ID@|$BUNDLE_ID|g" \
    -e "s|@VERSION@|$VERSION|g" -e "s|@ICON_ENTRY@|$ICON_ENTRY|g" \
    packaging/macos/Info.plist.in > "$APP/Contents/Info.plist"
# Debug builds need their own bundle identity for macOS privacy prompts too.
# The release pipeline signs the finished bundle after adding Sparkle.
if [ "$PROFILE" != release ]; then
    /usr/bin/codesign --force --sign - --identifier "$BUNDLE_ID" "$APP"
fi
echo "$APP"
