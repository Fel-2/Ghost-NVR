#!/bin/bash
# Build Ghost NVR with ffmpeg4.4 support
# Required on Arch Linux where ffmpeg 8.0 is default but lacks avfft.h

export PKG_CONFIG_PATH=/usr/lib/ffmpeg4.4/pkgconfig

if [ "$1" = "release" ]; then
    cargo build --release
    echo "Built: target/release/ghost-nvr"
else
    cargo build
    echo "Built: target/debug/ghost-nvr"
fi
