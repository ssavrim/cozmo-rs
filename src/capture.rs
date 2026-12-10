//! Classic PCAP Ethernet/raw/SLL UDP extraction and replay through the reliable transport.
use crate::{Error, Frame, FrameType, Result, connection::Connection, protocol::PacketType};
use std::time::{Duration, Instant};
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub timestamp: f64,
    pub frame: Frame,
}
pub fn read_pcap(data: &[u8]) -> Result<Vec<CapturedFrame>> {
    if data.len() < 24 {
        return Err(Error::Truncated);
    }
    let magic: &[u8] = &data[..4];
    let (little, nanos) = match magic {
        b"\xd4\xc3\xb2\xa1" => (true, false),
        b"\xa1\xb2\xc3\xd4" => (false, false),
        b"\x4d\x3c\xb2\xa1" => (true, true),
        b"\xa1\xb2\x3c\x4d" => (false, true),
        _ => return Err(Error::Invalid("classic PCAP magic")),
    };
    let read = |b: &[u8]| {
        if little {
            u32::from_le_bytes(b.try_into().unwrap())
        } else {
            u32::from_be_bytes(b.try_into().unwrap())
        }
    };
    let link = read(&data[20..24]);
    let mut offset = 24;
    let mut frames = vec![];
    while offset < data.len() {
        let header = data.get(offset..offset + 16).ok_or(Error::Truncated)?;
        let time =
            read(&header[..4]) as f64 + read(&header[4..8]) as f64 / if nanos { 1e9 } else { 1e6 };
        let n = read(&header[8..12]) as usize;
        offset += 16;
        let packet = data
            .get(offset..offset.checked_add(n).ok_or(Error::LengthOverflow)?)
            .ok_or(Error::Truncated)?;
        offset += n;
        let ip = match link {
            1 => {
                if packet.len() < 14 {
                    continue;
                }
                let eth = u16::from_be_bytes(packet[12..14].try_into().unwrap());
                if eth == 0x8100 {
                    if packet.len() < 18 || packet[16..18] != [8, 0] {
                        continue;
                    }
                    &packet[18..]
                } else {
                    if eth != 0x0800 {
                        continue;
                    }
                    &packet[14..]
                }
            }
            101 => packet,
            113 => {
                if packet.len() < 16 || packet[14..16] != [8, 0] {
                    continue;
                }
                &packet[16..]
            }
            _ => return Err(Error::Invalid("PCAP link type")),
        };
        if ip.len() < 20 || ip[0] >> 4 != 4 || ip[9] != 17 {
            continue;
        }
        let h = (ip[0] & 15) as usize * 4;
        if h < 20 || ip.len() < h + 8 {
            continue;
        }
        let fragment = u16::from_be_bytes(ip[6..8].try_into().unwrap());
        if fragment & 0x3fff != 0 {
            continue;
        }
        let size = u16::from_be_bytes(ip[h + 4..h + 6].try_into().unwrap()) as usize;
        if size < 8 || ip.len() < h + size {
            continue;
        }
        let payload = &ip[h + 8..h + size];
        if payload.starts_with(crate::frame::FRAME_ID) {
            frames.push(CapturedFrame {
                timestamp: time,
                frame: Frame::from_bytes(payload)?,
            });
        }
    }
    Ok(frames)
}
pub fn replay(connection: &mut Connection, frames: &[CapturedFrame], timed: bool) -> Result<usize> {
    let start = Instant::now();
    let first = frames.first().map(|f| f.timestamp).unwrap_or(0.);
    let mut count = 0;
    for capture in frames {
        if !matches!(capture.frame.kind, FrameType::Engine | FrameType::EngineAct) {
            continue;
        }
        if timed {
            let delay = (capture.timestamp - first).max(0.);
            while start.elapsed().as_secs_f64() < delay {
                connection.poll(Duration::from_millis(10))?;
            }
        }
        for packet in &capture.frame.packets {
            if !matches!(packet.kind, PacketType::Command | PacketType::Keyframe) {
                continue;
            }
            if packet.kind == PacketType::Command && packet.is_from_robot() {
                continue;
            }
            if connection.pending() >= 60 {
                connection.flush(Duration::from_secs(2))?;
            }
            connection.send_packet(packet.clone())?;
            count += 1;
        }
    }
    connection.flush(Duration::from_secs(2))?;
    Ok(count)
}

const MAX_CAPTURE_BYTES: u64 = 256 << 20;

/// Capture UDP traffic with a separately installed tcpdump, without a shell.
pub fn capture_live(interface: &str, seconds: f64, executable: &str) -> Result<Vec<u8>> {
    if interface.is_empty()
        || interface.starts_with('-')
        || !seconds.is_finite()
        || seconds <= 0.
        || seconds > 3600.
    {
        return Err(Error::Invalid("capture arguments"));
    }
    let tmp = crate::audio::TempDir::new()?;
    let path = tmp.0.join("capture.pcap");
    let mut child = std::process::Command::new(executable)
        .args(["-U", "-s", "0", "-i", interface, "-w"])
        .arg(&path)
        .args(["udp", "port", "5551"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let start = Instant::now();
    loop {
        let status = child.try_wait()?;
        if crate::audio::exceeds(&path, MAX_CAPTURE_BYTES) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::LengthOverflow);
        }
        if let Some(status) = status {
            if !status.success() {
                return Err(Error::Detail(format!("tcpdump failed: {status}")));
            }
            break;
        }
        if start.elapsed().as_secs_f64() >= seconds {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    crate::config::read_capped(path, MAX_CAPTURE_BYTES as usize)
}
