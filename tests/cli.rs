use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};
#[test]
fn mcp_stdio_is_json_only_and_handles_eof() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_cozmo"))
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for request in [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"status","arguments":{}}}),
        ] {
            writeln!(stdin, "{request}").unwrap();
        }
    }
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let lines: Vec<Value> = String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 16);
    assert_eq!(lines[2]["result"]["isError"], true);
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
