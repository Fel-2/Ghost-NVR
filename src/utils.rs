//! Utility functions for Ghost NVR
//! Reconnection logic, error handling, and common helpers.

use anyhow::Result;
use std::time::Duration;
use tokio::time::sleep;
use tracing::{error, info, warn};

/// Retry an async operation with exponential backoff
pub async fn retry_with_backoff<T, F, Fut>(
    operation_name: &str,
    max_retries: u32,
    mut operation: F,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let mut attempt = 0;
    let mut delay = Duration::from_secs(1);
    let max_delay = Duration::from_secs(30);

    loop {
        match operation().await {
            Ok(result) => return Ok(result),
            Err(e) => {
                attempt += 1;
                if attempt >= max_retries {
                    error!("{}: Failed after {} attempts: {}", operation_name, attempt, e);
                    return Err(e);
                }

                warn!(
                    "{}: Attempt {} failed ({}), retrying in {:?}...",
                    operation_name, attempt, e, delay
                );
                sleep(delay).await;

                // Exponential backoff with cap
                delay = std::cmp::min(delay * 2, max_delay);
            }
        }
    }
}

/// Format a timestamp for filenames (filesystem-safe)
pub fn timestamp_filename() -> String {
    chrono::Local::now().format("%Y%m%d_%H%M%S").to_string()
}

/// Reconnection loop wrapper - runs forever, reconnecting on failure
pub async fn reconnect_loop<F, Fut>(name: &str, reconnect_delay: Duration, mut task: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    loop {
        info!("{}: Starting connection...", name);
        match task().await {
            Ok(()) => {
                info!("{}: Task completed normally", name);
                break;
            }
            Err(e) => {
                error!("{}: Connection lost: {}. Reconnecting in {:?}...", name, e, reconnect_delay);
                sleep(reconnect_delay).await;
            }
        }
    }
}
