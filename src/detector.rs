//! Detector Module - The Watchdog
//! Connects to substream (low-res), decodes frames, and performs motion detection.

use anyhow::{Context, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;


use tracing::{debug, error, info, warn};

use crate::config::CameraConfig;
use crate::recorder::RecorderCommand;

/// Motion detection state
struct MotionDetector {
    prev_frame: Option<Vec<u8>>,
    width: u32,
    height: u32,
    pixel_threshold: u8,
    motion_threshold: f32,
    motion_active: bool,
}

impl MotionDetector {
    fn new(pixel_threshold: u8, motion_threshold: f32) -> Self {
        Self {
            prev_frame: None,
            width: 0,
            height: 0,
            pixel_threshold,
            motion_threshold,
            motion_active: false,
        }
    }

    fn process_frame(&mut self, frame: &[u8], width: u32, height: u32) -> (bool, f32) {
        if self.width != width || self.height != height {
            self.width = width;
            self.height = height;
            self.prev_frame = None;
        }

        let (motion_detected, change_ratio) = if let Some(ref prev) = self.prev_frame {
            self.detect_motion(prev, frame)
        } else {
            (false, 0.0)
        };

        self.prev_frame = Some(self.apply_blur(frame, width, height));

        if motion_detected {
            self.motion_active = true;
        } else {
            self.motion_active = false;
        }

        (motion_detected, change_ratio)
    }

    fn detect_motion(&self, prev: &[u8], curr: &[u8]) -> (bool, f32) {
        if prev.len() != curr.len() {
            return (false, 0.0);
        }

        let total_pixels = prev.len();
        let mut changed_pixels = 0usize;

        for (p, c) in prev.iter().zip(curr.iter()) {
            let diff = (*p as i16 - *c as i16).unsigned_abs() as u8;
            if diff > self.pixel_threshold {
                changed_pixels += 1;
            }
        }

        let change_ratio = changed_pixels as f32 / total_pixels as f32;
        (change_ratio > self.motion_threshold, change_ratio)
    }

    fn apply_blur(&self, frame: &[u8], width: u32, height: u32) -> Vec<u8> {
        let w = width as usize;
        let h = height as usize;
        let mut blurred = vec![0u8; frame.len()];

        for y in 1..h.saturating_sub(1) {
            for x in 1..w.saturating_sub(1) {
                let idx = y * w + x;

                let sum: u32 = frame[(y - 1) * w + (x - 1)] as u32
                    + frame[(y - 1) * w + x] as u32 * 2
                    + frame[(y - 1) * w + (x + 1)] as u32
                    + frame[y * w + (x - 1)] as u32 * 2
                    + frame[y * w + x] as u32 * 4
                    + frame[y * w + (x + 1)] as u32 * 2
                    + frame[(y + 1) * w + (x - 1)] as u32
                    + frame[(y + 1) * w + x] as u32 * 2
                    + frame[(y + 1) * w + (x + 1)] as u32;

                blurred[idx] = (sum / 16) as u8;
            }
        }

        for x in 0..w {
            blurred[x] = frame[x];
            if h > 1 {
                blurred[(h - 1) * w + x] = frame[(h - 1) * w + x];
            }
        }
        for y in 0..h {
            blurred[y * w] = frame[y * w];
            if w > 1 {
                blurred[y * w + w - 1] = frame[y * w + w - 1];
            }
        }

        blurred
    }

    fn is_motion_active(&self) -> bool {
        self.motion_active
    }

    fn clear_motion(&mut self) {
        self.motion_active = false;
    }
}

fn extract_grayscale(frame: &ffmpeg_next::frame::Video) -> Vec<u8> {
    let y_plane = frame.data(0);
    let stride = frame.stride(0);
    let width = frame.width() as usize;
    let height = frame.height() as usize;

    let mut grayscale = Vec::with_capacity(width * height);

    for y in 0..height {
        let row_start = y * stride;
        grayscale.extend_from_slice(&y_plane[row_start..row_start + width]);
    }

    grayscale
}

fn downscale(data: &[u8], src_width: u32, src_height: u32, dst_width: u32, dst_height: u32) -> Vec<u8> {
    let sw = src_width as usize;
    let sh = src_height as usize;
    let dw = dst_width as usize;
    let dh = dst_height as usize;

    let mut result = vec![0u8; dw * dh];

    let scale_x = sw as f32 / dw as f32;
    let scale_y = sh as f32 / dh as f32;

    for dy in 0..dh {
        for dx in 0..dw {
            let sx = ((dx as f32 + 0.5) * scale_x) as usize;
            let sy = ((dy as f32 + 0.5) * scale_y) as usize;

            result[dy * dw + dx] = data[sy.min(sh - 1) * sw + sx.min(sw - 1)];
        }
    }

    result
}

enum DetectorEvent {
    MotionStart,
    MotionStop,
    Error(String),
    Shutdown,
}

fn detector_thread(
    config: CameraConfig,
    event_tx: std::sync::mpsc::Sender<DetectorEvent>,
    shutdown: Arc<AtomicBool>,
) {
    let cam_name = config.name.clone();

    if let Err(e) = run_detector_blocking(config, &event_tx, &shutdown) {
        error!("[{}] Detector error: {}", cam_name, e);
        let _ = event_tx.send(DetectorEvent::Error(e.to_string()));
    }
}

fn run_detector_blocking(
    config: CameraConfig,
    event_tx: &std::sync::mpsc::Sender<DetectorEvent>,
    shutdown: &Arc<AtomicBool>,
) -> Result<()> {
    info!("[{}] Detector starting...", config.name);

    ffmpeg_next::init().context("Failed to initialize FFmpeg")?;

    let mut options = ffmpeg_next::Dictionary::new();
    options.set("rtsp_transport", "tcp");
    options.set("stimeout", "5000000");

    info!("[{}] Connecting to substream: {}", config.name, config.substream_url);

    let mut input_ctx = ffmpeg_next::format::input_with_dictionary(&config.substream_url, options)
        .context("Failed to open substream RTSP")?;

    let video_stream = input_ctx
        .streams()
        .best(ffmpeg_next::media::Type::Video)
        .context("No video stream found")?;

    let video_stream_index = video_stream.index();
    let params = video_stream.parameters();

    let decoder_ctx = ffmpeg_next::codec::context::Context::from_parameters(params)
        .context("Failed to create decoder context")?;
    let mut decoder = decoder_ctx.decoder().video().context("Failed to open video decoder")?;

    info!(
        "[{}] Connected! Resolution: {}x{}, Codec: {:?}",
        config.name,
        decoder.width(),
        decoder.height(),
        decoder.id()
    );

    let mut motion_detector = MotionDetector::new(config.pixel_threshold, config.motion_threshold);
    let mut decoded_frame = ffmpeg_next::frame::Video::empty();

    let target_width = 320u32.min(decoder.width());
    let target_height = 180u32.min(decoder.height());
    let frame_width = decoder.width();
    let frame_height = decoder.height();

    let mut frame_count = 0u64;
    let mut motion_sent = false;

    loop {
        if shutdown.load(Ordering::Relaxed) {
            info!("[{}] Shutdown signal received", config.name);
            let _ = event_tx.send(DetectorEvent::Shutdown);
            break;
        }

        let mut packet = ffmpeg_next::Packet::empty();

        match packet.read(&mut input_ctx) {
            Ok(()) => {
                if packet.stream() != video_stream_index {
                    continue;
                }

                if let Err(e) = decoder.send_packet(&packet) {
                    warn!("[{}] Failed to send packet to decoder: {}", config.name, e);
                    continue;
                }

                while decoder.receive_frame(&mut decoded_frame).is_ok() {
                    frame_count += 1;

                    if frame_count % 3 != 0 {
                        continue;
                    }

                    let grayscale = extract_grayscale(&decoded_frame);

                    // Log every 30 processed frames (roughly every 6 seconds at 15fps/3)
                    if frame_count % 90 == 0 {
                        info!("[{}] Processing frame {}, grayscale size: {} bytes", 
                            config.name, frame_count, grayscale.len());
                    }

                    let (processed, proc_width, proc_height) = if frame_width > target_width
                        || frame_height > target_height
                    {
                        let scaled = downscale(&grayscale, frame_width, frame_height, target_width, target_height);
                        (scaled, target_width, target_height)
                    } else {
                        (grayscale, frame_width, frame_height)
                    };

                    let (motion, change_ratio) = motion_detector.process_frame(&processed, proc_width, proc_height);

                    // Log change ratio periodically
                    if frame_count % 90 == 0 {
                        info!("[{}] Change ratio: {:.4} (threshold: {})", 
                            config.name, change_ratio, config.motion_threshold);
                    }

                    if motion && !motion_sent {
                        info!("[{}] Motion detected! Change ratio: {:.4}", config.name, change_ratio);
                        let _ = event_tx.send(DetectorEvent::MotionStart);
                        motion_sent = true;
                    } else if !motion && motion_sent {
                        info!("[{}] Motion stopped", config.name);
                        let _ = event_tx.send(DetectorEvent::MotionStop);
                        motion_sent = false;
                        motion_detector.clear_motion();
                    }
                }
            }
            Err(ffmpeg_next::Error::Eof) => {
                info!("[{}] End of stream", config.name);
                break;
            }
            Err(e) => {
                error!("[{}] Error reading packet: {}", config.name, e);
                return Err(e.into());
            }
        }
    }

    info!("[{}] Detector stopped", config.name);
    Ok(())
}

pub async fn run_detector(
    config: CameraConfig,
    cmd_tx: std::sync::mpsc::Sender<RecorderCommand>,
    shutdown: Arc<AtomicBool>,
) -> Result<()> {
    let cam_name = config.name.clone();

    let (event_tx, event_rx) = std::sync::mpsc::channel();

    let thread_shutdown = shutdown.clone();
    let handle = thread::spawn(move || {
        detector_thread(config, event_tx, thread_shutdown);
    });

    loop {
        match event_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(DetectorEvent::MotionStart) => {
                info!("[{}] Sending StartRecording to recorder", cam_name);
                if cmd_tx.send(RecorderCommand::StartRecording).is_err() {
                    error!("[{}] Failed to send StartRecording command", cam_name);
                    break;
                }
            }
            Ok(DetectorEvent::MotionStop) => {
                info!("[{}] Sending StopRecording to recorder", cam_name);
                if cmd_tx.send(RecorderCommand::StopRecording).is_err() {
                    error!("[{}] Failed to send StopRecording command", cam_name);
                    break;
                }
            }
            Ok(DetectorEvent::Error(e)) => {
                error!("[{}] Detector thread error: {}", cam_name, e);
                return Err(anyhow::anyhow!(e));
            }
            Ok(DetectorEvent::Shutdown) => {
                break;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if shutdown.load(Ordering::Relaxed) {
                    break;
                }
                continue;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                break;
            }
        }
    }

    let _ = handle.join();
    Ok(())
}

