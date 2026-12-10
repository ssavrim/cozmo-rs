//! Explicit OTA transfer API. Loading or inspecting a .safe file never sends commands.
//!
//! Nothing here verifies the signatures of an image: only the robot can reject a
//! modified one. The header is checked for its shape.
use crate::{Error, Result, connection::Connection, protocol::*};
use serde_json::Value;
use std::time::{Duration, Instant};
/// Length of `wifiSig`, `rtipSig` and `bodySig`, in hexadecimal digits.
pub const SIGNATURE_HEX_LENGTH: usize = 40;
const SIGNATURES: [&str; 3] = ["wifiSig", "rtipSig", "bodySig"];
/// Chunk number of the message that ends a transfer.
const FINAL_CHUNK: u16 = u16::MAX;
/// Status of the result that confirms a completed update.
const COMPLETE: u8 = 10;
/// The JSON header, with an integer `version` and the three signatures as strings.
fn header(data: &[u8]) -> Result<Value> {
    let block = data.get(..1024).ok_or(Error::Truncated)?;
    let end = block
        .iter()
        .rposition(|b| *b != 0)
        .map(|i| i + 1)
        .unwrap_or(0);
    let v: Value = serde_json::from_slice(&block[..end])?;
    if v["version"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .is_none()
    {
        return Err(Error::Invalid("firmware version"));
    }
    if SIGNATURES
        .iter()
        .any(|key| v[*key].as_str().is_none_or(str::is_empty))
    {
        return Err(Error::Invalid("firmware signature"));
    }
    Ok(v)
}
/// Parse the header of a .safe image: an integer `version`, and `wifiSig`, `rtipSig`
/// and `bodySig` of [`SIGNATURE_HEX_LENGTH`] hexadecimal digits each.
///
/// The signatures are not verified against the content.
pub fn signature(data: &[u8]) -> Result<Value> {
    let v = header(data)?;
    for key in SIGNATURES {
        if !v[key].as_str().is_some_and(|s| {
            s.len() == SIGNATURE_HEX_LENGTH && s.bytes().all(|b| b.is_ascii_hexdigit())
        }) {
            return Err(Error::Invalid("firmware signature"));
        }
    }
    Ok(v)
}
/// Whether `result` acknowledges the chunk being waited for. Results about other
/// chunks, and a completion status before the final chunk, are ignored.
fn acknowledges(result: &FirmwareUpdateResult, chunk: u16) -> Result<bool> {
    if result.status != 0 && result.status != COMPLETE {
        return Err(Error::Detail(format!("firmware status {}", result.status)));
    }
    let status = if chunk == FINAL_CHUNK { COMPLETE } else { 0 };
    Ok(result.chunk_id == chunk && result.status == status)
}
fn wait(connection: &mut Connection, chunk: u16, timeout: Duration) -> Result<()> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Some(packet) = connection.poll(Duration::from_millis(20))? {
            if let Ok(result) = packet.parse::<FirmwareUpdateResult>() {
                if acknowledges(&result, chunk)? {
                    return Ok(());
                }
            }
        }
    }
    Err(Error::Timeout)
}
/// Transfer a firmware image to the robot. This can leave the robot unusable.
///
/// Check the image with [`signature`] first: this function only requires the header
/// fields to have the right types.
pub fn update(connection: &mut Connection, data: &[u8]) -> Result<()> {
    header(data)?;
    let chunks = data.len().div_ceil(1024);
    if chunks >= usize::from(FINAL_CHUNK) {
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
        chunk_id: FINAL_CHUNK,
        data: [0; 1024],
    })?;
    wait(connection, FINAL_CHUNK, Duration::from_secs(10))
}
#[cfg(test)]
mod tests {
    use super::*;

    fn result(chunk_id: u16, status: u8) -> FirmwareUpdateResult {
        FirmwareUpdateResult {
            chunk_id,
            status,
            ..Default::default()
        }
    }

    #[test]
    fn only_the_expected_chunk_advances_the_transfer() {
        assert!(acknowledges(&result(4, 0), 4).unwrap());
        for other in [result(2, 0), result(5, 0), result(4, COMPLETE)] {
            assert!(!acknowledges(&other, 4).unwrap());
        }
        assert!(!acknowledges(&result(4, COMPLETE), FINAL_CHUNK).unwrap());
        assert!(!acknowledges(&result(FINAL_CHUNK, 0), FINAL_CHUNK).unwrap());
        assert!(acknowledges(&result(FINAL_CHUNK, COMPLETE), FINAL_CHUNK).unwrap());
        assert!(acknowledges(&result(0, 3), 4).is_err());
    }
}
