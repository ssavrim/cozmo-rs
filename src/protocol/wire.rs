use crate::{Error, Result};

/// Bounds-checked, little-endian wire reader.
pub struct Reader<'a> {
    data: &'a [u8],
    position: usize,
}
impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }
    pub fn remaining(&self) -> usize {
        self.data.len() - self.position
    }
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.position.checked_add(n).ok_or(Error::LengthOverflow)?;
        let data = self.data.get(self.position..end).ok_or(Error::Truncated)?;
        self.position = end;
        Ok(data)
    }
}

/// Binary payload codec. `from_bytes` requires an exact payload length.
pub trait Wire: Sized {
    fn write(&self, out: &mut Vec<u8>) -> Result<()>;
    fn read(reader: &mut Reader<'_>) -> Result<Self>;
    fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        self.write(&mut out)?;
        Ok(out)
    }
    fn from_bytes(data: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(data);
        let value = Self::read(&mut reader)?;
        if reader.remaining() != 0 {
            return Err(Error::Invalid("trailing payload bytes"));
        }
        Ok(value)
    }
}

macro_rules! number {
    ($($t:ty),*) => {$ (
        impl Wire for $t {
            fn write(&self, out: &mut Vec<u8>) -> Result<()> {
                out.extend_from_slice(&self.to_le_bytes()); Ok(())
            }
            fn read(reader: &mut Reader<'_>) -> Result<Self> {
                let mut bytes = [0; std::mem::size_of::<Self>()];
                bytes.copy_from_slice(reader.take(std::mem::size_of::<Self>())?);
                Ok(Self::from_le_bytes(bytes))
            }
        }
    )*};
}
number!(u8, i8, u16, i16, u32, i32, f32, f64);
impl Wire for bool {
    fn write(&self, out: &mut Vec<u8>) -> Result<()> {
        u8::from(*self).write(out)
    }
    fn read(reader: &mut Reader<'_>) -> Result<Self> {
        Ok(u8::read(reader)? != 0)
    }
}
impl<T: Wire, const N: usize> Wire for [T; N] {
    fn write(&self, out: &mut Vec<u8>) -> Result<()> {
        for value in self {
            value.write(out)?;
        }
        Ok(())
    }
    fn read(reader: &mut Reader<'_>) -> Result<Self> {
        let mut values = Vec::new();
        for _ in 0..N {
            values.push(T::read(reader)?);
        }
        values
            .try_into()
            .map_err(|_| Error::Invalid("fixed array length"))
    }
}

pub(crate) fn write_len(n: usize, width: usize, out: &mut Vec<u8>) -> Result<()> {
    match width {
        1 => u8::try_from(n)
            .map_err(|_| Error::LengthOverflow)?
            .write(out),
        2 => u16::try_from(n)
            .map_err(|_| Error::LengthOverflow)?
            .write(out),
        _ => Err(Error::Invalid("length prefix width")),
    }
}
pub(crate) fn read_len(reader: &mut Reader<'_>, width: usize) -> Result<usize> {
    match width {
        1 => Ok(u8::read(reader)? as usize),
        2 => Ok(u16::read(reader)? as usize),
        _ => Err(Error::Invalid("length prefix width")),
    }
}
pub(crate) fn write_vec<T: Wire>(items: &[T], width: usize, out: &mut Vec<u8>) -> Result<()> {
    write_len(items.len(), width, out)?;
    for value in items {
        value.write(out)?;
    }
    Ok(())
}
pub(crate) fn read_vec<T: Wire>(reader: &mut Reader<'_>, width: usize) -> Result<Vec<T>> {
    let n = read_len(reader, width)?;
    // All declared variable array elements occupy at least one byte.
    if n > reader.remaining() {
        return Err(Error::Truncated);
    }
    (0..n).map(|_| T::read(reader)).collect()
}
pub(crate) fn write_string(s: &str, width: usize, out: &mut Vec<u8>) -> Result<()> {
    write_len(s.len(), width, out)?;
    out.extend_from_slice(s.as_bytes());
    Ok(())
}
pub(crate) fn read_string(reader: &mut Reader<'_>, width: usize) -> Result<String> {
    let n = read_len(reader, width)?;
    String::from_utf8(reader.take(n)?.to_vec()).map_err(|_| Error::Invalid("UTF-8 string"))
}
