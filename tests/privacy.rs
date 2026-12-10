//! Face registry privacy and firmware transfer checks, with synthetic data only.
use cozmo::{
    connection::Connection,
    face_registry::{FaceRegistry, MAX_SAMPLES},
    firmware,
    protocol::{FirmwareUpdate, FirmwareUpdateResult, PacketType},
};
use image::GrayImage;
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("cozmo-privacy-{:x}", rand::random::<u64>()));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn face() -> GrayImage {
    GrayImage::from_fn(64, 64, |x, y| image::Luma([(x * 7 + y * y) as u8]))
}
const ID: &str = "0123456789ab4def8123456789abcdef";

fn sample(root: &Path, folder: &str, name: &str) -> PathBuf {
    let dir = root.join(folder);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("name.txt"), name).unwrap();
    face().save(dir.join("face.png")).unwrap();
    dir
}

#[test]
fn only_the_descriptor_is_stored_unless_the_image_is_asked_for() {
    let tmp = Temp::new();
    let root = tmp.0.join("faces");
    let mut registry = FaceRegistry::open(&root).unwrap();
    registry.enroll("Alice", &face()).unwrap();
    let id = registry.list()[0].id.clone();
    assert!(root.join(&id).join("descriptor.bin").is_file());
    assert!(!root.join(&id).join("face.png").exists());
    registry.enroll_keeping_image("Bob", &face()).unwrap();
    let bob = registry.list()[1].id.clone();
    assert!(root.join(bob).join("face.png").is_file());

    let mut reloaded = FaceRegistry::open(&root).unwrap();
    assert_eq!(reloaded.list().len(), 2);
    assert!(reloaded.identify(&face()).is_some());
    assert!(reloaded.remove(&id).unwrap());
    assert!(!reloaded.remove(&id).unwrap());
    assert!(!root.join(&id).exists());
    assert_eq!(reloaded.list()[0].name, "Bob");
    assert!(reloaded.remove("../faces").is_err());
    reloaded.clear().unwrap();
    assert!(reloaded.list().is_empty());
    assert!(!root.exists());
}

#[test]
fn debug_output_has_no_names_or_descriptors() {
    let tmp = Temp::new();
    let mut registry = FaceRegistry::open(tmp.0.join("faces")).unwrap();
    registry.enroll("Alice", &face()).unwrap();
    let text = format!("{registry:?} {:?}", registry.list());
    assert!(!text.contains("Alice"), "{text}");
    assert!(!text.contains(&registry.list()[0].id), "{text}");
    assert!(text.len() < 200, "{text}");
}

#[cfg(unix)]
fn assert_private(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "{path:?}: {mode:o}");
    if path.is_dir() {
        for entry in std::fs::read_dir(path).unwrap() {
            assert_private(&entry.unwrap().path());
        }
    }
}

#[cfg(unix)]
#[test]
fn enrolled_data_is_private_and_a_permissive_root_is_fixed() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = Temp::new();
    let root = tmp.0.join("faces");
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o777)).unwrap();
    let mut registry = FaceRegistry::open(&root).unwrap();
    registry.enroll_keeping_image("Alice", &face()).unwrap();
    assert_private(&root);
}

/// Child of the next test: it runs with an empty umask.
#[cfg(unix)]
#[test]
#[ignore = "helper run by modes_do_not_depend_on_the_umask"]
fn enroll_for_umask_test() {
    let root = std::env::var_os("COZMO_PRIVACY_ROOT").expect("COZMO_PRIVACY_ROOT");
    let mut registry = FaceRegistry::open(root).unwrap();
    registry.enroll_keeping_image("Alice", &face()).unwrap();
}

#[cfg(unix)]
#[test]
fn modes_do_not_depend_on_the_umask() {
    let tmp = Temp::new();
    let root = tmp.0.join("new/faces");
    let status = std::process::Command::new("sh")
        .args(["-c", "umask 000; exec \"$0\" \"$@\""])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "enroll_for_umask_test", "--ignored"])
        .env("COZMO_PRIVACY_ROOT", &root)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    assert_private(&tmp.0.join("new"));
}

#[cfg(unix)]
#[test]
fn symlinked_files_are_refused_without_being_read() {
    for file in ["name.txt", "face.png", "descriptor.bin"] {
        let tmp = Temp::new();
        let dir = sample(&tmp.0, ID, "Alice");
        let _ = std::fs::remove_file(dir.join(file));
        std::os::unix::fs::symlink("/dev/zero", dir.join(file)).unwrap();
        let start = Instant::now();
        assert!(FaceRegistry::open(&tmp.0).is_err(), "{file}");
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}

#[test]
fn oversized_files_and_images_are_not_loaded() {
    let tmp = Temp::new();
    let dir = sample(&tmp.0, ID, &"x".repeat(10_000));
    assert!(FaceRegistry::open(&tmp.0).is_err());
    std::fs::write(dir.join("name.txt"), "Alice").unwrap();
    assert_eq!(FaceRegistry::open(&tmp.0).unwrap().list().len(), 1);
    GrayImage::new(2000, 8).save(dir.join("face.png")).unwrap();
    assert!(FaceRegistry::open(&tmp.0).unwrap().list().is_empty());
}

#[test]
fn only_identifier_directories_are_loaded() {
    let tmp = Temp::new();
    for folder in ["mallory", &ID.to_uppercase(), &format!(".tmp-{ID}")] {
        sample(&tmp.0, folder, "Mallory");
    }
    let registry = FaceRegistry::open(&tmp.0).unwrap();
    assert!(registry.list().is_empty());
    assert!(registry.identify(&face()).is_none());
}

#[test]
fn sample_count_is_capped() {
    let tmp = Temp::new();
    for i in 0..=MAX_SAMPLES {
        // A stored descriptor, much faster to load than an image.
        let dir = tmp.0.join(format!("{i:012x}4def8123456789abcdef"));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("name.txt"), "Alice").unwrap();
        std::fs::write(dir.join("descriptor.bin"), vec![0; 8 * 8 * 256 * 4]).unwrap();
    }
    let mut registry = FaceRegistry::open(&tmp.0).unwrap();
    assert_eq!(registry.list().len(), MAX_SAMPLES);
    assert!(registry.enroll("Bob", &face()).is_err());
}

