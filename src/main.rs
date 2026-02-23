//! Ghost NVR - Lightweight Motion-Activated Security Camera System
//!
//! Uses dual-stream architecture:
//! - Mainstream (high-res): Raw packet buffering, no decode
//! - Substream (low-res): Decode + motion detection

mod config;
mod detector;
mod recorder;
mod utils;

use anyhow::{Context, Result};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::signal;
use tracing::{error, info, Level};
use tracing_subscriber::FmtSubscriber;

use config::Config;
use detector::run_detector;
use recorder::{run_recorder_blocking, RecorderCommand};

#[tokio::main]
async fn main() -> Result<()> {
    // Initialize logging
    FmtSubscriber::builder()
        .with_max_level(Level::INFO)
        .with_target(false)
        .compact()
        .init();

    info!("Ghost NVR starting...");

    // Load configuration
    let config_path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "config.toml".to_string());

    let config = Config::load(&config_path)
        .with_context(|| format!("Failed to load config from: {}", config_path))?;

    info!("Loaded {} camera(s) from config", config.cameras.len());

    let output_dir = PathBuf::from(&config.settings.output_dir);
    let pre_record = config.settings.pre_record_seconds;
    let post_record = config.settings.post_record_seconds;

    // Shared shutdown signal
    let shutdown = Arc::new(AtomicBool::new(false));

    // Spawn worker pairs for each camera
    let mut handles = Vec::new();
    let mut sync_senders = Vec::new();

    for cam_config in config.cameras {
        let cam_name = cam_config.name.clone();
        info!("Starting workers for camera: {}", cam_name);

        // Use std sync channel directly - simpler and avoids async forwarding issues
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<RecorderCommand>();
        sync_senders.push(cmd_tx.clone());

        // Spawn recorder in blocking thread
        let recorder_config = cam_config.clone();
        let recorder_output = output_dir.clone();
        let recorder_shutdown = shutdown.clone();
        let recorder_handle = std::thread::spawn(move || {
            loop {
                if let Err(e) = run_recorder_blocking(
                    recorder_config.clone(),
                    recorder_output.clone(),
                    pre_record,
                    post_record,
                    cmd_rx,
                    recorder_shutdown.clone(),
                ) {
                    if recorder_shutdown.load(Ordering::Relaxed) {
                        break;
                    }
                    error!("[{}] Recorder error: {}, reconnecting...", recorder_config.name, e);
                    std::thread::sleep(Duration::from_secs(5));
                } else {
                    break;
                }
                // Need to recreate receiver - this is a limitation
                break;
            }
        });

        // Spawn detector task (async wrapper that internally uses a thread)
        let detector_config = cam_config.clone();
        let detector_tx = cmd_tx.clone();
        let detector_shutdown = shutdown.clone();
        let detector_handle = tokio::spawn(async move {
            loop {
                if let Err(e) = run_detector(
                    detector_config.clone(),
                    detector_tx.clone(),
                    detector_shutdown.clone(),
                )
                .await
                {
                    if detector_shutdown.load(Ordering::Relaxed) {
                        break;
                    }
                    error!("[{}] Detector error: {}, reconnecting...", detector_config.name, e);
                    tokio::time::sleep(Duration::from_secs(5)).await;
                } else {
                    break;
                }
            }
        });
        handles.push(detector_handle);

        // Store thread handle for shutdown
        let thread_handle = std::sync::Arc::new(std::sync::Mutex::new(Some(recorder_handle)));
        let _ = thread_handle; // We'll let it run until shutdown
    }

    info!("All cameras started. Press Ctrl+C to stop.");

    // Wait for shutdown signal
    signal::ctrl_c().await?;
    info!("Shutdown signal received, stopping all cameras...");

    // Set shutdown flag
    shutdown.store(true, Ordering::SeqCst);

    // Send shutdown command to all recorders
    for tx in sync_senders {
        let _ = tx.send(RecorderCommand::Shutdown);
    }

    // Wait for async tasks (with timeout)
    for handle in handles {
        let _ = tokio::time::timeout(Duration::from_secs(5), handle).await;
    }

    info!("Ghost NVR stopped.");
    Ok(())
}
