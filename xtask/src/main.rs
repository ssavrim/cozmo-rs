//! `cargo xtask`: write the protocol code from `protocol/schema.json`.
//!
//! The outputs are committed: `src/protocol/generated.rs`, and `tests/wire_compatibility.rs`, which checks the
//! codecs against the reference bytes of `tests/fixtures/packets.tsv`.
use serde_json::Value;
use std::{collections::BTreeMap, error::Error, fs, path::Path, process::Command};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const PRIMITIVES: [&str; 9] = ["f32", "f64", "bool", "u8", "u16", "u32", "i8", "i16", "i32"];
const KEYWORDS: [&str; 5] = ["type", "loop", "ref", "move", "match"];
/// Messages too large to be stored inline in `DecodedPacket`.
const BOXED: [&str; 2] = ["OutputAudio", "FirmwareUpdate"];

/// `SomeName` as `some_name`, escaped when it is a keyword.
fn snake(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::new();
    for (i, c) in chars.iter().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            let previous = chars[i - 1];
            let end_of_word = previous.is_ascii_lowercase() || previous.is_ascii_digit();
            let end_of_acronym = previous.is_ascii_uppercase()
                && chars.get(i + 1).is_some_and(char::is_ascii_lowercase);
            if end_of_word || end_of_acronym {
                out.push('_');
            }
        }
        out.push(c.to_ascii_lowercase());
    }
    if KEYWORDS.contains(&out.as_str()) {
        out.insert_str(0, "r#");
    }
    out
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| format!("{key}: a string is expected in {value}").into())
}

fn list<'a>(value: &'a Value, key: &str) -> Result<&'a [Value]> {
    value[key]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| format!("{key}: an array is expected").into())
}

/// A JSON scalar as a Rust literal.
fn literal(value: &Value) -> String {
    match value {
        Value::Null => "0".into(),
        other => other.to_string(),
    }
}

struct Schema<'a> {
    enums: &'a [Value],
    structs: &'a [Value],
    packets: &'a [Value],
}

