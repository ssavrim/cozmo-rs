# Contributing to cozmo-rs

Bug reports, ideas and pull requests are welcome.

## Reporting a problem

Say what you did, what you expected and what happened. For a problem seen with a
robot, add:

- the firmware and hardware versions (`Client::firmware_signature`,
  `Client::body_info`);
- the command or a short program that shows the problem;
- the error message, or a packet capture when the problem is in the protocol.

A capture or a camera image can show your network or your home: check it before
sharing it.

## Setting up

Install Rust with [rustup](https://rustup.rs/). The minimum supported version is
1.85.

```sh
cargo fetch --locked
cargo test --locked --workspace --all-targets --all-features
```

No robot and no Cozmo application resource is needed to build and to test.

## Checks

Continuous integration runs these on each pull request. Run them before opening
one.

```sh
cargo fmt --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace --all-targets --all-features
cargo test --locked --doc
RUSTDOCFLAGS='-D warnings' cargo doc --no-deps
cargo xtask && git diff --exit-code
cargo +1.85.0 test --locked --workspace --all-targets --all-features
```

`cargo xtask && git diff --exit-code` fails when the generated code differs from
the committed one, and also when you have changes that are not staged: stage your
work first.

## Code

- Format with `rustfmt` and keep `clippy` free of warnings.
- Do not use `unsafe`: the lints forbid it.
- Return errors through `cozmo::Result`; do not panic on data received from the
  network or read from a file.
- Document public items, and say in comments why the code does something that is
  not obvious, above all when it follows a behavior of the robot.
- Write code, comments, documentation and commit messages in English.
- A new dependency needs a reason in the pull request. Commit the change of
  `Cargo.lock` with it.

## Tests

Each fix or feature comes with a test that fails without it.

- `tests/common` provides a simulated robot on the loopback interface. Extend it
  when a test needs a new reply from the robot.
- `tests/fixtures` holds fixed reference data. Prefer small synthetic data for
  new tests.
- A test must not need a robot, a network access or a resource of the Cozmo
  application. A test that needs prepared resources is marked `#[ignore]`.

## Protocol messages

`src/protocol/generated.rs` and `tests/wire_compatibility.rs` are generated: do
not edit them.

1. Declare the message in `protocol/schema.json`.
2. Add its two reference encodings to `tests/fixtures/packets.tsv`: one with the
   default values (`default`) and one with other values (`sample`). A line has six
   columns separated by tabs: message name, label, packet type, message ID (`-`
   for none), payload in hexadecimal, and field values as a JSON object. Take the
   bytes from a capture or from an independent implementation, not from the codec
   that you are testing.
3. Run `cargo xtask` and commit the generated files with your change.

To change the generator, edit `xtask/src/main.rs`.

## Changes that move the robot

The tests cannot show how a robot behaves. When a change affects movements,
sound, the camera or sensors:

- try it on a robot when you can, and say in the pull request what was tried and
  what was not;
- put the robot on the floor, with free space around it, before a test that
  drives the wheels; keep a hand ready on a table;
- keep movements bounded, and make them stop on an error, a pick up or a detected
  drop;
- do not weaken the limits of the MCP server without discussing it first.

## What not to commit

- Resources of the Cozmo application: animations, sounds, configuration files,
  firmware, models or application packages.
- Captures, camera images, face samples or any other personal data.
- Keys, passwords and Wi-Fi credentials.

## Pull requests

- Open pull requests against `main`, one subject each.
- Update the documentation in `README.md` and `docs/` with the change.
- Describe the problem, the change and how you checked it.

## License

By contributing, you agree that your work is distributed under the
[MIT license](LICENSE.md). Keep the notices of [NOTICE](NOTICE) and add there the
origin of code or data taken from another project.
