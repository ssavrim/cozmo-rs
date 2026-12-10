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

## Supported platforms

Linux is the only platform that continuous integration builds and tests. Other
systems are untested; the optional `desktop` viewer uses X11.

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
cargo run --release -- replay capture.pcap --yes          # sends commands to the robot
cargo run --release -- firmware signature image.safe      # only reads the file
cargo run --release -- firmware update image.safe --yes   # flashes the robot
cargo run --release -- mcp                  # wheels disabled
cargo run --release -- mcp --allow-drive    # bounded movements
cargo run --release -- app --freeplay --audio
cargo run --release --features desktop -- app --desktop
```

`app` lets the robot act on its own: its animations drive the wheels with no
limit on the distance. Put it on the floor, with free space around it.

`replay` and `firmware update` do nothing without `--yes`: the first sends the
commands of a capture to the robot, which can move it, and the second can leave
it unusable.

## Resources and external programs

The animations, sounds, behaviors and marker library come from the Cozmo
application, which this repository does not distribute.
`cozmo resources prepare` extracts them from a package that you supply (XAPK,
APK with its OBB, or OBB) to `~/.cozmo-rs/assets`, or to
`$COZMO_RS_DIR/assets`.

**No package signature is verified**: use a package from a source that you trust.
[Resources, firmware and face data](docs/resources.md) describes what is checked,
the extraction limits and how enrolled faces are stored.

| Use | Program or file to install |
| --- | --- |
| Speech synthesis | eSpeak NG |
| Animation sounds | vgmstream-cli |
| Network capture (`capture`) | tcpdump, with the rights that it needs |
| Face detection | a Haar cascade in the XML format of OpenCV |

## Development

No robot is needed: the tests use local sockets, a simulated robot and
[reference data](tests/fixtures/README.md). They need UDP on the loopback
interface (`127.0.0.1`): a sandbox that forbids it makes the network tests fail.

```sh
cargo fetch --locked
cargo fmt --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace --all-targets --all-features
cargo xtask                       # regenerates the protocol code

cargo run --example simulator -- 127.0.0.1:5551
cargo run --example minimal -- 127.0.0.1:5551      # in a second terminal
```

See [the architecture](docs/architecture.md), [the changelog](CHANGELOG.md) and,
before sending a change, [the contribution guide](./CONTRIBUTING.md).

## Project status

This is a young project. The firmware update (`cozmo firmware update --yes`) has
had little use and can leave the robot unusable; `cozmo firmware signature` only
reads the file. The other limitations are listed in
[the architecture](docs/architecture.md#limitations).

## Origin and license

cozmo-rs is derived from [PyCozmo](https://github.com/zayfod/pycozmo), by
Kaloyan Tenchov and its contributors. The notices of the Anki libraries
([cozmo-python-sdk](https://github.com/anki/cozmo-python-sdk),
[cozmoclad](https://pypi.org/project/cozmoclad/)) are in
[NOTICE](./NOTICE), which refers to the
[Apache License 2.0](docs/licenses/Apache-2.0.txt). [MIT](LICENSE.md) license.

This project is not affiliated with Anki or with the owners of the Cozmo brand.
