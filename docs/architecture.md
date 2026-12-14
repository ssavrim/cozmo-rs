# Architecture

## Modules

| Modules | Role |
| --- | --- |
| `protocol`, `frame` | Firmware messages and enumerations, little endian codecs, frames |
| `window`, `connection` | UDP transport: acknowledgements, retransmission, ordering, ping |
| `client`, `robot`, `run` | Initialization, states, motors, screen, camera, cubes |
| `event`, `filter`, `robot_debug` | Events, packet filters, firmware messages |
| `sensors`, `util`, `edges` | Orientation, taps, battery, geometry, memory of the table edges |
| `camera`, `image`, `lights`, `cube_lights` | Camera images, screen, lights |
| `flatbuffer`, `anim`, `anim_controller`, `procedural_face` | Animations, 30 Hz scheduling, face |
| `audio`, `audiokinetic`, `anim_audio` | PCM, speech synthesis, Wwise banks, mixing |
| `markers`, `vision`, `face_registry` | Markers, faces (Haar cascade and LBPH), motion |
| `emotions`, `needs`, `activity`, `behavior`, `brain`, `companion` | Mood, needs, choices and reactions |
| `resources`, `capture`, `firmware` | Resource preparation, PCAP, update |
| `mcp_server` | Bounded MCP tools |

## Execution model

The client starts no network thread. `Client::poll` handles one packet, the
acknowledgements, the retransmissions and the animation frames; `Client::wait`
does so for a duration, and `Client::process_pending` handles the packets already
received. A loop that calls `poll` only once per turn falls behind the robot:
states get old and sound breaks up.

The decision models take a clock in seconds and an explicit random generator.
`Brain::update` consumes the events of the client; freeplay is off by default.
Every update, before anything fallible and before the one-second reaction tick,
the brain stops the wheels at once when the robot is picked up, falling, at a cliff, or its state goes stale
during a behavior that may drive them; a behavior that may not drive the wheels
plays without its wheel tracks. A pending cliff, pick-up, or fall reaction is
revalidated against the current sensors at selection, so one that has already
cleared does not fire late. Reactions are arbitrated by priority, safety
reactions first, and only the winner is consumed.

Synchronous movements have a bounded duration and stop on an error, a stale
state, a pick up, a fall or a detected edge. The last reliable-window slot is
reserved for `StopAllMotors`, and emergency stops flush and retry while the
window is full. `Drop` attempts a stop and a disconnection, and the command-line tool handles Ctrl-C.
`Client::go_to_pose` checks the pose (finite, within 1 m), the timeout and the
robot state before sending the path, gives each path its own `event_id`, and
succeeds only on the completion event of that path; an interruption stops the
motors and returns an error.

## Transport

The `connection` module documentation details these policies:

- Received packets wait in a queue bounded in packets and bytes. When it is
  full, the oldest out-of-band packet is dropped; reliable packets stay
  unacknowledged in the receive window, and the robot retransmits them.
  Acknowledgements are applied even from frames whose packets are dropped.
- Datagrams above 2048 bytes are rejected. Each role accepts only the frame
  types and packet directions it should receive; other frames, `ResetAck`
  included, are ignored entirely, acknowledgements too.
- A successful send is committed and retransmitted until acknowledged; an error
  means nothing was queued, so a retry cannot run a command twice.
- Datagrams are read before retransmitting. The first retransmission is due
  100 ms after the oldest unacknowledged packet was sequenced, then the whole
  window is re-sent every 1/30 s. A partial acknowledgement moves the deadline to
  the later of the previous deadline and the new oldest packet's sequencing time
  plus 100 ms; an empty window cancels the timer; a stalled loop sends one batch,
  not the missed ones. Sending is never paced, so a stop goes out at once, and the
  last window slot stays reserved for `StopAllMotors`.
- Outbound frames are limited to 1051 bytes (1037 of payload); received datagrams
  may reach 2048 bytes because the robot has been seen sending 1414-byte frames.
- A client closes after 10 s without any valid datagram from the robot, which
  answers pings every 500 ms and streams its state at about 30 Hz
  (`Connection::set_peer_timeout`). A `Fin` or `Disconnect` during the
  handshake fails `connect` at once.
- A client serves one session. A server (`Connection::listen`) starts a new
  session, with both windows reset, on a `Reset` while listening or closed,
  from its peer once the session is active (a restart), or from another
  address after the peer timeout.

## Robot behavior taken into account

- **Sound**: frames of 744 samples at 30 Hz, with 7 frames queued ahead. The robot
  discards what does not fit in its buffer of about 8 KB: a frame of sound waits
  while more than 6000 bytes are sent and not yet reported as played.
- **Camera**: only the last chunk of an image carries the chunk count; received
  frames can exceed the 1051 bytes of a sent frame. The first images after the
  camera starts are distorted (`camera::SETTLE_TIME`).
- **Turns**: the treads slip. A turn on the spot uses the angular speed command
  and stops at the heading asked, ahead of the overshoot. This margin depends on
  the speed and on the floor.
- **Screen**: a very complex image can exceed the size of a frame; sending it
  then returns `LengthOverflow`.

## Generated code

`protocol/schema.json` describes the messages. `cargo xtask` writes
`src/protocol/generated.rs` and `tests/wire_compatibility.rs` from it; the latter
compares the codecs with the reference encodings of
`tests/fixtures/packets.tsv`. Both files are committed, and continuous
integration checks that they are up to date. Adding a message also requires its
reference encodings.

The other data of `tests/fixtures` is fixed: reference animations, screen images,
audio, needs, markers and face descriptors. Its
[manifest](../tests/fixtures/README.md) records where each file comes from.

An optional check runs on prepared resources:

```sh
COZMO_TEST_RESOURCES=/path/to/assets cargo test --test original_resources -- --ignored
```

## Limitations

- Only the behavior classes `PlayAnim`, `PlayArbitraryAnim`, `ReactToCliff` and
  `DriveOffCharger` are recognized, and the last one does not drive. The others
  end at once. Some activity strategies and sound effects are not interpreted;
  unknown Wwise objects are reported.
- The procedural face is rendered by geometric rasterization: the shapes differ
  slightly from those of PyCozmo.
- The marker search is specific to this project. Marker poses are estimated from
  a homography, without correcting the camera distortion.
- Face detection reads frontal Haar cascades without tilted features. No cascade
  and no face model is provided. Enrolled faces stay on the machine
  (`~/.local/share/cozmo-rs/faces`, or `$COZMO_RS_FACE_DIR`).
- The viewer (`desktop`) is optional and uses X11 on Linux.
