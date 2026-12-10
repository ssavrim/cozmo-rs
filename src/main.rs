//! The `cozmo` command-line tool.
use cozmo::{Error, Result};
use std::io::Read as _;
use std::{collections::BTreeMap, net::SocketAddr, path::PathBuf, time::Duration};

const MAX_SECONDS: u64 = 3600;
const HELP: &str = "cozmo help | --help | -h | --version
cozmo mcp [--allow-drive] [--no-edge-guard] [--resources DIR] [--address HOST:PORT]
cozmo resources prepare SOURCE [--obb FILE] [--dest DIR] [--force] [--include-firmware] [--allow-other-version] [--allow-other-signer]
cozmo resources verify [DIR]
cozmo anim inspect FILE
cozmo anim convert INPUT OUTPUT
cozmo face EXPRESSION OUTPUT.png
cozmo dump CAPTURE.pcap
cozmo capture INTERFACE OUTPUT.pcap [--seconds N]
cozmo vision CASCADE.xml IMAGE
cozmo replay CAPTURE.pcap --yes [--timed] [--address HOST:PORT]
cozmo firmware signature FILE.safe
cozmo firmware update FILE.safe --yes [--address HOST:PORT]
cozmo say TEXT [--voice VOICE] [--address HOST:PORT]
cozmo app [--resources DIR] [--freeplay] [--desktop] [--audio] [--markers] [--seconds N] [--address HOST:PORT]

For capture, N is greater than 0 and at most 3600 seconds (default 10, fractions allowed).
For app, N is a whole number from 1 to 3600 seconds (default 60).
--yes confirms packet replay or firmware flashing.";

struct Arguments<'a> {
    positional: Vec<&'a str>,
    options: BTreeMap<&'a str, Option<&'a str>>,
}

impl<'a> Arguments<'a> {
    fn parse(
        raw: &'a [String],
        positional_count: std::ops::RangeInclusive<usize>,
        values: &[&str],
        switches: &[&str],
    ) -> Result<Self> {
        let mut args = Self {
            positional: Vec::new(),
            options: BTreeMap::new(),
        };
        let mut raw = raw.iter().map(String::as_str);
        while let Some(arg) = raw.next() {
            if arg == "--" {
                args.positional.extend(raw);
                break;
            }
            if !arg.starts_with('-') || arg == "-" {
                args.positional.push(arg);
                continue;
            }
            let value = if values.contains(&arg) {
                Some(
                    raw.next()
                        .filter(|value| {
                            !value.is_empty()
                                && (!value.starts_with('-')
                                    || (arg == "--seconds" && value.parse::<f64>().is_ok()))
                        })
                        .ok_or_else(|| Error::Detail(format!("{arg} requires a value")))?,
                )
            } else if switches.contains(&arg) {
                None
            } else {
                return Err(Error::Detail(format!(
                    "unknown option {arg}; run cozmo help"
                )));
            };
            if args.options.insert(arg, value).is_some() {
                return Err(Error::Detail(format!("duplicate option {arg}")));
            }
        }
        if !positional_count.contains(&args.positional.len()) {
            return Err(Error::Invalid(
                "wrong number of command arguments; run cozmo help",
            ));
        }
        Ok(args)
    }

    fn value(&self, key: &str) -> Option<&'a str> {
        self.options.get(key).copied().flatten()
    }

    fn has(&self, key: &str) -> bool {
        self.options.contains_key(key)
    }

    fn address(&self) -> Result<&'a str> {
        let address = self
            .value("--address")
            .unwrap_or(cozmo::connection::ROBOT_ADDR);
        let valid = address.rsplit_once(':').is_some_and(|(host, port)| {
            port.parse::<u16>().is_ok_and(|port| port != 0)
                && (!host.is_empty()
                    && host
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
                    || address.parse::<SocketAddr>().is_ok())
        });
        if !valid {
            return Err(Error::Invalid(
                "--address; expected HOST:PORT with a nonzero port",
            ));
        }
        Ok(address)
    }

    fn confirm(&self, command: &str) -> Result<()> {
        if self.has("--yes") {
            Ok(())
        } else {
            Err(Error::Detail(format!(
                "{command} requires --yes to confirm"
            )))
        }
    }
}

