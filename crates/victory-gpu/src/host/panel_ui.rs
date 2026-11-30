//! Pixel layout for the runtime overlays. Coordinates use unscaled pixels.

use super::glyph;

const BACK: usize = 0;
const SURFACE: usize = 1;
const HEADER: usize = 2;
const BORDER: usize = 3;
const INK: usize = 4;
const MUTED: usize = 5;
const LILAC: usize = 6;
const MINT: usize = 7;
const AMBER: usize = 8;
const CORAL: usize = 9;

const PALETTE: [[u8; 3]; 10] = [
    [17, 17, 26],
    [24, 25, 38],
    [35, 32, 51],
    [57, 53, 72],
    [244, 241, 253],
    [161, 155, 178],
    [196, 166, 255],
    [114, 234, 200],
    [255, 196, 124],
    [255, 139, 151],
];

#[derive(Clone, Copy)]
pub(super) enum Format {
    Rgba,
    Bgra,
    Rgb10,
    ScRgb,
}

impl Format {
    fn bytes(self) -> usize {
        if matches!(self, Self::ScRgb) { 8 } else { 4 }
    }

    fn pixel(self, [r, g, b]: [u8; 3]) -> [u8; 8] {
        let mut out = [0; 8];
        match self {
            Self::Rgba => out[..4].copy_from_slice(&[r, g, b, 255]),
            Self::Bgra => out[..4].copy_from_slice(&[b, g, r, 255]),
            Self::Rgb10 => {
                let ten = |v: u8| (u32::from(v) * 1023 + 127) / 255;
                let packed = ten(r) | ten(g) << 10 | ten(b) << 20 | 3 << 30;
                out[..4].copy_from_slice(&packed.to_le_bytes());
            }
            Self::ScRgb => {
                for (i, value) in [r, g, b, 255].into_iter().enumerate() {
                    let s = f32::from(value) / 255.0;
                    let linear = if s < 0.04045 {
                        s / 12.92
                    } else {
                        ((s + 0.055) / 1.055).powf(2.4)
                    };
                    let bits = linear.to_bits();
                    // Nonzero palette entries in this range are normal f16 values.
                    let half = if bits == 0 {
                        0
                    } else {
                        ((bits - 0x38000000 + 0x1000) >> 13) as u16
                    };
                    out[i * 2..i * 2 + 2].copy_from_slice(&half.to_le_bytes());
                }
            }
        }
        out
    }
}

pub(super) struct Canvas {
    width: usize,
    height: usize,
    scale: usize,
    pitch: usize,
    bytes: usize,
    pixels: Vec<u8>,
    palette: [[u8; 8]; 10],
}

impl Canvas {
    pub(super) fn new(width: u32, height: u32, scale: u32, pitch: usize, format: Format) -> Self {
        let (width, height, scale) = (width as usize, height as usize, scale as usize);
        Self {
            width,
            height,
            scale,
            pitch,
            bytes: format.bytes(),
            pixels: vec![0; height * scale * pitch],
            palette: PALETTE.map(|rgb| format.pixel(rgb)),
        }
    }

    fn rect(&mut self, x: usize, y: usize, width: usize, height: usize, ink: usize) {
        let xmax = (x + width).min(self.width);
        let ymax = (y + height).min(self.height);
        if x >= xmax || y >= ymax {
            return;
        }
        let color = &self.palette[ink][..self.bytes];
        let start = x * self.scale * self.bytes;
        let end = xmax * self.scale * self.bytes;
        let top = y * self.scale * self.pitch;
        for px in self.pixels[top + start..top + end].chunks_exact_mut(self.bytes) {
            px.copy_from_slice(color);
        }
        for row in y * self.scale + 1..ymax * self.scale {
            self.pixels
                .copy_within(top + start..top + end, row * self.pitch + start);
        }
    }

    fn text(&mut self, x: usize, y: usize, text: &str, ink: usize, max_chars: usize) {
        for (column, byte) in text.bytes().take(max_chars).enumerate() {
            for (row, bits) in glyph(byte.to_ascii_uppercase()).into_iter().enumerate() {
                for dot in 0..5 {
                    if bits & (1 << (4 - dot)) != 0 {
                        self.rect(x + 6 * column + dot, y + row, 1, 1, ink);
                    }
                }
            }
        }
    }

    fn card(&mut self) {
        self.rect(0, 0, self.width, self.height, BORDER);
        self.rect(1, 1, self.width - 2, self.height - 2, BACK);
    }

