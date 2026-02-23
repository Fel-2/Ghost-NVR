//! Recorder Module - The "Blind" Packet Hoarder
//! Connects to mainstream (high-res), buffers raw packets without decoding,
//! and dumps to MP4 when signaled.

use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use tracing::{debug, error, info, warn};

use crate::config::CameraConfig;
use crate::utils::timestamp_filename;

#[derive(Debug, Clone)]
pub enum RecorderCommand {
    StartRecording,
    StopRecording,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum RecorderState {
    Idle,
    Recording,
}

struct BufferedPacket {
    data: Vec<u8>,
    pts: i64,
    dts: i64,
    is_key: bool,
    timestamp: Instant,
}

struct RingBuffer {
    packets: VecDeque<BufferedPacket>,
    max_duration: Duration,
}

impl RingBuffer {
    fn new(max_duration: Duration) -> Self {
        Self {
            packets: VecDeque::with_capacity(500),
            max_duration,
        }
    }

    fn push(&mut self, packet: BufferedPacket) {
        let now = Instant::now();

        while let Some(front) = self.packets.front() {
            if now.duration_since(front.timestamp) > self.max_duration {
                self.packets.pop_front();
            } else {
                break;
            }
        }

        self.packets.push_back(packet);
    }

    fn drain_all(&mut self) -> Vec<BufferedPacket> {
        self.packets.drain(..).collect()
    }
}

struct RecordingContext {
    output_ctx: ffmpeg_next::format::context::Output,
    stream_index: usize,
    start_pts: Option<i64>,
}

impl RecordingContext {
    fn new(path: &PathBuf, codec_id: ffmpeg_next::codec::Id, params: ffmpeg_next::codec::Parameters) -> Result<Self> {
        let mut output_ctx = ffmpeg_next::format::output(path).context("Failed to create output file")?;

        let mut output_stream = output_ctx.add_stream(ffmpeg_next::encoder::find(codec_id))?;
        output_stream.set_parameters(params);

        output_ctx.write_header()?;

        info!("Created recording: {:?}", path);

        Ok(Self {
            output_ctx,
            stream_index: 0,
            start_pts: None,
        })
    }

    fn set_start_pts(&mut self, pts: i64) {
        if self.start_pts.is_none() {
            self.start_pts = Some(pts);
        }
    }

