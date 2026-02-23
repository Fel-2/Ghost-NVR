//! Configuration module for Ghost NVR
//! Handles TOML config file parsing for camera settings.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::fs;
use std::path::Path;

/// Global NVR settings
#[derive(Debug, Deserialize, Clone)]
pub struct Settings {
    /// Directory to save recordings
    pub output_dir: String,
    /// Seconds of video to keep before motion (ring buffer)
    #[serde(default = "default_pre_record")]
    pub pre_record_seconds: u64,
    /// Seconds to keep recording after motion stops
    #[serde(default = "default_post_record")]
    pub post_record_seconds: u64,
}

fn default_pre_record() -> u64 {
    5
}

fn default_post_record() -> u64 {
    10
}

/// Configuration for a single camera
#[derive(Debug, Deserialize, Clone)]
pub struct CameraConfig {
    /// Friendly name for the camera
    pub name: String,
    /// High-resolution stream URL (not decoded, just buffered)
    pub mainstream_url: String,
    /// Low-resolution stream URL (decoded for motion detection)
    pub substream_url: String,
    /// Per-pixel change threshold (0-255)
    #[serde(default = "default_pixel_threshold")]
    pub pixel_threshold: u8,
    /// Fraction of pixels that must change to trigger motion (0.0-1.0)
    #[serde(default = "default_motion_threshold")]
    pub motion_threshold: f32,
}

fn default_pixel_threshold() -> u8 {
    25
}

fn default_motion_threshold() -> f32 {
    0.01
}

/// Root configuration structure
#[derive(Debug, Deserialize, Clone)]
pub struct Config {
    pub settings: Settings,
    #[serde(rename = "cameras")]
    pub cameras: Vec<CameraConfig>,
}

impl Config {
    /// Load configuration from a TOML file
    pub fn load<P: AsRef<Path>>(path: P) -> Result<Self> {
        let content = fs::read_to_string(path.as_ref())
            .with_context(|| format!("Failed to read config file: {:?}", path.as_ref()))?;

        let config: Config = toml::from_str(&content)
            .with_context(|| "Failed to parse config file")?;

        // Validate cameras
        if config.cameras.is_empty() {
            anyhow::bail!("At least one camera must be configured");
        }

        for cam in &config.cameras {
            if cam.motion_threshold < 0.0 || cam.motion_threshold > 1.0 {
                anyhow::bail!(
                    "Camera '{}': motion_threshold must be between 0.0 and 1.0",
                    cam.name
                );
            }
        }

        Ok(config)
    }
}
