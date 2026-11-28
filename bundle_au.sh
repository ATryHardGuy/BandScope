#!/usr/bin/env bash
set -euo pipefail

cargo build --release -p retrowave-au-bridge

COMPONENT_DIR="$HOME/Library/Audio/Plug-Ins/Components/KITT Visualizer.component"
MACOS_DIR="$COMPONENT_DIR/Contents/MacOS"

rm -rf "$COMPONENT_DIR"
mkdir -p "$MACOS_DIR"

cp "crates/retrowave-au-bridge/Info.plist" "$COMPONENT_DIR/Contents/Info.plist"

clang++ \
  -std=c++17 \
  -fobjc-arc \
  -O2 \
  -bundle \
  -I"au-wrapper" \
  "au-wrapper/KittVisualizerAU.mm" \
  "target/release/libretrowave_au_bridge.a" \
  -framework Foundation \
  -framework AudioToolbox \
  -framework AVFoundation \
  -framework CoreAudio \
  -o "$MACOS_DIR/KITT Visualizer"

echo "Installed AU component to: $COMPONENT_DIR"