#[test]
fn clear_removes_interrupted_enrollments_and_keeps_other_files() {
    let tmp = Temp::new();
    let staging = sample(&tmp.0, &format!(".tmp-{ID}"), "Alice");
    let dir = sample(&tmp.0, ID, "Alice");
    std::fs::write(dir.join("keep.txt"), "other data").unwrap();
    let mut registry = FaceRegistry::open(&tmp.0).unwrap();
    registry.clear().unwrap();
    assert!(!staging.exists());
    assert!(!dir.join("name.txt").exists());
    assert!(!dir.join("face.png").exists());
    assert!(dir.join("keep.txt").exists());
    assert!(registry.identify(&face()).is_none());
}

#[test]
fn a_failed_clear_forgets_the_faces() {
    let tmp = Temp::new();
    let dir = sample(&tmp.0, ID, "Alice");
    let mut registry = FaceRegistry::open(&tmp.0).unwrap();
    // A directory where a file is expected makes the deletion fail.
    std::fs::remove_file(dir.join("face.png")).unwrap();
    std::fs::create_dir(dir.join("face.png")).unwrap();
    assert!(registry.clear().is_err());
    assert!(registry.identify(&face()).is_none());
}

fn image_with_header(header: &str) -> Vec<u8> {
    let mut data = vec![0; 2048];
    data[..header.len()].copy_from_slice(header.as_bytes());
    data
}

#[test]
fn firmware_header_fields_are_typed() {
    let hex = "0123456789abcdef0123456789abcdef01234567";
    let header = |version: &str, wifi: &str| {
        image_with_header(&format!(
            r#"{{"version":{version},"wifiSig":{wifi},"rtipSig":"{hex}","bodySig":"{hex}"}}"#
        ))
    };
    let good = format!("\"{hex}\"");
    assert!(firmware::signature(&header("2381", &good)).is_ok());
    for version in ["\"2381\"", "2381.5", "-1", "null", "4294967296"] {
        assert!(
            firmware::signature(&header(version, &good)).is_err(),
            "{version}"
        );
    }
    let short = format!("\"{}\"", &hex[1..]);
    let not_hex = format!("\"{}g\"", &hex[1..]);
    for wifi in ["1", "null", "[]", "\"\"", &short, &not_hex] {
        assert!(
            firmware::signature(&header("2381", wifi)).is_err(),
            "{wifi}"
        );
    }
}

#[test]
fn premature_completion_status_does_not_advance_the_transfer() {
    let mut server = Connection::listen("127.0.0.1:0").unwrap();
    let address = server.local_addr().unwrap();
    let peer = std::thread::spawn(move || {
        let mut chunks = vec![];
        // When the real acknowledgement of chunk 0 is due.
        let mut pending: Option<Instant> = None;
        let deadline = Instant::now() + Duration::from_secs(10);
        let reply = |server: &mut Connection, chunk_id, status| {
            server
                .send(&FirmwareUpdateResult {
                    chunk_id,
                    status,
                    ..Default::default()
                })
                .unwrap();
        };
        while Instant::now() < deadline {
            if pending.is_some_and(|due| Instant::now() >= due) {
                assert_eq!(chunks, [0], "advanced without an acknowledgement");
                reply(&mut server, 0, 0);
                pending = None;
            }
            let Some(packet) = server.poll(Duration::from_millis(10)).unwrap() else {
                continue;
            };
            if let Ok(chunk) = packet.parse::<FirmwareUpdate>() {
                chunks.push(chunk.chunk_id);
                match chunk.chunk_id {
                    0 => {
                        reply(&mut server, 0, 10);
                        reply(&mut server, 7, 0);
                        pending = Some(Instant::now() + Duration::from_millis(300));
                    }
                    u16::MAX => reply(&mut server, u16::MAX, 10),
                    id => reply(&mut server, id, 0),
                }
            }
            if packet.kind == PacketType::Disconnect {
                return chunks;
            }
        }
        panic!("OTA simulator timed out");
    });
    let timeout = Duration::from_secs(2);
    let mut client = Connection::connect(address, timeout).unwrap();
    let data = image_with_header(r#"{"version":1,"wifiSig":"a","rtipSig":"b","bodySig":"c"}"#);
    firmware::update(&mut client, &data).unwrap();
    client.disconnect(timeout).unwrap();
    assert_eq!(peer.join().unwrap(), [0, 1, u16::MAX]);
}