    pub(super) fn strip(mut self, values: &[(String, String)]) -> Vec<u8> {
        self.card();
        self.rect(1, 1, 2, self.height - 2, LILAC);
        let cell = (self.width - 4) / values.len().max(1);
        for (i, (label, value)) in values.iter().enumerate() {
            let x = 4 + i * cell;
            if i > 0 {
                self.rect(x, 5, 1, self.height - 10, BORDER);
            }
            let fit = cell.saturating_sub(10) / 6;
            self.text(x + 6, 6, label, MUTED, fit);
            self.text(x + 6, 19, value, if i == 0 { MINT } else { INK }, fit);
        }
        self.pixels
    }

    pub(super) fn console(mut self, lines: &[String]) -> Vec<u8> {
        self.card();
        self.rect(1, 1, self.width - 2, 14, HEADER);
        self.rect(1, 1, 3, 14, LILAC);
        self.rect(1, 25, self.width - 2, 11, SURFACE);
        let fit = (self.width - 16) / 6;
        for (i, line) in lines.iter().enumerate() {
            let y = match i {
                0 => 5,
                1 => 17,
                2 => 27,
                18 => self.height - 23,
                19 => self.height - 11,
                n => 39 + (n - 3) * 8,
            };
            let ink = match i {
                0 | 3 | 14 => LILAC,
                1 | 19 => MUTED,
                2 => MINT,
                18 => {
                    self.rect(4, y - 3, self.width - 8, 13, HEADER);
                    MINT
                }
                _ => INK,
            };
            if i == 0 {
                self.text(self.width - 55, y, "F8 CLOSE", LILAC, 8);
            }
            if let Some((tag, message)) = line.split_once(" | ")
                && matches!(tag, "WARN" | "ERROR" | "INFO")
            {
                let accent = match tag {
                    "ERROR" => CORAL,
                    "WARN" => AMBER,
                    _ => MINT,
                };
                self.rect(7, y, 34, 7, HEADER);
                self.text(9, y, tag, accent, 5);
                self.text(47, y, message, ink, fit.saturating_sub(7));
            } else {
                self.text(8, y, line, ink, fit);
            }
        }
        self.pixels
    }

    pub(super) fn graph(mut self, samples: &std::collections::VecDeque<f64>) -> Vec<u8> {
        self.card();
        self.rect(1, 1, self.width - 2, 17, HEADER);
        self.text(8, 6, "FRAME TIME", INK, 12);
        self.text(self.width - 67, 6, "60 SAMPLES", MUTED, 10);
        let low = 34.0;
        let top = 29;
        let bottom = self.height - 22;
        let left = 8;
        let right = self.width - 9;
        let max = (samples.iter().copied().fold(low, f64::max) / 10.0).ceil() * 10.0;
        let to_y = |ms: f64| bottom - ((ms / max).clamp(0.0, 1.0) * (bottom - top) as f64) as usize;
        for row in 0..=4 {
            self.rect(
                left,
                top + row * (bottom - top) / 4,
                right - left + 1,
                1,
                BORDER,
            );
        }
        for x in (left..=right).step_by(6) {
            self.rect(x, to_y(33.3), 2, 1, AMBER);
        }
        self.text(8, 20, &format!("{max:.0} MS"), MUTED, 10);
        self.text(8, self.height - 12, "AVG FRAME", MINT, 9);
        self.text(76, self.height - 12, "33 MS TARGET", AMBER, 12);
        if let Some(&current) = samples.back() {
            let value = format!("{current:.1}");
            self.text(
                right.saturating_sub(value.len() * 6),
                self.height - 12,
                &value,
                INK,
                8,
            );
        }
        let mut previous: Option<(usize, usize)> = None;
        for (i, &ms) in samples.iter().enumerate() {
            let slot = 60usize.saturating_sub(samples.len()) + i;
            let x = left + slot * (right - left) / 59;
            let y = to_y(ms);
            if let Some((px, py)) = previous {
                for dx in 0..=x - px {
                    let target = py as isize
                        + (y as isize - py as isize) * dx as isize / (x - px).max(1) as isize;
                    let from = if dx == 0 {
                        py as isize
                    } else {
                        py as isize
                            + (y as isize - py as isize) * (dx - 1) as isize
                                / (x - px).max(1) as isize
                    };
                    self.rect(
                        px + dx,
                        from.min(target) as usize,
                        1,
                        from.abs_diff(target) + 1,
                        MINT,
                    );
                }
            } else {
                self.rect(x, y, 1, 1, MINT);
            }
            previous = Some((x, y));
        }
        self.pixels
    }
}
