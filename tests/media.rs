use cozmo::{audio, image, lights::*, robot::*, sensors::*};

fn unhex(s: &str) -> Vec<u8> {
    s.as_bytes()
        .chunks_exact(2)
        .map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap())
        .collect()
}

#[test]
fn screen_matches_reference_and_captured_images() {
    for line in include_str!("fixtures/screen_images.tsv").lines() {
        let fields: Vec<_> = line.split('\t').collect();
        let pixels: [u8; image::PIXELS] = fields[1]
            .bytes()
            .map(|b| b - b'0')
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        let encoded = image::encode(&pixels).unwrap();
        assert_eq!(encoded, unhex(fields[2]), "{} encoder", fields[0]);
        assert_eq!(
            image::decode(&encoded).unwrap_or_else(|e| panic!("{}: {encoded:?}: {e}", fields[0])),
            pixels,
            "{} roundtrip",
            fields[0]
        );
        assert_eq!(
            image::decode(&unhex(fields[3])).unwrap(),
            pixels,
            "{} captured",
            fields[0]
        );
    }
    assert!(image::decode(&[0x7f, 0x7f, 0x7f]).is_err());
    assert!(image::decode(&[0x3f, 0x3f, 0xff]).is_err());
}

#[test]
fn a_blank_column_after_a_drawn_one_does_not_shift_the_image() {
    // Columns 10 and 12 are drawn over the full height, or only partly: the encoder drops the skip
    // that ends a partly drawn column.
    for height in [image::HEIGHT, 10, 20] {
        let mut pixels = [0; image::PIXELS];
        for y in 0..height {
            pixels[y * image::WIDTH + 10] = 1;
            pixels[y * image::WIDTH + 12] = 1;
        }
        let encoded = image::encode(&pixels).unwrap();
        assert_eq!(image::decode(&encoded).unwrap(), pixels, "height {height}");
    }
    // Rectangles at every offset, with blank and repeated columns between them.
    for x in 0..image::WIDTH - 24 {
        for (gap, height) in [(1, 5), (1, 17), (2, 31), (3, 32), (7, 18)] {
            let mut pixels = [0; image::PIXELS];
            for y in 0..height {
                for column in (x..x + 3).chain(x + 3 + gap..x + 10 + gap) {
                    pixels[(image::HEIGHT - 1 - y) * image::WIDTH + column] = 1;
                }
                pixels[y * image::WIDTH + x + 20] = 1;
            }
            let encoded = image::encode(&pixels).unwrap();
            assert_eq!(
                image::decode(&encoded).unwrap(),
                pixels,
                "{x} {gap} {height}"
            );
        }
    }
}

#[test]
fn audio_matches_reference_for_every_i16_sample() {
    let expected = include_bytes!("fixtures/mulaw.bin");
    for (i, sample) in (-32768i32..=32767).enumerate() {
        assert_eq!(
            audio::encode_sample(sample as i16),
            expected[i],
            "sample {sample}"
        );
    }
    let packets = audio::encode_pcm(&[32767; 745]);
    assert_eq!(packets.len(), 2);
    assert_eq!(packets[1].samples[0], 127);
    assert!(packets[1].samples[1..].iter().all(|v| *v == 0));
}

#[test]
fn wav_handles_extra_chunks_and_rejects_truncation() {
    let mut body = b"WAVEJUNK\x02\0\0\0abfmt \x10\0\0\0\x01\0\x01\0".to_vec();
    body.extend_from_slice(&22050u32.to_le_bytes());
    body.extend_from_slice(&44100u32.to_le_bytes());
    body.extend_from_slice(&[2, 0, 16, 0]);
    body.extend_from_slice(b"data\x04\0\0\0\0\0\xff\x7f");
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&(body.len() as u32).to_le_bytes());
    wav.extend_from_slice(&body);
    let packets = audio::decode_wav(&wav).unwrap();
    assert_eq!(&packets[0].samples[..2], &[0, 127]);
    wav.pop();
    assert!(audio::decode_wav(&wav).is_err());
}

#[test]
fn colors_use_rgb555_ir_and_cube_balance() {
    assert_eq!(Color::RED.encode(false), 0xfc00);
    assert_eq!(Color::GREEN.encode(false), 0x83e0);
    assert_eq!(Color::BLUE.encode(false), 0x801f);
    assert_eq!(Color::WHITE.encode(false), 0xffff);
    assert_eq!(Color::WHITE.white_balance(), Color::rgb(255, 153, 153));
    assert_eq!(side_light(&Color::WHITE.solid(false)).on_color, 0);
    assert_eq!(ms_to_frames(31), 2);
    assert_eq!(ms_to_frames(-1), 255);
    assert_eq!(offset_to_frames(-100), -2);
}

#[test]
fn sensor_orientation_taps_battery_and_lift_geometry() {
    assert_eq!(
        detect_orientation([0., 0., 10000.], 0., None, Orientation::Upright),
        Orientation::Upright
    );
    assert_eq!(
        detect_orientation([0., 10000., 0.], 0., None, Orientation::Upright),
        Orientation::OnLeftSide
    );
    assert_eq!(
        detect_orientation([0., 0., -10000.], 0., None, Orientation::Upright),
        Orientation::UpsideDown
    );
    // Body frame readings and pitch of a robot on its face, then upside down.
    for (accel, pitch, expected) in [
        ([-9768., 293., 3326.], Some(-1.24), Orientation::OnFace),
        ([-9768., 293., 3326.], None, Orientation::OnFace),
        ([2504., 421., -8964.], Some(-3.42), Orientation::UpsideDown),
        ([10000., 0., 0.], None, Orientation::OnBack),
    ] {
        assert_eq!(
            detect_orientation(accel, 0., pitch, Orientation::Upright),
            expected
        );
    }
    assert_eq!(estimate_battery_percent(3.9), Some(72));
    assert_eq!(estimate_battery_percent(f64::NAN), None);
    let mut tap = TapDetector::default();
    assert!(!tap.update(0., [0., 0., 10000.], [0.; 3], true));
    assert!(tap.update(0.7, [0., 0., 10000.], [0.1, 0., 0.], true));
    assert!(!tap.update(0.8, [0., 0., 10000.], [0.1, 0., 0.], true));
    let lift = LiftPosition::from_ratio(0.5).unwrap();
    assert_eq!(lift.height_mm(), 62.0);
    assert!((lift.angle_rad().sin() * LIFT_ARM_LENGTH + LIFT_PIVOT_HEIGHT - 62.).abs() < 0.001);
    assert!(LiftPosition::from_ratio(f32::NAN).is_err());
}
