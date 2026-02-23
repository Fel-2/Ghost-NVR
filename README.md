# Ghost NVR

Lightweight motion-activated NVR written in Rust. Uses **dual-stream architecture**:
- **Mainstream (high-res)**: Raw packet buffering without decoding
- **Substream (low-res)**: Decoded for motion detection

**Target:** 4 cameras on <200MB RAM and <10% CPU.

## Requirements

- Rust (stable)
- FFmpeg 4.4 libraries

## Building

```bash
./build.sh release
```

Or manually:
```bash
PKG_CONFIG_PATH=/usr/lib/ffmpeg4.4/pkgconfig cargo build --release
```

## Configuration

Edit `config.toml`:

```toml
[settings]
output_dir = "./recordings"
pre_record_seconds = 5
post_record_seconds = 10

[[cameras]]
name = "front_door"
mainstream_url = "rtsp://admin:password@192.168.1.100:554/live/ch0"
substream_url = "rtsp://admin:password@192.168.1.100:554/live/ch1"
pixel_threshold = 25       # Per-pixel sensitivity (0-255)
motion_threshold = 0.01    # Fraction of pixels that must change
```

## Running

```bash
./target/release/ghost-nvr
# Or with custom config:
./target/release/ghost-nvr /path/to/config.toml
```

Press `Ctrl+C` to stop gracefully.

## Architecture

```
┌─────────────────┐      ┌─────────────────┐
│   Detector      │      │    Recorder     │
│  (Substream)    │─────►│  (Mainstream)   │
│  Decode+Motion  │ Msg  │  Buffer Only    │
└─────────────────┘      └─────────────────┘
        │                        │
        ▼                        ▼
   Motion Events           Ring Buffer
   StartRecording          → MP4 File
   StopRecording
```
