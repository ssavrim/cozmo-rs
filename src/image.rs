//! Cozmo's 128×32 monochrome screen codec. Pixels are row-major, with values 0/1.
use crate::{Error, Result};
pub const WIDTH: usize = 128;
pub const HEIGHT: usize = 32;
pub const PIXELS: usize = WIDTH * HEIGHT;

pub fn encode(pixels: &[u8; PIXELS]) -> Result<Vec<u8>> {
    if pixels.iter().any(|v| *v > 1) {
        return Err(Error::Invalid("binary screen pixel"));
    }
    let mut encoder = Encoder {
        out: vec![],
        last_col: vec![],
        cur_col: vec![],
        skip_cols: 0,
        repeat_cols: 0,
        x: 0,
        y: 0,
    };
    while encoder.x < WIDTH && encoder.y < HEIGHT {
        let color = pixels[encoder.y * WIDTH + encoder.x];
        encoder.y += 1;
        let mut count = 0;
        if encoder.y < HEIGHT {
            while pixels[encoder.y * WIDTH + encoder.x] == color {
                count += 1;
                encoder.y += 1;
                if encoder.y == HEIGHT {
                    encoder.x += 1;
                    encoder.y = 0;
                    break;
                }
            }
        } else {
            encoder.x += 1;
            encoder.y = 0;
        }
        let command = if color != 0 {
            Some(if count <= 15 {
                0x81 + (count << 2)
            } else {
                0xc1 + ((count - 16) << 2)
            })
        } else if count <= 15 {
            Some(0x80 + (count << 2))
        } else if count < 31 {
            Some(0xc0 + ((count - 16) << 2))
        } else {
            encoder.skip_cols += 1;
            None
        };
        if let Some(mut command) = command {
            if encoder.y == 0 {
                encoder.skips();
                if command & 0xc3 == 0x81 || command & 0xc3 == 0xc1 {
                    command += 1;
                }
            }
            encoder.cur_col.push(command);
        }
        if encoder.y == 0 {
            if encoder.skip_cols == 0 {
                if encoder.cur_col == encoder.last_col {
                    encoder.repeat_cols += 1;
                } else {
                    encoder.repeats();
                    encoder.out.extend_from_slice(&encoder.cur_col);
                    encoder.last_col = encoder.cur_col.clone();
                }
            } else {
                encoder.repeats();
            }
            encoder.cur_col.clear();
        }
    }
    encoder.skips();
    encoder.repeats();
    Ok(encoder.out)
}
struct Encoder {
    out: Vec<u8>,
    last_col: Vec<u8>,
    cur_col: Vec<u8>,
    skip_cols: usize,
    repeat_cols: usize,
    x: usize,
    y: usize,
}
impl Encoder {
    fn remove_trailing_skip(&mut self) {
        if self
            .out
            .last()
            .is_some_and(|b| b & 0xc3 == 0x80 || b & 0xc3 == 0xc0)
        {
            self.out.pop();
        }
    }
    fn skips(&mut self) {
        if self.skip_cols > 0 {
            self.repeat_cols = 0;
            self.last_col.clear();
            self.remove_trailing_skip();
        }
        while self.skip_cols >= 64 {
            self.out.push(63);
            self.skip_cols -= 64;
        }
        if self.skip_cols > 0 {
            self.out.push((self.skip_cols - 1) as u8);
            self.skip_cols = 0;
        }
    }
    fn repeats(&mut self) {
        if self.repeat_cols > 0 {
            self.remove_trailing_skip();
        }
        while self.repeat_cols >= 64 {
            self.out.push(0x7f);
            self.repeat_cols -= 64;
        }
        if self.repeat_cols > 0 {
            self.out.push(0x40 + (self.repeat_cols - 1) as u8);
            self.repeat_cols = 0;
        }
    }
}

pub fn decode(data: &[u8]) -> Result<[u8; PIXELS]> {
    let mut pixels = [0; PIXELS];
    let (mut x, mut y) = (0usize, 0usize);
    let (mut last_draw, mut repeat_shift) = (false, false);
    for byte in data {
        let command = byte >> 6;
        let bits = (byte & 63) as usize;
        match command {
            0 => {
                if last_draw {
                    x += 1;
                }
                // PyCozmo can emit a final skip past the right edge. No pixels are written.
                x = (x + bits + 1).min(WIDTH);
                y = 0;
                last_draw = false;
                repeat_shift = false;
            }
            1 => {
                if !repeat_shift {
                    x += 1;
                }
                for _ in 0..bits + 1 {
                    if x == 0 || x >= WIDTH {
                        return Err(Error::Invalid("screen repeat column"));
                    }
                    for row in 0..HEIGHT {
                        pixels[row * WIDTH + x] = pixels[row * WIDTH + x - 1];
                    }
                    x += 1;
                }
                y = 0;
                last_draw = false;
                repeat_shift = true;
            }
            2 | 3 => {
                let draw = bits & 3 != 0;
                let count = (bits >> 2) + 1 + if command == 3 { 16 } else { 0 };
                if x >= WIDTH || y + count > HEIGHT {
                    return Err(Error::Invalid("screen pixel run"));
                }
                if draw {
                    for row in y..y + count {
                        pixels[row * WIDTH + x] = 1;
                    }
                }
                y += count;
                if y >= HEIGHT {
                    repeat_shift = true;
                    x += 1;
                    y -= HEIGHT;
                } else {
                    repeat_shift = false;
                }
                last_draw = command == 2;
            }
            _ => unreachable!(),
        }
        if x > WIDTH {
            return Err(Error::Invalid("screen column"));
        }
    }
    Ok(pixels)
}