const MAX_PCAP_BYTES: u64 = 256 << 20;
const MAX_FIRMWARE_BYTES: u64 = 16 << 20;

/// Read a file named on the command line without letting its size exhaust memory.
fn read_input(path: &str, limit: u64) -> cozmo::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(Error::LengthOverflow);
    }
    Ok(bytes)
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
    let raw: Vec<_> = std::env::args().skip(1).collect();
    let (command, raw) = raw
        .split_first()
        .map_or(("help", &[][..]), |(command, raw)| (command.as_str(), raw));
    match command {
        "--version" => {
            Arguments::parse(raw, 0..=0, &[], &[])?;
            println!("cozmo {}", env!("CARGO_PKG_VERSION"));
        }
        "help" | "--help" | "-h" => {
            Arguments::parse(raw, 0..=0, &[], &[])?;
            println!("{HELP}");
        }
        "mcp" => {
            let args = Arguments::parse(
                raw,
                0..=0,
                &["--address", "--resources"],
                &["--allow-drive", "--no-edge-guard"],
            )?;
            let mut controller = cozmo::mcp_server::RobotController::new(
                args.address()?.into(),
                args.has("--allow-drive"),
            );
            controller.edge_guard = !args.has("--no-edge-guard");
            if let Some(root) = args.value("--resources") {
                controller.resources = root.into();
            }
            cozmo::mcp_server::serve_stdio(controller)?;
        }
        "resources" => match raw
            .split_first()
            .map(|(action, rest)| (action.as_str(), rest))
        {
            Some(("verify", raw)) => {
                let args = Arguments::parse(raw, 0..=1, &[], &[])?;
                let root = args
                    .positional
                    .first()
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
            Some(("prepare", raw)) => {
                let args = Arguments::parse(
                    raw,
                    1..=1,
                    &["--obb", "--dest"],
                    &[
                        "--force",
                        "--include-firmware",
                        "--allow-other-version",
                        "--allow-other-signer",
                    ],
                )?;
                let options = cozmo::resources::PrepareOptions {
                    obb: args.value("--obb").map(PathBuf::from),
                    dest: args.value("--dest").map(PathBuf::from),
                    force: args.has("--force"),
                    include_firmware: args.has("--include-firmware"),
                    allow_other_version: args.has("--allow-other-version"),
                    allow_other_signer: args.has("--allow-other-signer"),
                };
                println!(
                    "{}",
                    serde_json::to_string_pretty(&cozmo::resources::prepare(
                        args.positional[0],
                        &options
                    )?)?
                );
            }
            _ => return Err(Error::Invalid("resource command; run cozmo help")),
        },
        "anim" => match raw
            .split_first()
            .map(|(action, rest)| (action.as_str(), rest))
        {
            Some(("inspect", raw)) => {
                let args = Arguments::parse(raw, 1..=1, &[], &[])?;
                let clips = cozmo::anim::AnimClips::load(args.positional[0])?;
                println!("{}", serde_json::to_string_pretty(&clips.to_json())?);
            }
            Some(("convert", raw)) => {
                let args = Arguments::parse(raw, 2..=2, &[], &[])?;
                cozmo::anim::AnimClips::load(args.positional[0])?.save(args.positional[1])?;
            }
            _ => return Err(Error::Invalid("animation command; run cozmo help")),
        },
        "face" => {
            let args = Arguments::parse(raw, 2..=2, &[], &[])?;
            let face = cozmo::procedural_face::ProceduralFace::expression(args.positional[0])?;
            image::GrayImage::from_raw(128, 64, face.render().map(|v| v * 255).to_vec())
                .unwrap()
                .save(args.positional[1])?;
        }
        "dump" => {
            let args = Arguments::parse(raw, 1..=1, &[], &[])?;
            let frames =
                cozmo::capture::read_pcap(&read_input(args.positional[0], MAX_PCAP_BYTES)?)?;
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
            let args = Arguments::parse(raw, 1..=1, &["--address"], &["--timed", "--yes"])?;
            args.confirm("replay")?;
            let address = args.address()?;
            let frames =
                cozmo::capture::read_pcap(&read_input(args.positional[0], MAX_PCAP_BYTES)?)?;
            let mut client = cozmo::Client::connect(address, Duration::from_secs(5))?;
            let count =
                cozmo::capture::replay(client.connection_mut(), &frames, args.has("--timed"))?;
            client.disconnect()?;
            println!("Replayed {count} packets");
        }
        "capture" => {
            let args = Arguments::parse(raw, 2..=2, &["--seconds"], &[])?;
            let seconds = args
                .value("--seconds")
                .unwrap_or("10")
                .parse::<f64>()
                .ok()
                .filter(|s| *s > 0. && *s <= MAX_SECONDS as f64)
                .ok_or(Error::Invalid(
                    "--seconds; expected a finite number greater than 0 and at most 3600",
                ))?;
            std::fs::write(
                args.positional[1],
                cozmo::capture::capture_live(args.positional[0], seconds, "tcpdump")?,
            )?;
        }
        "vision" => {
            let args = Arguments::parse(raw, 2..=2, &[], &[])?;
            let detector = cozmo::vision::FaceDetector::load(args.positional[0])?;
            let image = image::open(args.positional[1])?.to_luma8();
            println!("{}", serde_json::to_string(&detector.detect(&image))?);
        }
        "firmware" => match raw
            .split_first()
            .map(|(action, rest)| (action.as_str(), rest))
        {
            Some(("signature", raw)) => {
                let args = Arguments::parse(raw, 1..=1, &[], &[])?;
                let bytes = read_input(args.positional[0], MAX_FIRMWARE_BYTES)?;
                let signature = cozmo::firmware::signature(&bytes)?;
                println!("{}", serde_json::to_string_pretty(&signature)?);
            }
            Some(("update", raw)) => {
                let args = Arguments::parse(raw, 1..=1, &["--address"], &["--yes"])?;
                args.confirm("firmware update")?;
                let address = args.address()?;
                let bytes = read_input(args.positional[0], MAX_FIRMWARE_BYTES)?;
                cozmo::firmware::signature(&bytes)?;
                let mut connection =
                    cozmo::connection::Connection::connect(address, Duration::from_secs(5))?;
                connection.send(&cozmo::protocol::Enable::default())?;
                connection.send(&cozmo::protocol::Enable::default())?;
                connection.flush(Duration::from_secs(2))?;
                cozmo::firmware::update(&mut connection, &bytes)?;
                connection.disconnect(Duration::from_secs(1))?;
            }
            _ => return Err(Error::Invalid("firmware command; run cozmo help")),
        },
        "say" => {
            let args = Arguments::parse(raw, 1..=1, &["--voice", "--address"], &[])?;
            let text = args.positional[0];
            let voice = args.value("--voice").unwrap_or("en");
            let mut client = cozmo::Client::connect(args.address()?, Duration::from_secs(5))?;
            client.say_text(text, voice)?;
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
            let args = Arguments::parse(
                raw,
                0..=0,
                &["--resources", "--seconds", "--address"],
                &["--freeplay", "--desktop", "--markers", "--audio"],
            )?;
            let seconds = args
                .value("--seconds")
                .unwrap_or("60")
                .parse::<u64>()
                .ok()
                .filter(|s| (1..=MAX_SECONDS).contains(s))
                .ok_or(Error::Invalid(
                    "--seconds; expected a whole number from 1 to 3600",
                ))?;
            let address = args.address()?;
            #[cfg(not(feature = "desktop"))]
            if args.has("--desktop") {
                cozmo::viewer::desktop_available()?;
            }
            let mut client = cozmo::Client::connect(address, Duration::from_secs(5))?;
            client.enable_procedural_face(true)?;
            let root = args
                .value("--resources")
                .map(PathBuf::from)
                .unwrap_or_else(cozmo::resources::resource_root);
            client.load_anims(&root)?;
            let now = client.now();
            let mut brain = cozmo::brain::Brain::load(&root, args.has("--freeplay"), now)?;
            if args.has("--markers") {
                brain.enable_markers(&root)?;
            }
            if args.has("--audio") {
                if let Some(lib) = client.animation_library.as_mut() {
                    lib.enable_audio("vgmstream-cli")?;
                }
            }
            client.enable_camera(true, false)?;
            #[cfg(feature = "desktop")]
            let mut window = if args.has("--desktop") {
                Some(cozmo::viewer::Window::new("Cozmo camera", 320, 240)?)
            } else {
                None
            };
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
