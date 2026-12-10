//! Camera chunk assembly, minimized-JPEG restoration and RGB decoding.
use crate::{
    Error, Result,
    protocol::{ImageChunk, ImageEncoding, ImageResolution},
};
use image::{DynamicImage, GrayImage, ImageFormat, ImageReader, RgbImage, imageops::FilterType};
mod tables {
    include!("camera_tables.rs");
}
/// Time to wait after the camera starts: the robot first sends distorted images.
pub const SETTLE_TIME: std::time::Duration = std::time::Duration::from_secs(2);
pub fn resolution(value: ImageResolution) -> Result<(u32, u32)> {
    [
        (16, 16),
        (40, 30),
        (80, 60),
        (160, 120),
        (320, 240),
        (400, 296),
        (640, 480),
        (800, 600),
        (1024, 768),
        (1280, 960),
        (1600, 1200),
        (2048, 1536),
        (3200, 2400),
    ]
    .get(value.0 as usize)
    .copied()
    .ok_or(Error::Invalid("camera resolution"))
}
pub fn minimized_to_jpeg(data: &[u8], width: u32, height: u32, color: bool) -> Result<Vec<u8>> {
    if data.is_empty() || width == 0 || height == 0 || width > 65535 || height > 65535 {
        return Err(Error::Invalid("minimized JPEG"));
    }
    let mut out = if color { tables::COLOR } else { tables::GRAY }.to_vec();
    out[0x5e..0x60].copy_from_slice(&(height as u16).to_be_bytes());
    out[0x60..0x62].copy_from_slice(&(width as u16).to_be_bytes());
    let end = data
        .iter()
        .rposition(|v| *v != 255)
        .map(|i| i + 1)
        .unwrap_or(1);
    for byte in data.get(1..end).ok_or(Error::Truncated)? {
        out.push(*byte);
        if *byte == 255 {
            out.push(0);
        }
    }
    out.extend_from_slice(&[255, 217]);
    Ok(out)
}
/// Decode a JPEG no larger than the announced image, checked on its header before any pixel is decoded.
fn decode_jpeg(data: &[u8], width: u32, height: u32) -> Result<RgbImage> {
    let reader = || ImageReader::with_format(std::io::Cursor::new(data), ImageFormat::Jpeg);
    let (w, h) = reader().into_dimensions()?;
    if w > width || h > height {
        return Err(Error::Invalid("camera dimensions"));
    }
    Ok(reader().decode()?.to_rgb8())
}
#[derive(Debug, Clone)]
pub struct CameraFrame {
    pub timestamp: u32,
    pub image_id: u32,
    pub image: RgbImage,
}
#[derive(Debug, Default)]
pub struct Assembler {
    current: Option<ImageChunk>,
    last_chunk: u8,
    data: Vec<u8>,
}
impl Assembler {
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    pub fn push(&mut self, chunk: ImageChunk) -> Result<Option<CameraFrame>> {
        // The robot gives the chunk count in the last chunk of an image only; the others have 0.
        if chunk.image_chunk_count != 0 && chunk.chunk_id >= chunk.image_chunk_count {
            self.reset();
            return Err(Error::Invalid("camera chunk count"));
        }
        if chunk.chunk_id == 0 {
            self.reset();
            self.current = Some(chunk.clone());
        }
        let Some(first) = &self.current else {
            return Ok(None);
        };
        let expected = if self.data.is_empty() {
            0
        } else {
            self.last_chunk as u16 + 1
        };
        if chunk.chunk_id as u16 != expected
            || chunk.image_id != first.image_id
            || chunk.image_encoding != first.image_encoding
            || chunk.image_resolution != first.image_resolution
        {
            self.reset();
            return Ok(None);
        }
        let (width, height) = resolution(first.image_resolution)?;
        if self.data.len() + chunk.data.len() > width as usize * height as usize * 3 + 4096 {
            self.reset();
            return Err(Error::LengthOverflow);
        }
        self.data.extend_from_slice(&chunk.data);
        self.last_chunk = chunk.chunk_id;
        if u16::from(chunk.chunk_id) + 1 != u16::from(chunk.image_chunk_count) {
            return Ok(None);
        }
        let first = self.current.take().unwrap();
        let bytes = std::mem::take(&mut self.data);
        self.last_chunk = 0;
        let color = bytes.first().copied().unwrap_or(0) != 0;
        let image = match first.image_encoding {
            ImageEncoding::RAW_GRAY => DynamicImage::ImageLuma8(
                GrayImage::from_raw(width, height, bytes)
                    .ok_or(Error::Invalid("raw gray image"))?,
            )
            .to_rgb8(),
            ImageEncoding::RAW_RGB => {
                RgbImage::from_raw(width, height, bytes).ok_or(Error::Invalid("raw RGB image"))?
            }
            ImageEncoding::JPEG_MINIMIZED_GRAY | ImageEncoding::JPEG_MINIMIZED_COLOR => {
                let color = color || first.image_encoding == ImageEncoding::JPEG_MINIMIZED_COLOR;
                let jpg = minimized_to_jpeg(
                    &bytes,
                    if color { width / 2 } else { width },
                    height,
                    color,
                )?;
                let decoded = decode_jpeg(&jpg, width, height)?;
                if color {
                    image::imageops::resize(&decoded, width, height, FilterType::CatmullRom)
                } else {
                    decoded
                }
            }
            ImageEncoding::JPEG_GRAY
            | ImageEncoding::JPEG_COLOR
            | ImageEncoding::JPEG_COLOR_HALF_WIDTH => {
                let decoded = decode_jpeg(&bytes, width, height)?;
                if first.image_encoding == ImageEncoding::JPEG_COLOR_HALF_WIDTH {
                    image::imageops::resize(&decoded, width, height, FilterType::CatmullRom)
                } else {
                    decoded
                }
            }
            _ => return Err(Error::Invalid("unsupported camera encoding")),
        };
        if image.width() != width || image.height() != height {
            return Err(Error::Invalid("camera dimensions"));
        }
        Ok(Some(CameraFrame {
            timestamp: first.frame_timestamp,
            image_id: first.image_id,
            image,
        }))
    }
}
#[derive(Debug, Clone)]
pub struct CameraConfig {
    pub focal_length: [f64; 2],
    pub center: [f64; 2],
    pub fov_deg: [f64; 2],
    pub exposure_ms: [u16; 2],
    pub gain: [f64; 2],
}
impl CameraConfig {
    pub fn matrix(&self) -> [[f64; 3]; 3] {
        [
            [self.focal_length[0], 0., self.center[0]],
            [0., self.focal_length[1], self.center[1]],
            [0., 0., 1.],
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_jpeg_larger_than_announced_is_rejected_from_its_header() {
        let mut jpeg = std::io::Cursor::new(Vec::new());
        GrayImage::new(64, 48)
            .write_to(&mut jpeg, ImageFormat::Jpeg)
            .unwrap();
        let jpeg = jpeg.into_inner();
        assert!(decode_jpeg(&jpeg, 64, 48).is_ok());
        assert!(matches!(
            decode_jpeg(&jpeg, 40, 30),
            Err(Error::Invalid("camera dimensions"))
        ));
    }
}
