# MCP server

`cozmo mcp` exposes the robot to an AI assistant through JSON-RPC on the standard
input and output (revision
[2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle)).

```sh
cozmo mcp [--allow-drive] [--no-edge-guard] [--resources DIR] [--address HOST:PORT]
```

Example of a client configuration:

```json
{"mcpServers": {"cozmo": {"command": "/path/to/cozmo", "args": ["mcp"]}}}
```

Each input line can contain up to 1 MiB before the newline. A final request at
EOF can omit the newline. The server replies to an oversized line with a
JSON-RPC error and resumes reading at the next line.

## Tools

| Tool | Effect |
| --- | --- |
| `connect`, `disconnect`, `status` | Connection and state: battery, pose, head, flags, cubes |
| `stop` | Stops the wheels, head, lift and animation, also during a movement |
| `move_head`, `move_lift` | Head (degrees) and lift (0 to 1) |
| `drive`, `turn` | Straight line and turn on the spot |
| `set_backpack_color`, `say` | Backpack lights and speech |
| `list_animations`, `play_animation` | Animation triggers; wheels only with `wheels` |
| `camera_image`, `find_markers` | JPEG image; visible markers |
| `connect_cube`, `set_cube_color` | First visible cube and its color |

The camera sends the assistant what the robot sees: do not point it at what must
stay private.

## Safety

- The wheels are disabled without `--allow-drive`.
- `drive` is limited to 200 mm at 60 mm/s and `turn` to 180 degrees. Each of
  these two tools runs the wheels for at most 6 seconds per call. `limited_by`
  reports an applied limit.
- A movement does not start, or stops, when the robot is picked up or detects a
  drop; `stop` and the cancellation of a request interrupt it (`stopped_by`).
  Requests are recorded in stream order as they are read, so a `stop` cancels
  every movement requested before it, however many are queued, and none of the
  ones after it. Admission is bounded: excess requests are rejected at once
  with `too many pending requests`, while `stop` is always admitted and read
  immediately. A pending `connect` is cancelled by a later `stop` as well.
  A cancellation names the one request it cancels.
- The memory of the edges limits backing up to floor already driven over, forward
  driving to before a known edge, and turning near an edge. `--no-edge-guard`
  turns it off.
- `play_animation(wheels=true)` can drive for the full selected clip duration,
  with no predetermined distance bound. The server checks for pickup, fall,
  cliff detection, stale state, and stop or cancellation throughout playback.
  With the edge guard enabled, it also rechecks turning clearance, known edges
  ahead of forward motion, and known floor behind reverse motion.
- If the process is killed during a movement, the stop command is not sent.

These protections do not replace watching the robot, above all on a table.

## Animation completion

`play_animation` reports the selected clip and `duration_ms`. The duration is
the latest end time of its source keyframes or the latest prepared frame time,
whichever is later. The server allows this duration plus a 2-second grace
period and 100 ms for stream framing. `finished: true` confirms completion.
If playback is interrupted, `finished: false` comes with a `stopped_by` reason.
A missing completion report produces `stopped_by: "timeout"`. Cancellation
before clip selection leaves `clip` and `duration_ms` null.

In the Cozmo 3.4.0 reference resources (993 clips and 507 groups), the longest
clip by source keyframe end time is `anim_factory_audio_test_02` at 29.700 s.
The longest group member is `anim_launch_firsttimewakeup` in
`ag_launch_firsttimewakeup` at 24.684 s. Group duration here is the maximum of
its members because each call selects a single clip.

## Other command-line limits

- `cozmo capture INTERFACE OUTPUT.pcap [--seconds N]` accepts fractional
  seconds greater than 0 and up to 3600, with a default of 10.
- `cozmo app [--seconds N]` accepts whole seconds from 1 to 3600, with a
  default of 60. Run `cozmo help` for the other app options.
- `cozmo replay CAPTURE.pcap --yes` and `cozmo firmware update FILE.safe --yes`
  require `--yes` to confirm packet replay or firmware flashing.
