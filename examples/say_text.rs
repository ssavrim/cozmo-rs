//! Synthesize locally with --encode-only, or send the encoded voice to Cozmo.
use std::time::Duration;
fn main() -> cozmo::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let text = args
        .iter()
        .find(|s| !s.starts_with("--"))
        .map(String::as_str)
        .unwrap_or("Hello, I am Cozmo");
    let packets = cozmo::audio::synthesize_speech(text, "en", 175, "espeak-ng")?;
    if args.iter().any(|s| s == "--encode-only") {
        println!("{} encoded audio frames", packets.len());
        return Ok(());
    }
    let mut robot = cozmo::Client::connect(cozmo::connection::ROBOT_ADDR, Duration::from_secs(5))?;
    robot.play_audio_packets(packets)?;
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(60) {
        robot.poll(Duration::from_millis(20))?;
        if robot
            .events
            .iter()
            .any(|e| matches!(e, cozmo::event::Event::AudioCompleted))
        {
            robot.wait(Duration::from_millis(600))?;
            break;
        }
    }
    robot.disconnect()
}