    fn write_packet(&mut self, pkt: &BufferedPacket) -> Result<()> {
        // Use the first packet's PTS as base if not already set
        if self.start_pts.is_none() {
            self.start_pts = Some(pkt.pts);
        }

        let start = self.start_pts.unwrap();
        let adjusted_pts = (pkt.pts - start).max(0);
        let adjusted_dts = (pkt.dts - start).max(0);

        let mut out_pkt = ffmpeg_next::Packet::copy(&pkt.data);
        out_pkt.set_stream(self.stream_index);
        out_pkt.set_pts(Some(adjusted_pts));
        out_pkt.set_dts(Some(adjusted_dts));
        if pkt.is_key {
            out_pkt.set_flags(ffmpeg_next::codec::packet::Flags::KEY);
        }

        out_pkt.write_interleaved(&mut self.output_ctx)?;
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        self.output_ctx.write_trailer()?;
        info!("Recording finished successfully");
        Ok(())
    }
}

fn recorder_thread(
    config: CameraConfig,
    output_dir: PathBuf,
    pre_record_secs: u64,
    post_record_secs: u64,
    cmd_rx: std::sync::mpsc::Receiver<RecorderCommand>,
    shutdown: Arc<AtomicBool>,
) {
    let cam_name = config.name.clone();

    if let Err(e) = run_recorder_blocking(config, output_dir, pre_record_secs, post_record_secs, cmd_rx, shutdown) {
        error!("[{}] Recorder error: {}", cam_name, e);
    }
}

pub fn run_recorder_blocking(
    config: CameraConfig,
    output_dir: PathBuf,
    pre_record_secs: u64,
    post_record_secs: u64,
    cmd_rx: std::sync::mpsc::Receiver<RecorderCommand>,
    shutdown: Arc<AtomicBool>,
) -> Result<()> {
    info!("[{}] Recorder starting...", config.name);

    fs::create_dir_all(&output_dir)?;

    let mut state = RecorderState::Idle;
    let mut ring_buffer = RingBuffer::new(Duration::from_secs(pre_record_secs));
    let mut cooldown_start: Option<Instant> = None;
    let cooldown_duration = Duration::from_secs(post_record_secs);
    let mut current_recording: Option<RecordingContext> = None;

    ffmpeg_next::init().context("Failed to initialize FFmpeg")?;

    let mut options = ffmpeg_next::Dictionary::new();
    options.set("rtsp_transport", "tcp");
    options.set("stimeout", "5000000");

    info!("[{}] Connecting to mainstream: {}", config.name, config.mainstream_url);

    let mut input_ctx = ffmpeg_next::format::input_with_dictionary(&config.mainstream_url, options)
        .context("Failed to open mainstream RTSP")?;

    let video_stream = input_ctx
        .streams()
        .best(ffmpeg_next::media::Type::Video)
        .context("No video stream found")?;

    let video_stream_index = video_stream.index();
    let codec_id = video_stream.parameters().id();
    let codec_params = video_stream.parameters();

    info!(
        "[{}] Connected! Stream index: {}, Codec: {:?}",
        config.name, video_stream_index, codec_id
    );

    loop {
        if shutdown.load(Ordering::Relaxed) {
            info!("[{}] Shutdown signal", config.name);
            break;
        }

        // Check for commands (non-blocking)
        match cmd_rx.try_recv() {
            Ok(RecorderCommand::StartRecording) => {
                info!("[{}] Received StartRecording command", config.name);
                if state == RecorderState::Idle {
                    info!("[{}] Motion! Starting recording...", config.name);
                    state = RecorderState::Recording;
                    cooldown_start = None;

                    let filename = format!("{}_{}.mp4", config.name, timestamp_filename());
                    let filepath = output_dir.join(&filename);
                    info!("[{}] Creating file: {:?}", config.name, filepath);

                    match RecordingContext::new(&filepath, codec_id, codec_params.clone()) {
                        Ok(rec) => {
                            current_recording = Some(rec);

                            let buffered = ring_buffer.drain_all();
                            info!("[{}] Flushing {} buffered packets", config.name, buffered.len());
                            if let Some(ref mut r) = current_recording {
                                for pkt in buffered {
                                    let _ = r.write_packet(&pkt);
                                }
                            }
                        }
                        Err(e) => {
                            error!("[{}] Failed to create recording: {}", config.name, e);
                            state = RecorderState::Idle;
                        }
                    }
                }
                cooldown_start = None;
            }
            Ok(RecorderCommand::StopRecording) => {
                info!("[{}] Received StopRecording command", config.name);
                if state == RecorderState::Recording && cooldown_start.is_none() {
                    info!("[{}] Motion stopped, starting cooldown...", config.name);
                    cooldown_start = Some(Instant::now());
                }
            }
            Ok(RecorderCommand::Shutdown) => {
                info!("[{}] Shutdown command", config.name);
                break;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                warn!("[{}] Command channel disconnected", config.name);
                break;
            }
        }

        // Check cooldown timer
        if state == RecorderState::Recording {
            if let Some(start) = cooldown_start {
                if start.elapsed() >= cooldown_duration {
                    info!("[{}] Cooldown complete, stopping recording", config.name);
                    state = RecorderState::Idle;
                    cooldown_start = None;

                    if let Some(rec) = current_recording.take() {
                        let _ = rec.finish();
                    }
                }
            }
        }

        // Read next packet
        let mut packet = ffmpeg_next::Packet::empty();
        match packet.read(&mut input_ctx) {
            Ok(()) => {
                if packet.stream() != video_stream_index {
                    continue;
                }

                let buffered = BufferedPacket {
                    data: packet.data().map(|d| d.to_vec()).unwrap_or_default(),
                    pts: packet.pts().unwrap_or(0),
                    dts: packet.dts().unwrap_or(0),
                    is_key: packet.is_key(),
                    timestamp: Instant::now(),
                };

                match state {
                    RecorderState::Idle => {
                        ring_buffer.push(buffered);
                    }
                    RecorderState::Recording => {
                        if let Some(ref mut rec) = current_recording {
                            let _ = rec.write_packet(&buffered);
                        }
                    }
                }
            }
            Err(e) => {
                error!("[{}] Error reading packet: {}", config.name, e);
                return Err(e.into());
            }
        }
    }

    if let Some(rec) = current_recording.take() {
        let _ = rec.finish();
    }

    info!("[{}] Recorder stopped", config.name);
    Ok(())
}
