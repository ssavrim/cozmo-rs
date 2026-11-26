//! Optional native framebuffer viewer (`desktop` feature).
use crate::{Error, Result};
#[cfg(feature = "desktop")]
pub struct Window {
    window: minifb::Window,
    width: usize,
    height: usize,
    buffer: Vec<u32>,
}
#[cfg(feature = "desktop")]
impl Window {
    pub fn new(title: &str, width: usize, height: usize) -> Result<Self> {
        if width == 0 || height == 0 {
            return Err(Error::Invalid("window dimensions"));
        }
        let window = minifb::Window::new(
            title,
            width,
            height,
            minifb::WindowOptions {
                resize: true,
                scale: minifb::Scale::X2,
                ..Default::default()
            },
        )
        .map_err(|e| Error::Detail(e.to_string()))?;
        Ok(Self {
            window,
            width,
            height,
            buffer: vec![0; width * height],
        })
    }
    pub fn is_open(&self) -> bool {
        self.window.is_open() && !self.window.is_key_down(minifb::Key::Escape)
    }
    pub fn display_rgb(&mut self, image: &image::RgbImage) -> Result<()> {
        let im = image::imageops::resize(
            image,
            self.width as u32,
            self.height as u32,
            image::imageops::FilterType::Nearest,
        );
        for (dst, p) in self.buffer.iter_mut().zip(im.pixels()) {
            *dst = ((p[0] as u32) << 16) | ((p[1] as u32) << 8) | p[2] as u32;
        }
        self.window
            .update_with_buffer(&self.buffer, self.width, self.height)
            .map_err(|e| Error::Detail(e.to_string()))
    }
}
#[cfg(not(feature = "desktop"))]
pub fn desktop_available() -> Result<()> {
    Err(Error::Invalid("desktop viewer requires --features desktop"))
}
