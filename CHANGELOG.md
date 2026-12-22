# Changelog

Notable changes to the behavior and the public API of cozmo-rs. The format
follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). No version has
been released yet.

## Unreleased

Changes since commit `7927fd1`.

### Breaking changes

- `FaceRegistry::default_root` returns `Result<PathBuf>`. It fails when neither
  `COZMO_RS_FACE_DIR` nor an absolute `HOME` gives a location, instead of using
  the working directory.
- `ResourceManifest::signer_sha256` is renamed to `apk_certificate_sha256`
  (manifests with the old name are still read), and the structure has the new
  fields `apk_signature_verified` (always `false`) and `obb_matches_reference`.
  Code that builds it field by field must be updated.
- `firmware::signature` requires an integer `version` and signatures of 40
  hexadecimal digits (`firmware::SIGNATURE_HEX_LENGTH`).
- `cozmo replay` and `cozmo firmware update` require `--yes`.
- The command line rejects unknown or repeated options, extra or missing
  arguments, an invalid `--address` (`HOST:PORT`) and an out-of-range
  `--seconds`, instead of ignoring them or using a default.
- `rand` is updated from 0.8 to 0.10, also as the re-export `cozmo::rand`. The
  functions that take a random generator now require `rand::RngExt`, which every
  `rand` 0.10 generator implements.
- Protocol names follow PyCozmo 0.10: `RobotState::lift_height_rad` is
  `lift_angle_rad`, `EnableAnimationState` is `InitAnimController`,
  `AnimBody::curvature_radius_mm` is `radius_mm`, and `TurnInPlaceAtSpeed` is
  `DriveArc` with the fields `speed`, `accel` and `radius_mm`. Their encoding
  does not change.
- `ObjectConnect` has an `object_id` (the slot, 0 to 3) instead of `connect`, and
  `Client::set_object_connection` takes that slot: several cubes can be connected
  at once. Slot 1 sends what `true` sent. A factory ID of 0 frees the slot.
- In the MCP server, `Limits::animation_seconds` is now the grace period added to
  the duration of the clip (default 2 s), not the longest wait (formerly 20 s).
  Invalid limits are refused.

### Added

- `Client::go_to_pose` limits: `client::MAX_PATH_DISTANCE`, `MAX_PATH_TURN` and
  `MAX_PATH_TIMEOUT`.
- `Connection::queued`, `dropped`, `session` and `set_peer_timeout`, and the
  constants `connection::MAX_INCOMING_PACKETS`, `MAX_INCOMING_BYTES`,
  `ACK_TIMEOUT`, `RETRANSMIT_INTERVAL` and `DEFAULT_PEER_TIMEOUT`. The
  retransmission policy is a 100 ms first timeout from the oldest unacknowledged
  packet, then a batch every 1/30 s, instead of an exponential backoff.
- `frame::MAX_ENGINE_FRAME_SIZE` and `MAX_ENGINE_FRAME_PAYLOAD_SIZE`;
  `MAX_FRAME_SIZE` and `MAX_PAYLOAD_SIZE` are aliases.
- `FaceRegistry::list`, `remove` and `enroll_keeping_image`, `FaceEntry`,
  `face_registry::IDENTIFY_THRESHOLD` and `MAX_SAMPLES`.
- `resources::MAX_ENTRY_BYTES` and `MAX_ARCHIVE_ENTRIES`.
- `sensors::try_detect_orientation`, which returns `None` for readings that are
  not finite.
- `play_animation` of the MCP server reports `duration_ms`.
- [Resources, firmware and face data](docs/resources.md).

### Changed

#### Robot control and network

- `Client::go_to_pose` checks the pose, the timeout and the robot state before
  sending anything, and succeeds only when its own path is reported completed.
  An interruption is an error and stops the motors.
- The queue of received packets is bounded; when it is full, the oldest
  out-of-band packets are dropped. Oversized datagrams and frames that do not
  suit the role of the connection are ignored.
- `Ok` from `Connection::send` means that the packet is committed; an error means
  that it will never be sent. Retransmissions back off from 100 ms to 1 s.
- A client closes the connection after 10 s without a valid datagram from the
  robot. A server accepts a new session after a restart of its peer.

#### MCP server

- Animations play to the end of the clip. With wheels, the safety checks run
  during the whole playback.
- A request line is limited to 1 MiB; a longer one gets an error and the server
  goes on.

#### Resources, firmware and face data

- No package signature is verified, and the messages and the manifest now say
  so: only the presence of the certificate of Anki is checked.
- Preparation has a disk budget of 2 GiB (`resources::MAX_EXTRACTED_BYTES`,
  formerly 1 GiB) that includes XAPK members, and refuses duplicate archive
  entries. A version code that is out of range is refused.
- A firmware update advances only on the result of the chunk that it waits for.
- Enrollment stores the name and the descriptor, no longer the image. Files are
  private to their owner from their creation, and the registry holds at most 256
  samples. Samples of earlier versions are still loaded.

#### Untrusted files

- Reading resources is bounded in size and in decoded size: JSON, FlatBuffers,
  animations, Wwise banks and sounds, Haar cascades, marker libraries, PNG and
  JPEG images, and the output of external decoders and of `tcpdump`. An animation
  clip is limited to 5 minutes. Input beyond a limit is an error, or is truncated
  with a note for audio events.
- Numbers that are not finite, or out of range, are rejected or ignored instead
  of reaching the screen, the vision, the needs or the sound.
- Temporary directories are private to their owner.

#### Animations and screen

- `TurnToRecordedHeading` has its seven fields, and animations send them. It was
  sent empty, without the angle and the speed of the turn.
- `image::decode` no longer shifts or rejects some images in which a blank column
  follows a drawn one.

#### Dependencies

- `serde_json`, `image`, `zip`, `ctrlc` and `minifb` are semver ranges instead of
  exact versions. `Cargo.lock` is unchanged.
- The library compiles with `zip` 2.5 and 2.6, which a new project gets by
  default. `Cargo.lock` now has 2.6.1.
