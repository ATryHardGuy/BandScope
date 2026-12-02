#!/bin/bash
set -e

APP_NAME="BandScope"
BIN_NAME="kitt-standalone"
BUNDLE_DIR="target/release/$APP_NAME.app"
PLIST_SRC="apps/kitt-visualizer/Info.plist"
ICONSET_SRC="build/BandScope.iconset"
ICNS_OUT="$BUNDLE_DIR/Contents/Resources/$APP_NAME.icns"

echo "Building Release ($BIN_NAME)..."
cargo build --release --bin "$BIN_NAME"

echo "Creating .app bundle..."
rm -rf "$BUNDLE_DIR"
mkdir -p "$BUNDLE_DIR/Contents/MacOS"
mkdir -p "$BUNDLE_DIR/Contents/Resources"

BINARY_PATH="target/release/$BIN_NAME"
if [ ! -f "$BINARY_PATH" ]; then
    echo "Error: Could not find compiled binary at $BINARY_PATH!"
    exit 1
fi

cp "$BINARY_PATH" "$BUNDLE_DIR/Contents/MacOS/$BIN_NAME"
chmod +x "$BUNDLE_DIR/Contents/MacOS/$BIN_NAME"

HAS_ICON=0
if [ -d "$ICONSET_SRC" ] && command -v iconutil >/dev/null 2>&1; then
    iconutil -c icns "$ICONSET_SRC" -o "$ICNS_OUT"
    if [ -f "$ICNS_OUT" ]; then
        HAS_ICON=1
    fi
fi

if [ -f "$PLIST_SRC" ]; then
    cp "$PLIST_SRC" "$BUNDLE_DIR/Contents/Info.plist"
    PLIST="$BUNDLE_DIR/Contents/Info.plist"
    /usr/libexec/PlistBuddy -c "Set :CFBundleExecutable $BIN_NAME" "$PLIST" 2>/dev/null \
        || /usr/libexec/PlistBuddy -c "Add :CFBundleExecutable string $BIN_NAME" "$PLIST"
    /usr/libexec/PlistBuddy -c "Set :CFBundleName $APP_NAME" "$PLIST" 2>/dev/null \
        || /usr/libexec/PlistBuddy -c "Add :CFBundleName string $APP_NAME" "$PLIST"
    /usr/libexec/PlistBuddy -c "Set :NSMicrophoneUsageDescription BandScope needs microphone access to analyze live audio." "$PLIST" 2>/dev/null \
        || /usr/libexec/PlistBuddy -c "Add :NSMicrophoneUsageDescription string BandScope needs microphone access to analyze live audio." "$PLIST"
    if [ "$HAS_ICON" -eq 1 ]; then
        /usr/libexec/PlistBuddy -c "Set :CFBundleIconFile $APP_NAME" "$PLIST" 2>/dev/null \
            || /usr/libexec/PlistBuddy -c "Add :CFBundleIconFile string $APP_NAME" "$PLIST"
    fi
fi

printf "APPL????" > "$BUNDLE_DIR/Contents/PkgInfo"

if command -v codesign >/dev/null 2>&1; then
    codesign --force --deep --sign - "$BUNDLE_DIR"
fi

echo "Bundle created at: $BUNDLE_DIR"
echo "Opening..."
open "$BUNDLE_DIR"