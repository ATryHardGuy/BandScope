#!/bin/bash
set -e

VST_NAME="KITT Visualizer.vst3"
VST_DIR="$HOME/Library/Audio/Plug-Ins/VST3/$VST_NAME"

echo "Building VST3..."
cargo build --release -p kitt-vst

echo "Bundling VST3..."
rm -rf "$VST_DIR"
mkdir -p "$VST_DIR/Contents/MacOS"

cp target/release/libkitt_vst.dylib "$VST_DIR/Contents/MacOS/kitt-vst"

cat << PLIST > "$VST_DIR/Contents/Info.plist"
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>kitt-vst</string>
    <key>CFBundleIdentifier</key>
    <string>com.retrowave.kitt-vst</string>
    <key>CFBundleName</key>
    <string>KITT Visualizer</string>
    <key>CFBundlePackageType</key>
    <string>BNDL</string>
</dict>
</plist>
PLIST

echo "VST3 installed to: $VST_DIR"
