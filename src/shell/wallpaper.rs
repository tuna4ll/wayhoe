//! Wallpaper: a user image or an original generated "flowing waves" gradient,
//! plus a blurred copy that glass surfaces sample from.

pub struct Wallpaper {
    pub w: u32,
    pub h: u32,
    /// premultiplied RGBA (opaque, so straight == premultiplied)
    pub rgba: Vec<u8>,
    /// blurred copy at 1/BLUR_DIV resolution
    pub blur_w: u32,
    pub blur_h: u32,
    pub blur: Vec<u8>,
}

pub const BLUR_DIV: u32 = 4;

fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn hex(v: u32) -> [f32; 3] {
    [
        ((v >> 16) & 255) as f32 / 255.0,
        ((v >> 8) & 255) as f32 / 255.0,
        (v & 255) as f32 / 255.0,
    ]
}

/// Generated wallpaper: sky gradient with several soft, overlapping wave bands.
fn generate(w: u32, h: u32, dark: bool) -> Vec<u8> {
    let (top, bottom, bands): ([f32; 3], [f32; 3], [(u32, f32, f32, f32, f32); 5]) = if dark {
        (
            hex(0x050c24),
            hex(0x0b2a5c),
            [
                // color, base height, amplitude, frequency, phase
                (0x123b8a, 0.42, 0.10, 1.3, 0.2),
                (0x1b5fc2, 0.55, 0.08, 1.7, 1.9),
                (0x2c86e0, 0.66, 0.07, 1.1, 3.1),
                (0x4aa8f0, 0.78, 0.06, 2.0, 4.4),
                (0x0e2f6e, 0.90, 0.05, 1.5, 0.9),
            ],
        )
    } else {
        (
            hex(0x9fd3ff),
            hex(0x2a73d9),
            [
                (0xd6eeff, 0.40, 0.10, 1.3, 0.2),
                (0x7cc3ff, 0.53, 0.08, 1.7, 1.9),
                (0x3f97f2, 0.65, 0.07, 1.1, 3.1),
                (0x1f6fe0, 0.77, 0.06, 2.0, 4.4),
                (0x1553b8, 0.89, 0.05, 1.5, 0.9),
            ],
        )
    };
    let mut out = vec![0u8; (w * h * 4) as usize];
    let aspect = w as f32 / h as f32;
    // every row is independent: spread them over the cores
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(16);
    let rows_per = (h as usize).div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (chunk_i, chunk) in out.chunks_mut(rows_per * w as usize * 4).enumerate() {
            let bands = &bands;
            s.spawn(move || {
                for (r, row) in chunk.chunks_mut(w as usize * 4).enumerate() {
                    let y = (chunk_i * rows_per + r) as u32;
                    let v = y as f32 / h as f32;
                    for x in 0..w {
                        let u = x as f32 / w as f32 * aspect;
                        let mut c = mix(top, bottom, smooth(0.0, 1.0, v));
                        for (i, (col, base, amp, freq, phase)) in bands.iter().enumerate() {
                            let wave = base + amp * (u * freq * 2.2 + phase).sin() + amp * 0.45 * (u * freq * 4.7 + phase * 1.7).sin();
                            // soft edge of the band, with a highlight just above it
                            let edge = smooth(wave - 0.035, wave + 0.035, v);
                            let tint = mix(hex(*col), c, (v - wave).clamp(0.0, 0.5) * 0.9);
                            c = mix(c, tint, edge * 0.85);
                            let glow = (-(v - wave).powi(2) / 0.0009).exp() * 0.18 * (1.0 - i as f32 * 0.12);
                            c = mix(c, [1.0, 1.0, 1.0], glow);
                        }
                        // gentle vignette
                        let dx = x as f32 / w as f32 - 0.5;
                        let vig = 1.0 - (dx * dx + (v - 0.5).powi(2)) * if dark { 0.5 } else { 0.25 };
                        let i = (x * 4) as usize;
                        row[i] = (c[0] * vig * 255.0).clamp(0.0, 255.0) as u8;
                        row[i + 1] = (c[1] * vig * 255.0).clamp(0.0, 255.0) as u8;
                        row[i + 2] = (c[2] * vig * 255.0).clamp(0.0, 255.0) as u8;
                        row[i + 3] = 255;
                    }
                }
            });
        }
    });
    out
}

