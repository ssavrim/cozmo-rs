//! The `cozmo` command-line tool.
use cozmo::{Error, Result};
use std::{path::PathBuf, time::Duration};
fn value(args: &[String], key: &str) -> Option<String> {
    args.iter()
        .position(|s| s == key)
        .and_then(|i| args.get(i + 1))
        .cloned()
}
fn has(args: &[String], key: &str) -> bool {
    args.iter().any(|s| s == key)
}
fn required(args: &[String], index: usize) -> Result<&str> {
    args.get(index)
        .map(String::as_str)
        .ok_or(Error::Invalid("missing command argument; run cozmo help"))
}
fn main() {
    if let Err(e) = ctrlc::set_handler(cozmo::run::request_shutdown) {
        eprintln!("cozmo signal handler: {e}");
        std::process::exit(1);
    }
    if let Err(e) = run() {
        eprintln!("cozmo: {e}");
        std::process::exit(1);
    }
}
fn run() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let address = value(&args, "--address").unwrap_or_else(|| cozmo::connection::ROBOT_ADDR.into());
    match args.first().map(String::as_str).unwrap_or("help") {
        "--version" => println!("cozmo {}", env!("CARGO_PKG_VERSION")),
        "help" | "--help" | "-h" => println!(
            "cozmo mcp [--address IP:PORT] [--allow-drive]\ncozmo resources prepare SOURCE [--obb FILE] [--dest DIR] [--force]\ncozmo resources verify [DIR]\ncozmo anim inspect FILE\ncozmo anim convert INPUT OUTPUT\ncozmo face EXPRESSION OUTPUT.png\ncozmo dump CAPTURE.pcap\ncozmo capture INTERFACE OUTPUT.pcap [--seconds N]\ncozmo vision CASCADE.xml IMAGE\ncozmo replay CAPTURE.pcap [--timed] [--address IP:PORT]\ncozmo firmware signature FILE.safe\ncozmo firmware update FILE.safe [--address IP:PORT]\ncozmo say TEXT [--voice fr] [--address IP:PORT]\ncozmo app [--resources DIR] [--freeplay] [--desktop] [--address IP:PORT]"
        ),
        "mcp" => {
            let mut controller =
                cozmo::mcp_server::RobotController::new(address, has(&args, "--allow-drive"));
            controller.edge_guard = !has(&args, "--no-edge-guard");
            if let Some(root) = value(&args, "--resources") {
                controller.resources = root.into();
            }
            cozmo::mcp_server::serve_stdio(controller)?;
        }
        "resources" => match required(&args, 1)? {
            "verify" => {
                let root = args
                    .get(2)
                    .map(PathBuf::from)
                    .unwrap_or_else(cozmo::resources::resource_root);
                let issues = cozmo::resources::verify(root)?;
                for issue in &issues {
                    eprintln!("{issue}");
                }
                if !issues.is_empty() {
                    return Err(Error::Invalid("resource verification"));
                }
                println!("Resources verified");
            }
            "prepare" => {
                let options = cozmo::resources::PrepareOptions {
                    obb: value(&args, "--obb").map(PathBuf::from),
                    dest: value(&args, "--dest").map(PathBuf::from),
                    force: has(&args, "--force"),
                    include_firmware: has(&args, "--include-firmware"),
                    allow_other_version: has(&args, "--allow-other-version"),
                    allow_other_signer: has(&args, "--allow-other-signer"),
                };
                println!(
                    "{}",
                    serde_json::to_string_pretty(&cozmo::resources::prepare(
                        required(&args, 2)?,
                        &options
                    )?)?
                );
            }
            _ => return Err(Error::Invalid("resource command")),
        },
        "anim" => match required(&args, 1)? {
            "inspect" => {
                let clips = cozmo::anim::AnimClips::load(required(&args, 2)?)?;
                println!("{}", serde_json::to_string_pretty(&clips.to_json())?);
            }
            "convert" => {
                cozmo::anim::AnimClips::load(required(&args, 2)?)?.save(required(&args, 3)?)?
            }
            _ => return Err(Error::Invalid("animation command")),
        },
        "face" => {
            let face = cozmo::procedural_face::ProceduralFace::expression(required(&args, 1)?)?;
            image::GrayImage::from_raw(128, 64, face.render().map(|v| v * 255).to_vec())
                .unwrap()
                .save(required(&args, 2)?)?;
        }
        "dump" => {
            let frames = cozmo::capture::read_pcap(&std::fs::read(required(&args, 1)?)?)?;
            for frame in frames {
                println!(
                    "{:.6} {:?} seq={} ack={}",
                    frame.timestamp, frame.frame.kind, frame.frame.seq, frame.frame.ack
                );
                for packet in frame.frame.packets {
                    println!("  {:?}", packet.decode());
                }
            }
        }
        "replay" => {
            let frames = cozmo::capture::read_pcap(&std::fs::read(required(&args, 1)?)?)?;
            let mut client = cozmo::Client::connect(address, Duration::from_secs(5))?;
            let count =
                cozmo::capture::replay(client.connection_mut(), &frames, has(&args, "--timed"))?;
            client.disconnect()?;
            println!("Replayed {count} packets");
        }
        "capture" => {
            let interface = required(&args, 1)?;
            let output = required(&args, 2)?;
            let seconds = value(&args, "--seconds")
                .and_then(|s| s.parse().ok())
                .unwrap_or(10.);
            std::fs::write(
                output,
                cozmo::capture::capture_live(interface, seconds, "tcpdump")?,
            )?;
        }
        "vision" => {
            let detector = cozmo::vision::FaceDetector::load(required(&args, 1)?)?;
            let image = image::open(required(&args, 2)?)?.to_luma8();
            println!("{}", serde_json::to_string(&detector.detect(&image))?);
        }
        "firmware" => {
            let action = required(&args, 1)?;
            let bytes = std::fs::read(required(&args, 2)?)?;
            let signature = cozmo::firmware::signature(&bytes)?;
            match action {
                "signature" => println!("{}", serde_json::to_string_pretty(&signature)?),
                "update" => {
                    let mut connection =
                        cozmo::connection::Connection::connect(address, Duration::from_secs(5))?;
                    connection.send(&cozmo::protocol::Enable::default())?;
                    connection.send(&cozmo::protocol::Enable::default())?;
                    connection.flush(Duration::from_secs(2))?;
                    cozmo::firmware::update(&mut connection, &bytes)?;
                    connection.disconnect(Duration::from_secs(1))?;
                }
                _ => return Err(Error::Invalid("firmware command")),
            }
        }
        "say" => {
            let text = required(&args, 1)?;
            let voice = value(&args, "--voice").unwrap_or_else(|| "en".into());
            let mut client = cozmo::Client::connect(address, Duration::from_secs(5))?;
            client.say_text(text, &voice)?;
            let start = std::time::Instant::now();
            while start.elapsed() < Duration::from_secs(60) && !cozmo::run::shutdown_requested() {
                client.poll(Duration::from_millis(20))?;
                if client
                    .events
                    .iter()
                    .any(|e| matches!(e, cozmo::event::Event::AudioCompleted))
                {
                    client.wait(Duration::from_millis(600))?;
                    break;
                }
            }
            client.disconnect()?;
        }
        "app" => {
            let mut client = cozmo::Client::connect(address, Duration::from_secs(5))?;
            client.enable_procedural_face(true)?;
            let root = value(&args, "--resources")
                .map(PathBuf::from)
                .unwrap_or_else(cozmo::resources::resource_root);
            client.load_anims(&root)?;
            let now = client.now();
            let mut brain = cozmo::brain::Brain::load(&root, has(&args, "--freeplay"), now)?;
            if has(&args, "--markers") {
                brain.enable_markers(&root)?;
            }
            if has(&args, "--audio") {
                if let Some(lib) = client.animation_library.as_mut() {
                    lib.enable_audio("vgmstream-cli")?;
                }
            }
            client.enable_camera(true, false)?;
            #[cfg(feature = "desktop")]
            let mut window = if has(&args, "--desktop") {
                Some(cozmo::viewer::Window::new("Cozmo camera", 320, 240)?)
            } else {
                None
            };
            #[cfg(not(feature = "desktop"))]
            if has(&args, "--desktop") {
                cozmo::viewer::desktop_available()?;
            }
            let seconds = value(&args, "--seconds")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(60);
            let start = std::time::Instant::now();
            while start.elapsed() < Duration::from_secs(seconds)
                && !cozmo::run::shutdown_requested()
            {
                client.wait(Duration::from_millis(10))?;
                brain.update(&mut client)?;
                #[cfg(feature = "desktop")]
                if let Some(w) = &mut window {
                    if !w.is_open() {
                        break;
                    }
                    if let Some(frame) = &client.latest_image {
                        w.display_rgb(&frame.image)?;
                    }
                }
            }
            brain.stop(&mut client)?;
            client.disconnect()?;
        }
        _ => return Err(Error::Invalid("command; run cozmo help")),
    }
    Ok(())
}
