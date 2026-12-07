# MCP server

`cozmo mcp` exposes the robot to an AI assistant through JSON-RPC on the standard
input and output (revision
[2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle)).

```sh
cozmo mcp [--allow-drive] [--no-edge-guard] [--resources DIR] [--address IP:PORT]
```

Example of a client configuration:

```json
{"mcpServers": {"cozmo": {"command": "/path/to/cozmo", "args": ["mcp"]}}}
```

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
- A drive is limited to 200 mm at 60 mm/s, a turn to 180 degrees, and the wheels
  run no more than 6 seconds per call. `limited_by` reports an applied limit.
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
- An animation with `wheels` is checked like a movement, but the distance that it
  drives is not bounded beforehand.
- If the process is killed during a movement, the stop command is not sent.

These protections do not replace watching the robot, above all on a table.
