#!/bin/bash
set -e

APP_NAME="BandScope"
BIN_NAME="kitt-standalone"
BUNDLE_DIR="target/release/$APP_NAME.app"
PLIST_SRC="apps/kitt-visualizer/Info.plist"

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

if [ -f "$PLIST_SRC" ]; then
    cp "$PLIST_SRC" "$BUNDLE_DIR/Contents/Info.plist"
    PLIST="$BUNDLE_DIR/Contents/Info.plist"
    /usr/libexec/PlistBuddy -c "Set :CFBundleExecutable $BIN_NAME" "$PLIST" 2>/dev/null \
        || /usr/libexec/PlistBuddy -c "Add :CFBundleExecutable string $BIN_NAME" "$PLIST"
    /usr/libexec/PlistBuddy -c "Set :CFBundleName $APP_NAME" "$PLIST" 2>/dev/null \
        || /usr/libexec/PlistBuddy -c "Add :CFBundleName string $APP_NAME" "$PLIST"
fi

printf "APPL????" > "$BUNDLE_DIR/Contents/PkgInfo"

echo "Bundle created at: $BUNDLE_DIR"
echo "Opening..."
open "$BUNDLE_DIR"
