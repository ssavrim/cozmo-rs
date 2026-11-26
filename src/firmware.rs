//! Explicit OTA transfer API. Loading or inspecting a .safe file never sends commands.
use crate::{Error, Result, connection::Connection, protocol::*};
use serde_json::Value;
use std::time::{Duration, Instant};
pub fn signature(data: &[u8]) -> Result<Value> {
    let block = data.get(..1024).ok_or(Error::Truncated)?;
    let end = block
        .iter()
        .rposition(|b| *b != 0)
        .map(|i| i + 1)
        .unwrap_or(0);
    let v: Value = serde_json::from_slice(&block[..end])?;
    for key in ["version", "wifiSig", "rtipSig", "bodySig"] {
        if v.get(key).is_none() {
            return Err(Error::Invalid("firmware signature"));
        }
    }
    Ok(v)
}
fn wait(
    connection: &mut Connection,
    chunk: u16,
    timeout: Duration,
) -> Result<FirmwareUpdateResult> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Some(packet) = connection.poll(Duration::from_millis(20))? {
            if let Ok(result) = packet.parse::<FirmwareUpdateResult>() {
                if result.status != 0 && result.status != 10 {
                    return Err(Error::Detail(format!("firmware status {}", result.status)));
                }
                if result.chunk_id >= chunk || result.status == 10 {
                    return Ok(result);
                }
            }
        }
    }
    Err(Error::Timeout)
}
pub fn update(connection: &mut Connection, data: &[u8]) -> Result<()> {
    signature(data)?;
    let chunks = data.len().div_ceil(1024);
    if chunks >= 65535 {
        return Err(Error::LengthOverflow);
    }
    for (i, chunk) in data.chunks(1024).enumerate() {
        let mut payload = [0; 1024];
        payload[..chunk.len()].copy_from_slice(chunk);
        connection.send(&FirmwareUpdate {
            chunk_id: i as u16,
            data: payload,
        })?;
        if i == 0 {
            wait(connection, 0, Duration::from_secs(30))?;
        } else if i % 2 == 0 || i + 1 == chunks {
            wait(connection, i as u16, Duration::from_secs(2))?;
        }
    }
    connection.send(&FirmwareUpdate {
        chunk_id: 65535,
        data: [0; 1024],
    })?;
    let result = wait(connection, 65535, Duration::from_secs(10))?;
    if result.status != 10 {
        return Err(Error::Invalid("firmware completion status"));
    }
    Ok(())
}
