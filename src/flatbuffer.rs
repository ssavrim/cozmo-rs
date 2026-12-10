//! Safe, bounds-checked codec for the project's CozmoAnim FlatBuffers schema.
//! All offsets are relative and validated; no generated unsafe accessor is used.
use crate::{Error, Result};
use serde_json::{Map, Value, json};
pub(crate) const MAX_FILE_BYTES: usize = 32 << 20;
const MAX_DECODED_BYTES: usize = 64 << 20;
const VALUE_BYTES: usize = std::mem::size_of::<Value>();

fn charge(remaining: &mut usize, amount: usize) -> Result<()> {
    *remaining = remaining.checked_sub(amount).ok_or(Error::LengthOverflow)?;
    Ok(())
}
fn schema() -> Value {
    serde_json::from_str(include_str!("../protocol/animation_schema.json"))
        .expect("embedded animation schema")
}
fn bytes<const N: usize>(data: &[u8], at: usize) -> Result<[u8; N]> {
    data.get(at..at.checked_add(N).ok_or(Error::LengthOverflow)?)
        .ok_or(Error::Truncated)?
        .try_into()
        .map_err(|_| Error::Truncated)
}
fn u32_at(data: &[u8], at: usize) -> Result<usize> {
    Ok(u32::from_le_bytes(bytes(data, at)?) as usize)
}
fn target(data: &[u8], at: usize) -> Result<usize> {
    at.checked_add(u32_at(data, at)?)
        .filter(|n| *n < data.len())
        .ok_or(Error::Truncated)
}
fn width(t: &str) -> usize {
    match t {
        "bool" | "byte" | "ubyte" => 1,
        "short" | "ushort" => 2,
        "long" => 8,
        _ => 4,
    }
}
fn scalar(data: &[u8], at: usize, t: &str) -> Result<Value> {
    Ok(match t {
        "bool" => json!(bytes::<1>(data, at)?[0] != 0),
        "byte" => json!(i8::from_le_bytes(bytes(data, at)?)),
        "ubyte" => json!(bytes::<1>(data, at)?[0]),
        "short" => json!(i16::from_le_bytes(bytes(data, at)?)),
        "ushort" => json!(u16::from_le_bytes(bytes(data, at)?)),
        "long" => json!(i64::from_le_bytes(bytes(data, at)?)),
        "float" => {
            let n = f32::from_le_bytes(bytes(data, at)?);
            if !n.is_finite() {
                return Err(Error::Invalid("animation float"));
            }
            json!(n)
        }
        "uint" => json!(u32::from_le_bytes(bytes(data, at)?)),
        _ => return Err(Error::Invalid("FlatBuffer scalar")),
    })
}
fn read_table(
    data: &[u8],
    at: usize,
    name: &str,
    schema: &Value,
    depth: usize,
    remaining: &mut usize,
) -> Result<Value> {
    if depth > 32 {
        return Err(Error::Invalid("FlatBuffer nesting"));
    }
    let delta = i32::from_le_bytes(bytes(data, at)?) as i64;
    let vt = (at as i64)
        .checked_sub(delta)
        .filter(|v| *v >= 0)
        .ok_or(Error::Invalid("vtable"))? as usize;
    let vlen = u16::from_le_bytes(bytes(data, vt)?) as usize;
    if vlen < 4 || vt.checked_add(vlen).is_none_or(|n| n > data.len()) {
        return Err(Error::Truncated);
    }
    let fields = schema[name]
        .as_array()
        .ok_or(Error::Invalid("animation table"))?;
    charge(remaining, VALUE_BYTES)?;
    let mut object = Map::new();
    for (i, field) in fields.iter().enumerate() {
        let name = field["name"].as_str().unwrap();
        let typ = field["type"].as_str().unwrap();
        charge(remaining, VALUE_BYTES * 2 + name.len())?;
        let slot = vt + 4 + i * 2;
        let offset = if slot + 2 <= vt + vlen {
            u16::from_le_bytes(bytes(data, slot)?) as usize
        } else {
            0
        };
        let value = if offset == 0 {
            if typ.starts_with('[') {
                json!([])
            } else if typ == "string" {
                json!("")
            } else if schema.get(typ).is_some() {
                Value::Null
            } else {
                field["default"].clone()
            }
        } else {
            let field_at = at.checked_add(offset).ok_or(Error::LengthOverflow)?;
            if typ == "string" {
                let start = target(data, field_at)?;
                let len = u32_at(data, start)?;
                charge(remaining, len)?;
                let raw = data
                    .get(
                        start + 4
                            ..start
                                .checked_add(4)
                                .and_then(|n| n.checked_add(len))
                                .ok_or(Error::LengthOverflow)?,
                    )
                    .ok_or(Error::Truncated)?;
                json!(std::str::from_utf8(raw).map_err(|_| Error::Invalid("animation UTF-8"))?)
            } else if let Some(inner) = typ.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                let start = target(data, field_at)?;
                let n = u32_at(data, start)?;
                let w = width(inner);
                if n > data.len() / w
                    || start
                        .checked_add(4 + n * w)
                        .is_none_or(|end| end > data.len())
                {
                    return Err(Error::Truncated);
                }
                // Charge each occurrence, including offsets that alias the same table.
                charge(
                    remaining,
                    n.checked_mul(VALUE_BYTES).ok_or(Error::LengthOverflow)?,
                )?;
                let mut arr = Vec::with_capacity(n);
                for j in 0..n {
                    let p = start + 4 + j * w;
                    arr.push(if schema.get(inner).is_some() {
                        read_table(data, target(data, p)?, inner, schema, depth + 1, remaining)?
                    } else {
                        scalar(data, p, inner)?
                    });
                }
                Value::Array(arr)
            } else if schema.get(typ).is_some() {
                read_table(
                    data,
                    target(data, field_at)?,
                    typ,
                    schema,
                    depth + 1,
                    remaining,
                )?
            } else {
                scalar(data, field_at, typ)?
            }
        };
        object.insert(name.into(), value);
    }
    Ok(Value::Object(object))
}
pub fn decode(data: &[u8]) -> Result<Value> {
    if data.len() > MAX_FILE_BYTES {
        return Err(Error::LengthOverflow);
    }
    let mut remaining = MAX_DECODED_BYTES;
    read_table(
        data,
        u32_at(data, 0)?,
        "AnimClips",
        &schema(),
        0,
        &mut remaining,
    )
}
struct Writer {
    data: Vec<u8>,
    schema: Value,
}
impl Writer {
    fn align(&mut self, n: usize) {
        while self.data.len() % n != 0 {
            self.data.push(0);
        }
    }
    fn pointer(&mut self, from: usize, to: usize) -> Result<()> {
        let offset = u32::try_from(
            to.checked_sub(from)
                .ok_or(Error::Invalid("forward offset"))?,
        )
        .map_err(|_| Error::LengthOverflow)?;
        self.data[from..from + 4].copy_from_slice(&offset.to_le_bytes());
        Ok(())
    }
    fn write_scalar(&mut self, at: usize, t: &str, v: &Value) -> Result<()> {
        let signed = || -> Result<i64> {
            v.as_i64()
                .or_else(|| {
                    v.as_f64()
                        .filter(|n| {
                            n.is_finite() && *n >= i64::MIN as f64 && *n < 9223372036854775808.
                        })
                        .map(|n| n as i64)
                })
                .ok_or(Error::Invalid("animation integer"))
        };
        let unsigned = || -> Result<u64> {
            v.as_u64()
                .or_else(|| {
                    v.as_f64()
                        .filter(|n| n.is_finite() && *n >= 0. && *n < 18446744073709551616.)
                        .map(|n| n as u64)
                })
                .ok_or(Error::Invalid("animation unsigned integer"))
        };
        let b: Vec<u8> = match t {
            "bool" => vec![u8::from(v.as_bool().unwrap_or(false))],
            "byte" => i8::try_from(signed()?)
                .map_err(|_| Error::Invalid("int8"))?
                .to_le_bytes()
                .to_vec(),
            "ubyte" => u8::try_from(unsigned()?)
                .map_err(|_| Error::Invalid("uint8"))?
                .to_le_bytes()
                .to_vec(),
            "short" => i16::try_from(signed()?)
                .map_err(|_| Error::Invalid("int16"))?
                .to_le_bytes()
                .to_vec(),
            "ushort" => u16::try_from(unsigned()?)
                .map_err(|_| Error::Invalid("uint16"))?
                .to_le_bytes()
                .to_vec(),
            "long" => signed()?.to_le_bytes().to_vec(),
            "float" => {
                let value = v.as_f64().ok_or(Error::Invalid("animation float"))? as f32;
                if !value.is_finite() {
                    return Err(Error::Invalid("animation float"));
                }
                value.to_le_bytes().to_vec()
            }
            "uint" => u32::try_from(unsigned()?)
                .map_err(|_| Error::Invalid("uint32"))?
                .to_le_bytes()
                .to_vec(),
            _ => return Err(Error::Invalid("animation scalar")),
        };
        self.data[at..at + b.len()].copy_from_slice(&b);
        Ok(())
    }
    fn table(&mut self, name: &str, v: &Value, depth: usize) -> Result<usize> {
        if depth > 32 {
            return Err(Error::Invalid("animation nesting"));
        }
        let fields = self.schema[name]
            .as_array()
            .ok_or(Error::Invalid("animation table"))?
            .clone();
        let n = fields.len();
        self.align(2);
        let vt = self.data.len();
        let vlen = 4 + n * 2;
        let object_size = 8 + 8 * n;
        self.data.extend_from_slice(&(vlen as u16).to_le_bytes());
        self.data
            .extend_from_slice(&(object_size as u16).to_le_bytes());
        for i in 0..n {
            self.data
                .extend_from_slice(&((8 + i * 8) as u16).to_le_bytes());
        }
        self.align(8);
        let at = self.data.len();
        self.data.resize(at + object_size, 0);
        self.data[at..at + 4].copy_from_slice(&((at - vt) as i32).to_le_bytes());
        for (i, f) in fields.iter().enumerate() {
            let typ = f["type"].as_str().unwrap();
            let key = f["name"].as_str().unwrap();
            let value = v.get(key).unwrap_or(&f["default"]);
            let slot = at + 8 + i * 8;
            if typ == "string" {
                self.align(4);
                let start = self.data.len();
                let text = value.as_str().unwrap_or("");
                self.data.extend_from_slice(
                    &u32::try_from(text.len())
                        .map_err(|_| Error::LengthOverflow)?
                        .to_le_bytes(),
                );
                self.data.extend_from_slice(text.as_bytes());
                self.data.push(0);
                self.pointer(slot, start)?;
            } else if let Some(inner) = typ.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                let arr = value.as_array().cloned().unwrap_or_default();
                let w = width(inner);
                while (self.data.len() + 4) % w.max(4) != 0 {
                    self.data.push(0);
                }
                let start = self.data.len();
                self.data.extend_from_slice(
                    &u32::try_from(arr.len())
                        .map_err(|_| Error::LengthOverflow)?
                        .to_le_bytes(),
                );
                self.data.resize(start + 4 + w * arr.len(), 0);
                self.pointer(slot, start)?;
                for (j, value) in arr.iter().enumerate() {
                    let p = start + 4 + j * w;
                    if self.schema.get(inner).is_some() {
                        let child = self.table(inner, value, depth + 1)?;
                        self.pointer(p, child)?;
                    } else {
                        self.write_scalar(p, inner, value)?;
                    }
                }
            } else if self.schema.get(typ).is_some() {
                let child = self.table(typ, value, depth + 1)?;
                self.pointer(slot, child)?;
            } else {
                self.write_scalar(slot, typ, value)?;
            }
        }
        Ok(at)
    }
}
pub fn encode(value: &Value) -> Result<Vec<u8>> {
    let mut w = Writer {
        data: vec![0; 8],
        schema: schema(),
    };
    let root = w.table("AnimClips", value, 0)?;
    w.pointer(0, root)?;
    Ok(w.data)
}
