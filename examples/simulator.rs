//! Minimal local peer for the `minimal` example. Stop with Ctrl-C.
use cozmo::{
    connection::{Connection, State},
    protocol::*,
};
use std::time::{Duration, Instant};

fn main() -> cozmo::Result<()> {
    let address = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:5551".into());
    let mut connection = Connection::listen(address)?;
    println!("Simulated Cozmo listening on {}", connection.local_addr()?);
    let mut announced = false;
    let mut synced = false;
    let mut enabled = false;
    let mut last_state = Instant::now();
    loop {
        if let Some(packet) = connection.poll(Duration::from_millis(10))? {
            println!("Received: {:?}", packet.decode());
            if packet.kind == PacketType::Disconnect {
                return Ok(());
            }
            if packet.id == Enable::ID && !enabled {
                connection.send(&BodyInfo {
                    serial_number: 1,
                    body_hw_version: 5,
                    body_color: BodyColor::WHITE_V15,
                })?;
                enabled = true;
            }
            if packet.id == SyncTime::ID {
                synced = true;
            }
        }
        if connection.state() == State::Connected && !announced {
            connection.send(&HardwareInfo {
                serial_number_head: 1,
                hw_version: 0x105,
            })?;
            connection.send(&FirmwareSignature {
                signature: r#"{"version":2381,"build":"SIMULATOR"}"#.into(),
                ..Default::default()
            })?;
            announced = true;
        }
        if synced && last_state.elapsed() >= Duration::from_millis(33) {
            connection.send(&RobotState {
                battery_voltage: 3.9,
                ..Default::default()
            })?;
            last_state = Instant::now();
        }
    }
}
