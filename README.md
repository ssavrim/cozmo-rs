# cozmo-rs

A Rust library and tools for the Anki Cozmo robot, without the mobile
application: the program talks to the robot directly over its Wi-Fi network.

- UDP protocol of firmware 2381: 156 messages, reliable transport, ping;
- motors, head, lift, paths, sensors, lights, screen and camera;
- JSON and FlatBuffers animations, procedural face, sound and speech synthesis;
- cubes: connection, lights, taps, movements;
- vision: markers of the cubes and of the charger, face detection and
  recognition;
- mood, needs, activities and behaviors;
- an [MCP server](docs/mcp.md) that lets an AI assistant use the robot;
- the `cozmo` command-line tool.

Rust **1.85+**, 2024 edition, no `unsafe` code in the project.

## Getting started

Connect the computer to the Wi-Fi network of Cozmo, then:

```rust,no_run
use cozmo::{Client, connection::ROBOT_ADDR, lights::Color};
use std::time::Duration;

fn main() -> cozmo::Result<()> {
    let mut robot = Client::connect(ROBOT_ADDR, Duration::from_secs(5))?;
    robot.set_all_backpack_lights(Color::GREEN)?;
    robot.enable_procedural_face(true)?;
    robot.wait(Duration::from_secs(1))?;
    println!("Battery: {:?}", robot.robot_state.as_ref().map(|s| s.battery_voltage));
    robot.disconnect()
}
```

The loop is synchronous: call `Client::poll` or `Client::wait` regularly to keep
the connection alive.

## Command line

```sh
cargo run --release -- help
cargo run --release -- say "Hello" --voice en
cargo run --release -- resources prepare my-application.xapk
cargo run --release -- resources verify
cargo run --release -- anim inspect animation.bin
cargo run --release -- anim convert animation.bin animation.json
cargo run --release -- face Happiness face.png
cargo run --release -- vision cascade.xml image.png
cargo run --release -- dump capture.pcap
cargo run --release -- mcp                  # wheels disabled
cargo run --release -- mcp --allow-drive    # bounded movements
cargo run --release -- app --freeplay --audio
cargo run --release --features desktop -- app --desktop
```

`app` lets the robot act on its own: its animations drive the wheels with no
limit on the distance. Put it on the floor, with free space around it.

## Resources and external programs

The animations, sounds, behaviors and marker library come from the Cozmo
application, which this repository does not distribute.
`cozmo resources prepare` extracts them from a package that you supply (XAPK,
APK with its OBB, or OBB) to `~/.cozmo-rs/assets`, or to
`$COZMO_RS_DIR/assets`.

| Use | Program or file to install |
| --- | --- |
| Speech synthesis | eSpeak NG |
| Animation sounds | vgmstream-cli |
| Network capture (`capture`) | tcpdump, with the rights that it needs |
| Face detection | a Haar cascade in the XML format of OpenCV |

## Development

No robot is needed: the tests use local sockets, a simulated robot and reference
data.

```sh
cargo fetch --locked
cargo fmt --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace --all-targets --all-features
cargo xtask                       # regenerates the protocol code

cargo run --example simulator -- 127.0.0.1:5551
cargo run --example minimal -- 127.0.0.1:5551      # in a second terminal
```

See [the architecture](docs/architecture.md) and, before sending a change,
[the contribution guide](./CONTRIBUTING.md).

## Project status

This is a young project. The firmware update (`cozmo firmware update`) has had
little use and can leave the robot unusable; `cozmo firmware signature` only
reads the file. The other limitations are listed in
[the architecture](docs/architecture.md#limitations).

## Origin and license

cozmo-rs is derived from [PyCozmo](https://github.com/zayfod/pycozmo), by
Kaloyan Tenchov and its contributors. The notices of the Anki libraries
([cozmo-python-sdk](https://github.com/anki/cozmo-python-sdk),
[cozmoclad](https://pypi.org/project/cozmoclad/)) are in
[NOTICE](./NOTICE). [MIT](LICENSE.md) license.

This project is not affiliated with Anki or with the owners of the Cozmo brand.