impl Schema<'_> {
    fn is_enum(&self, name: &str) -> bool {
        self.enums.iter().any(|e| e["name"] == name)
    }

    fn rust_type(&self, field: &Value) -> Result<String> {
        Ok(match text(field, "type")? {
            "array" => format!(
                "[{}; {}]",
                self.rust_type(&field["element"])?,
                field["length"]
            ),
            "vec" => format!("Vec<{}>", self.rust_type(&field["element"])?),
            "string" => "String".into(),
            other => other.into(),
        })
    }

    fn default_value(&self, field: &Value) -> Result<String> {
        Ok(match text(field, "type")? {
            "array" => format!(
                "std::array::from_fn(|_| {})",
                self.default_value(&field["element"])?
            ),
            "vec" => "Vec::new()".into(),
            "string" => format!("{}.into()", field["default"]),
            name if self.is_enum(name) => format!("{name}({})", literal(&field["default"])),
            name if PRIMITIVES.contains(&name) => literal(&field["default"]),
            name => format!("{name}::default()"),
        })
    }

    /// A value of the fixtures as a Rust expression of the type of the field.
    fn value(&self, field: &Value, value: &Value) -> Result<String> {
        Ok(match text(field, "type")? {
            kind @ ("array" | "vec") => {
                let items = value
                    .as_array()
                    .ok_or("array value")?
                    .iter()
                    .map(|v| self.value(&field["element"], v))
                    .collect::<Result<Vec<_>>>()?;
                let prefix = if kind == "vec" { "vec!" } else { "" };
                format!("{prefix}[{}]", items.join(", "))
            }
            "string" => format!("{value}.into()"),
            name if self.is_enum(name) => format!("{name}({})", literal(value)),
            name if PRIMITIVES.contains(&name) => literal(value),
            name => self.structure(name, value)?,
        })
    }

    fn structure(&self, name: &str, value: &Value) -> Result<String> {
        let declaration = self
            .structs
            .iter()
            .chain(self.packets)
            .find(|s| s["name"] == name)
            .ok_or_else(|| format!("unknown structure {name}"))?;
        let fields = list(declaration, "fields")?
            .iter()
            .map(|field| {
                let key = text(field, "name")?;
                Ok(format!(
                    "{}: {}",
                    snake(key),
                    self.value(field, &value[key])?
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(format!("{name} {{ {} }}", fields.join(", ")))
    }

    fn packet_kind(packet: &Value) -> Result<(&'static str, String)> {
        let kind = match packet["kind"].as_u64() {
            Some(2) => "Connect",
            Some(3) => "Disconnect",
            Some(4) => "Command",
            Some(5) => "Event",
            Some(10) => "Keyframe",
            Some(11) => "Ping",
            _ => return Err(format!("unknown packet kind in {packet}").into()),
        };
        let id = match packet["id"].as_u64() {
            Some(id) => format!("Some({id})"),
            None => "None".into(),
        };
        Ok((kind, id))
    }

    fn codecs(&self, firmware: &Value) -> Result<String> {
        let mut out: Vec<String> = vec![
            "// Generated by `cargo xtask`; do not edit.".into(),
            format!("// Protocol declaration of PyCozmo; firmware {firmware}."),
            "// Explicit schema defaults share one generation path, including nonzero defaults."
                .into(),
            "#![allow(clippy::derivable_impls)]".into(),
            "use super::{PacketType, wire::*};".into(),
            "use crate::Result;".into(),
            String::new(),
        ];
        let mut add = |line: String| out.push(line);
        for e in self.enums {
            let (name, base) = (text(e, "name")?, text(e, "type")?);
            add("/// Wire enum preserving unknown firmware values.".into());
            add("#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]".into());
            add(format!("pub struct {name}(pub {base});"));
            add(format!("impl {name} {{"));
            for member in list(e, "members")? {
                add(format!(
                    "    pub const {}: Self = Self({});",
                    snake(member[0].as_str().ok_or("member name")?)
                        .to_uppercase()
                        .replace("R#", "r#"),
                    member[1]
                ));
            }
            add("}".into());
            add(format!("impl Wire for {name} {{"));
            add("fn write(&self, out: &mut Vec<u8>) -> Result<()> { self.0.write(out) }".into());
            add(format!(
                "fn read(reader: &mut Reader<'_>) -> Result<Self> {{ Ok(Self({base}::read(reader)?)) }}"
            ));
            add("}".into());
        }
        let messages = self.packets.iter().map(|p| (p, true));
        for (s, is_packet) in self.structs.iter().map(|s| (s, false)).chain(messages) {
            let (name, fields) = (text(s, "name")?, list(s, "fields")?);
            add("#[derive(Debug, Clone, PartialEq)]".into());
            add(format!("pub struct {name} {{"));
            for f in fields {
                add(format!(
                    "    pub {}: {},",
                    snake(text(f, "name")?),
                    self.rust_type(f)?
                ));
            }
            add("}".into());
            add(format!("impl Default for {name} {{"));
            add("fn default() -> Self { Self {".into());
            for f in fields {
                add(format!(
                    "    {}: {},",
                    snake(text(f, "name")?),
                    self.default_value(f)?
                ));
            }
            add("} }".into());
            add("}".into());
            add(format!("impl Wire for {name} {{"));
            add("fn write(&self, out: &mut Vec<u8>) -> Result<()> {".into());
            if fields.is_empty() {
                add("let _ = out;".into());
            }
            for f in fields {
                let field = snake(text(f, "name")?);
                add(match text(f, "type")? {
                    "vec" => format!("write_vec(&self.{field}, {}, out)?;", f["width"]),
                    "string" => format!("write_string(&self.{field}, {}, out)?;", f["width"]),
                    _ => format!("self.{field}.write(out)?;"),
                });
            }
            add("Ok(())".into());
            add("}".into());
            add("fn read(reader: &mut Reader<'_>) -> Result<Self> {".into());
            if fields.is_empty() {
                add("let _ = reader;".into());
            }
            add("Ok(Self {".into());
            for f in fields {
                let value = match text(f, "type")? {
                    "vec" => format!("read_vec(reader, {})?", f["width"]),
                    "string" => format!("read_string(reader, {})?", f["width"]),
                    _ => "Wire::read(reader)?".into(),
                };
                add(format!("{}: {value},", snake(text(f, "name")?)));
            }
            add("})".into());
            add("}".into());
            add("}".into());
            if is_packet {
                let (kind, id) = Self::packet_kind(s)?;
                add(format!("impl super::Message for {name} {{"));
                add(format!(
                    "const PACKET_TYPE: PacketType = PacketType::{kind};"
                ));
                add(format!("const ID: Option<u8> = {id};"));
                add("}".into());
            }
        }
        add("/// Typed decoding of every declared message. Unknown/truncated versions remain raw packets.".into());
        add("#[derive(Debug, Clone, PartialEq)]".into());
        add("pub enum DecodedPacket {".into());
        for p in self.packets {
            let name = text(p, "name")?;
            add(if BOXED.contains(&name) {
                format!("    {name}(Box<{name}>),")
            } else {
                format!("    {name}({name}),")
            });
        }
        add("}".into());
        add("impl super::Packet {".into());
        add("pub fn decode(&self) -> Result<Option<DecodedPacket>> {".into());
        add("Ok(match (self.kind, self.id) {".into());
        for p in self.packets {
            let name = text(p, "name")?;
            let (kind, id) = Self::packet_kind(p)?;
            let mut decoded = format!("{name}::from_bytes(&self.payload)?");
            if BOXED.contains(&name) {
                decoded = format!("Box::new({decoded})");
            }
            add(format!(
                "(PacketType::{kind}, {id}) => Some(DecodedPacket::{name}({decoded})),"
            ));
        }
        for line in ["_ => None,", "})", "}", "}"] {
            add(line.into());
        }
        Ok(out.join("\n") + "\n")
    }

    fn tests(&self, fixtures: &str) -> Result<String> {
        let mut samples = BTreeMap::new();
        for line in fixtures.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.get(1) == Some(&"sample") {
                samples.insert(parts[0], serde_json::from_str::<Value>(parts[5])?);
            }
        }
        let mut out: Vec<String> = [
            "// Generated by `cargo xtask`; do not edit. The expected bytes are reference encodings.",
            "use cozmo::protocol::{*, wire::Wire};",
            "#[test]",
            "fn wire_compatibility() {",
            "let fixtures = include_str!(\"fixtures/packets.tsv\");",
            "for line in fixtures.lines() { let fields: Vec<_> = line.split('\\t').collect();",
            "let bytes: Vec<u8> = fields[4].as_bytes().chunks_exact(2).map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap()).collect();",
            "let expected_kind: u8 = fields[2].parse().unwrap();",
            "let expected_id = if fields[3] == \"-\" { None } else { Some(fields[3].parse::<u8>().unwrap()) };",
            "match fields[0] {",
        ]
        .map(String::from)
        .into();
        for p in self.packets {
            let name = text(p, "name")?;
            let sample = samples
                .get(name)
                .ok_or_else(|| format!("no fixture for {name}"))?;
            let value = self.structure(name, sample)?;
            out.extend([
                format!("\"{name}\" => {{"),
                format!("assert_eq!({name}::PACKET_TYPE as u8, expected_kind); assert_eq!({name}::ID, expected_id);"),
                format!("let value = {name}::from_bytes(&bytes).unwrap();"),
                format!("if fields[1] == \"sample\" {{ assert_eq!(value, {value}); }}"),
                format!("assert_eq!(value.to_bytes().unwrap(), bytes, \"{name} roundtrip\");"),
                format!("if fields[1] == \"default\" {{ assert_eq!({name}::default().to_bytes().unwrap(), bytes, \"{name} default\"); }}"),
                "let packet = value.to_packet().unwrap(); assert_eq!(packet.payload, bytes); assert!(packet.decode().unwrap().is_some());".into(),
                "}".into(),
            ]);
        }
        out.extend(
            [
                "_ => panic!(\"unrecognized fixture {}\", fields[0]),",
                "}",
                "}",
                "}",
            ]
            .map(String::from),
        );
        Ok(out.join("\n") + "\n")
    }
}

fn main() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or("repository root")?;
    let data: Value =
        serde_json::from_str(&fs::read_to_string(root.join("protocol/schema.json"))?)?;
    let schema = Schema {
        enums: list(&data, "enums")?,
        structs: list(&data, "structs")?,
        packets: list(&data, "packets")?,
    };
    let codecs = root.join("src/protocol/generated.rs");
    let tests = root.join("tests/wire_compatibility.rs");
    fs::write(&codecs, schema.codecs(&data["firmware_version"])?)?;
    let fixtures = fs::read_to_string(root.join("tests/fixtures/packets.tsv"))?;
    fs::write(&tests, schema.tests(&fixtures)?)?;
    let status = Command::new("rustfmt")
        .args(["--edition", "2024"])
        .args([&codecs, &tests])
        .status()?;
    if !status.success() {
        return Err("rustfmt failed".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::snake;

    #[test]
    fn names_follow_the_rust_conventions() {
        for (name, expected) in [
            ("LightState", "light_state"),
            ("NVStorageOp", "nv_storage_op"),
            ("robot_id", "robot_id"),
            ("hasAlts", "has_alts"),
            ("type", "r#type"),
        ] {
            assert_eq!(snake(name), expected);
        }
    }
}
