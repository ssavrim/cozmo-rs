# cozmo-rs agent instructions

This file is the shared source of repository instructions for Codex and Claude
Code. Edit it to update the instructions; `CLAUDE.md` imports `@AGENTS.md`.
These instructions apply throughout the repository; more specific instructions
in a subdirectory take precedence for that subtree.

## Project context

cozmo-rs is a native Rust library and CLI for a physical Cozmo robot. Preserve
Rust 1.85 compatibility and the Rust 2024 edition. Read [README.md](README.md),
[CONTRIBUTING.md](CONTRIBUTING.md), and
[the architecture](docs/architecture.md) for supported behavior and limitations.
The client is synchronous: `Client::poll` or `Client::wait` must run regularly
to service packets, retransmissions and animation frames.

## Setup and checks

Run commands from the repository root. Builds and ordinary tests require no
robot and no original Cozmo application resources.

| Purpose | Command |
| --- | --- |
| Fetch locked dependencies | `cargo fetch --locked` |
| Check formatting | `cargo fmt --check` |
| Lint all workspace targets and features | `cargo clippy --locked --workspace --all-targets --all-features -- -D warnings` |
| Run the full test suite | `cargo test --locked --workspace --all-targets --all-features` |
| Run a focused integration test | `cargo test --locked --test connection` |
| Test documentation examples | `cargo test --locked --doc` |
| Build documentation with warnings as errors | `RUSTDOCFLAGS='-D warnings' cargo doc --no-deps` |
| Regenerate protocol code and tests | `cargo xtask` |
| Check minimum supported Rust, if installed | `cargo +1.85.0 test --locked --workspace --all-targets --all-features` |

Use focused tests during development. For Rust changes, run formatting, clippy
and the full tests; check documentation examples and builds when changing public
APIs or Rust documentation. Check Rust 1.85 when changing language features or
dependencies. After protocol changes, regenerate and inspect the generated
diff; regeneration should produce no further changes on a second run.
Report which checks ran and any failures or unavailable tools. The complete CI
checks are in [the Rust workflow](.github/workflows/rust.yml).

## Code and protocol generation

- Never introduce `unsafe` code. Return `cozmo::Result` errors rather than
  panicking on network or file input. Document public items and explain
  non-obvious robot behavior. Use English for code, comments and documentation.
- Do not hand-edit `src/protocol/generated.rs` or
  `tests/wire_compatibility.rs`. Edit `protocol/schema.json` and, when needed,
  the generator in `xtask/src/main.rs`, then run `cargo xtask` and include the
  generated output.
- New messages need `default` and `sample` encodings in
  `tests/fixtures/packets.tsv`. Obtain bytes from a capture or an independent
  implementation, not from the codec under test. Follow the six-column fixture
  format in [CONTRIBUTING.md](CONTRIBUTING.md).
- Add a regression test for each fix or feature. Use the loopback robot in
  `tests/common/` and small synthetic fixtures. Ordinary tests must not require
  hardware, internet access or original application resources; resource-dependent
  tests stay explicitly ignored.
- Justify new dependencies and include the matching `Cargo.lock` change.
  Preserve the notices in [NOTICE](NOTICE) when incorporating external work.

## Robot behavior and data

- Keep synchronous movement bounded and stop on error, stale state, pickup,
  fall or cliff. Preserve disconnect, `Drop` and Ctrl-C stop behavior.
- Preserve the MCP limits in [docs/mcp.md](docs/mcp.md): wheels disabled by
  default, explicit `--allow-drive`, and stop/cancellation and edge protections.
  Changes that weaken these limits require discussion under the contribution
  guide. Keep standard output reserved for the MCP JSON-RPC protocol.
- Freeplay and wheel animations can move the robot beyond a predetermined
  distance. Use the simulator for routine verification; report physical trials
  separately from automated tests.
- Firmware flashing is separate from build and test verification. Do not use
  it as a routine check; the documented update path has limited hardware use.
- Do not commit original application resources, firmware, packages, captures,
  camera images, face samples, credentials or other personal data.

## Instruction file maintenance

Keep this file concise and durable. Link to detailed specifications rather than
copying them or recording temporary task progress here.

- [Codex: custom instructions with AGENTS.md](https://developers.openai.com/codex/guides/agents-md/)
- [Claude Code: project memory and imports](https://code.claude.com/docs/en/memory)
- [Claude Code: best practices](https://code.claude.com/docs/en/best-practices)
