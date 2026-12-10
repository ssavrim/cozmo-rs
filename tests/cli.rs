use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};
fn mcp_requests(input: &[u8]) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_cozmo"))
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(result.stderr.is_empty());
    String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}

#[test]
fn mcp_stdio_is_json_only_and_handles_eof() {
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"status","arguments":{}}}),
    ];
    let input = requests
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let lines = mcp_requests(input.as_bytes());
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 16);
    assert_eq!(lines[2]["result"]["isError"], true);

    let lines = mcp_requests(requests[0].to_string().as_bytes());
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["result"]["protocolVersion"], "2025-11-25");
}

#[test]
fn mcp_stdio_reports_oversized_lines_and_resumes_at_the_next_request() {
    let max = 1 << 20;
    let oversized = vec![b' '; max + 16];
    let lines = mcp_requests(&oversized);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["id"], Value::Null);
    assert_eq!(lines[0]["error"]["code"], -32000);

    let mut input = oversized;
    input.push(b'\n');
    let initialize = br#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#;
    input.extend_from_slice(initialize);
    input.resize(max + 16 + 1 + max, b' ');
    let lines = mcp_requests(&input);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["error"]["message"], "request exceeds 1 MiB");
    assert_eq!(lines[1]["id"], 1);
    assert_eq!(lines[1]["result"]["protocolVersion"], "2025-11-25");
}

#[test]
fn invalid_options_and_unconfirmed_commands_fail_before_contacting_the_robot() {
    // A stand-in robot that records whether any command tried to contact it.
    let robot = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    robot.set_nonblocking(true).unwrap();
    let address = robot.local_addr().unwrap().to_string();
    let address = address.as_str();

    let reject = |args: &[&str], expected: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_cozmo"))
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains(expected), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?}");
    };

    for (args, option) in [
        (&["mcp", "--address"][..], "--address"),
        (&["mcp", "--resources"], "--resources"),
        (&["mcp", "--resources", "--allow-drive"], "--resources"),
        (&["mcp", "--address", address, "--address"], "--address"),
        (&["app", "--address", address, "--address"], "--address"),
        (&["app", "--address", address, "--resources"], "--resources"),
        (&["app", "--address", address, "--seconds"], "--seconds"),
        (
            &["say", "hello", "--address", address, "--address"],
            "--address",
        ),
        (
            &["say", "hello", "--address", address, "--voice"],
            "--voice",
        ),
        (&["capture", "lo", "out.pcap", "--seconds"], "--seconds"),
        (&["resources", "prepare", "source", "--dest"], "--dest"),
        (&["resources", "prepare", "source", "--obb"], "--obb"),
        (
            &["replay", "capture.pcap", "--yes", "--address"],
            "--address",
        ),
        (
            &["firmware", "update", "file.safe", "--yes", "--address"],
            "--address",
        ),
    ] {
        reject(args, &format!("{option} requires a value"));
    }

    for seconds in ["abc", "NaN", "inf", "-1", "0", "3601", "1e999"] {
        reject(
            &["capture", "lo", "out.pcap", "--seconds", seconds],
            "--seconds",
        );
        reject(
            &["app", "--address", address, "--seconds", seconds],
            "--seconds",
        );
    }
    reject(
        &["app", "--address", address, "--seconds", "0.5"],
        "--seconds",
    );
    reject(&["mcp", "--address", "127.0.0.1:abc"], "--address");
    reject(&["mcp", "--address", "127.0.0.1:0"], "--address");
    reject(&["mcp", "--voice", "en"], "unknown option --voice");
    reject(
        &["app", "--address", address, "--timed"],
        "unknown option --timed",
    );
    reject(
        &["mcp", "--allow-drive", "--allow-drive"],
        "duplicate option --allow-drive",
    );
    reject(&["mcp", "extra"], "wrong number of command arguments");
    reject(
        &["replay", "capture.pcap", "--address", address],
        "replay requires --yes",
    );
    reject(
        &["firmware", "update", "file.safe", "--address", address],
        "firmware update requires --yes",
    );

    let received = robot.recv_from(&mut [0; 2048]);
    assert_eq!(
        received.unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "a rejected command contacted the robot"
    );
}
#[test]
fn cli_converts_animation_files_and_previews_faces() {
    let root = std::env::temp_dir().join(format!("cozmo-cli-{:x}", rand::random::<u64>()));
    std::fs::create_dir(&root).unwrap();
    let file = root.join("animation.bin");
    let result = Command::new(env!("CARGO_BIN_EXE_cozmo"))
        .args(["anim", "convert", "tests/fixtures/animation_reference.json"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        cozmo::anim::AnimClips::load(file).unwrap().clips[0].name,
        "synthetic-parity"
    );
    let png = root.join("face.png");
    assert!(
        Command::new(env!("CARGO_BIN_EXE_cozmo"))
            .args(["face", "Happiness"])
            .arg(&png)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(image::open(png).unwrap().to_luma8().dimensions(), (128, 64));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn oversized_input_files_are_refused() {
    let path = std::env::temp_dir().join(format!("cozmo-oversized-{}.safe", std::process::id()));
    // A sparse file: only its length matters.
    std::fs::File::create(&path)
        .unwrap()
        .set_len((16 << 20) + 1)
        .unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_cozmo"))
        .args(["firmware", "signature"])
        .arg(&path)
        .output()
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.to_lowercase().contains("length") || error.to_lowercase().contains("large"),
        "{error}"
    );
}
