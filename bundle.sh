#!/bin/bash
set -e

APP_NAME="KITT Voice Box"
BUNDLE_DIR="target/release/$APP_NAME.app"

echo "Building Release..."
cargo build --release -p kitt-visualizer

echo "Creating .app bundle..."
rm -rf "$BUNDLE_DIR"
mkdir -p "$BUNDLE_DIR/Contents/MacOS"
mkdir -p "$BUNDLE_DIR/Contents/Resources"

# Cargo might put the binary directly in release or in release/deps
# We will find it dynamically to be safe.
BINARY_PATH=$(find target/release -maxdepth 2 -type f -name "kitt-visualizer" | head -n 1)

if [ -z "$BINARY_PATH" ]; then
    echo "Error: Could not find the compiled kitt-visualizer binary!"
    exit 1
fi

echo "Copying binary from $BINARY_PATH..."
cp "$BINARY_PATH" "$BUNDLE_DIR/Contents/MacOS/"

echo "Copying Info.plist..."
cp apps/kitt-visualizer/Info.plist "$BUNDLE_DIR/Contents/"

# Generate a basic PkgInfo file
echo "APPL????" > "$BUNDLE_DIR/Contents/PkgInfo"

echo "Bundle created at: $BUNDLE_DIR"
echo "Opening..."
open "$BUNDLE_DIR"