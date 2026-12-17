# Test fixtures

Fixed reference data for the tests. `main.rs` in this directory fails when a file
is not listed here, or when a message lacks one of its two encodings.

## Rules

- No resource of the Cozmo application, and no capture, camera image or face
  sample of a real person (see [CONTRIBUTING.md](../../CONTRIBUTING.md)).
- Expected values come from a capture or from an independent implementation,
  never from the code under test.
- A new or changed fixture updates its line below with the tool, its version and
  the command or script that produced it.

## Provenance

All the files below were added with the first commit of the project
(`14725cb`). **Their generation scripts and the versions of the reference tools
were not recorded.** The "Origin" column is what can be established from the
file itself and from the test that reads it; "reference" means that the test
presents the data as coming from an independent implementation, which the
repository alone cannot prove. cozmo-rs is derived from PyCozmo (see
[NOTICE](../../NOTICE)).

### Protocol, screen and sound

| File | Content | Origin | Read by |
| --- | --- | --- | --- |
| `packets.tsv` | 312 lines: a `default` and a `sample` encoding of each of the 156 messages. Format in [CONTRIBUTING.md](../../CONTRIBUTING.md#protocol-messages). | Reference encodings | `wire_compatibility.rs`, `main.rs`, `cargo xtask` |
| `screen_images.tsv` | 28 screen images. Tab-separated: name, 128×64 pixels as `0`/`1`, expected encoding, a second encoding of the same image (hexadecimal). | Synthetic patterns; the test presents the encodings as reference and captured ones | `media.rs` |
| `mulaw.bin` | 65536 bytes: the µ-law code of every signed 16-bit sample, from -32768 to 32767. | Reference encoder | `media.rs` |

### Animations and audio bank

| File | Content | Origin | Read by |
| --- | --- | --- | --- |
| `animation_reference.json` | One clip, `synthetic-parity`. | Synthetic | `cli.rs` |
| `animation_reference.bin` | The same clip in FlatBuffers form. | Synthetic, reference encoding | `advanced.rs`, `resources_vision.rs` |
| `animation_packets.json` | Packets expected from that clip, by time in milliseconds. | Reference | `advanced.rs` |
| `synthetic.bnk` | A minimal Wwise bank of 20 objects; its embedded media is placeholder bytes. | Synthetic | `resources_vision.rs` |

### Needs

| File | Content | Origin | Read by |
| --- | --- | --- | --- |
| `behavior/needs_config.json` | Levels and thresholds of the needs. | Hand-sized file in the format of the application; origin of the values not recorded | `advanced.rs`, `brain.rs`, `limits.rs` |
| `behavior/needs_decay_config.json` | Decay rates. | Same | `advanced.rs`, `brain.rs`, `limits.rs` |
| `behavior/needs_action_config.json` | Three actions and their effects. | Same | `advanced.rs`, `brain.rs` |
| `behavior/needs_trace.json` | Levels expected over time with the three files above. | Reference | `advanced.rs` |

### Vision

None of these images shows a person or a place.

| File | Content | Origin | Read by |
| --- | --- | --- | --- |
| `markers.npz` | A marker library of 12 symbols and 1024 probes, as NumPy arrays. | Synthetic (the library of the application has 598 symbols) | `resources_vision.rs`, `limits.rs` |
| `marker_0.png` | A rendered marker of that library, first of four orientations. | Synthetic | `resources_vision.rs` |
| `marker_1.png` | Second orientation. | Synthetic | `resources_vision.rs` |
| `marker_2.png` | Third orientation. | Synthetic | `resources_vision.rs` |
| `marker_3.png` | Fourth orientation. | Synthetic | `resources_vision.rs` |
| `haar_dark_middle.xml` | A cascade of one feature (a dark centre), in the OpenCV format. | Synthetic, written by hand | `resources_vision.rs`, `limits.rs` |
| `haar_image.png` | Dark squares on a gray background. | Synthetic | `resources_vision.rs`, `limits.rs` |
| `haar_expected.json` | Windows that the cascade finds in that image, by `minNeighbors`. | Reference: OpenCV | `resources_vision.rs` |
| `lbph_face.png` | Random noise standing in for a face. | Synthetic | `resources_vision.rs` |
| `lbph_descriptor.bin` | Its LBPH histogram: 16384 little-endian `f32`. | Reference: OpenCV | `resources_vision.rs` |
| `lbph_flat.png` | An image made of flat areas. | Synthetic | `resources_vision.rs` |
| `lbph_flat_descriptor.bin` | Its LBPH histogram, in the same format. | Reference: OpenCV | `resources_vision.rs` |

### Freeplay engine

| File | Content | Origin | Read by |
| --- | --- | --- | --- |
| `freeplay_engine_vectors.json` | Shared parity vectors for the pure freeplay engine: scheduler scenarios, chooser formula cases and activity-cooldown cases. Byte-for-byte the same file as `pycozmo/tests/freeplay_engine_vectors.json` in PyCozmo. | Hand-written synthetic values, expected scores computed from the documented formulas; no original application data | `freeplay_engine.rs` |