fn load_image(path: &str, w: u32, h: u32) -> Option<Vec<u8>> {
    let path = path.replacen('~', &std::env::var("HOME").unwrap_or_default(), 1);
    let img = image::open(&path)
        .map_err(|e| tracing::warn!("wallpaper {path}: {e}"))
        .ok()?;
    // cover-fit: scale to fill, crop the center
    let img = img
        .resize_to_fill(w, h, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    Some(
        img.into_raw()
            .as_chunks::<4>().0.iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
    )
}

/// Three box blurs ≈ gaussian.
fn box_blur(src: &[u8], w: u32, h: u32, radius: i32) -> Vec<u8> {
    let (w, h) = (w as i32, h as i32);
    let mut a = src.to_vec();
    let mut b = vec![0u8; a.len()];
    for _ in 0..3 {
        for pass in 0..2 {
            let (lines, len) = if pass == 0 { (h, w) } else { (w, h) };
            for l in 0..lines {
                let idx = |i: i32| -> usize {
                    let i = i.clamp(0, len - 1);
                    (if pass == 0 { l * w + i } else { i * w + l } * 4) as usize
                };
                let mut acc = [0i32; 4];
                for i in -radius..=radius {
                    let p = idx(i);
                    for c in 0..4 {
                        acc[c] += a[p + c] as i32;
                    }
                }
                let n = 2 * radius + 1;
                for i in 0..len {
                    let o = idx(i);
                    for c in 0..4 {
                        b[o + c] = (acc[c] / n) as u8;
                    }
                    let (add, sub) = (idx(i + radius + 1), idx(i - radius));
                    for c in 0..4 {
                        acc[c] += a[add + c] as i32 - a[sub + c] as i32;
                    }
                }
            }
            std::mem::swap(&mut a, &mut b);
        }
    }
    a
}

impl Wallpaper {
    pub fn new(path: &str, w: u32, h: u32, dark: bool) -> Self {
        let rgba = (!path.is_empty())
            .then(|| load_image(path, w, h))
            .flatten()
            .unwrap_or_else(|| generate(w, h, dark));
        let (bw, bh) = ((w / BLUR_DIV).max(1), (h / BLUR_DIV).max(1));
        let small = image::imageops::resize(
            &image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(w, h, &rgba[..]).unwrap(),
            bw,
            bh,
            image::imageops::FilterType::Triangle,
        );
        let blur = box_blur(small.as_raw(), bw, bh, 9);
        Wallpaper {
            w,
            h,
            rgba,
            blur_w: bw,
            blur_h: bh,
            blur,
        }
    }

    /// Average luminance of a region (0..1), used to pick menu bar text color.
    pub fn luminance(&self, x: u32, y: u32, w: u32, h: u32) -> f32 {
        let (mut sum, mut n) = (0.0, 0.0);
        let d = BLUR_DIV;
        for yy in (y / d)..((y + h) / d).min(self.blur_h) {
            for xx in (x / d)..((x + w) / d).min(self.blur_w) {
                let i = ((yy * self.blur_w + xx) * 4) as usize;
                sum += 0.2126 * self.blur[i] as f32
                    + 0.7152 * self.blur[i + 1] as f32
                    + 0.0722 * self.blur[i + 2] as f32;
                n += 255.0;
            }
        }
        if n == 0.0 {
            0.5
        } else {
            sum / n
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn blur_keeps_flat_color() {
        let src = vec![100u8; 8 * 8 * 4];
        assert!(super::box_blur(&src, 8, 8, 2).iter().all(|&v| v == 100));
    }
    #[test]
    fn generated_is_opaque() {
        let w = super::Wallpaper::new("", 64, 36, false);
        assert!(w.rgba.chunks(4).all(|p| p[3] == 255));
        assert_eq!(w.blur.len(), (w.blur_w * w.blur_h * 4) as usize);
    }
}
