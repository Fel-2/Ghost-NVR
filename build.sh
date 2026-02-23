#!/bin/bash

export PKG_CONFIG_PATH=/usr/lib/ffmpeg4.4/pkgconfig

if [ "$1" = "release" ]; then
    cargo build --release
    echo "Built: target/release/ghost-nvr"
else
    cargo build
    echo "Built: target/debug/ghost-nvr"
fi
