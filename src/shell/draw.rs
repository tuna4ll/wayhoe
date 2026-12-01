//! CPU drawing helpers: shapes via tiny-skia, text via ab_glyph (glyphs are
//! outlined on demand and cached, fonts stay as their file bytes).
pub use resvg::tiny_skia;
use tiny_skia::{Color, FillRule, Paint, Path, PathBuilder, Pixmap, Stroke, Transform};

thread_local! {
    /// device pixels per logical pixel for the pixmap being drawn (HiDPI)
    static DRAW_SCALE: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
}

pub fn draw_scale() -> f32 {
    DRAW_SCALE.with(|c| c.get())
}

/// Runs `f` with drawing helpers scaled by `s` (they keep taking logical coords).
pub fn with_draw_scale<T>(s: f32, f: impl FnOnce() -> T) -> T {
    let old = DRAW_SCALE.with(|c| c.replace(s));
    let r = f();
    DRAW_SCALE.with(|c| c.set(old));
    r
}

/// Logical -> device transform for paths.
pub fn xf() -> Transform {
    let s = draw_scale();
    Transform::from_scale(s, s)
}

/// Logical size of a pixmap being drawn.
pub fn logical_size(p: &Pixmap) -> (f32, f32) {
    let s = draw_scale();
    (p.width() as f32 / s, p.height() as f32 / s)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba(pub f32, pub f32, pub f32, pub f32);

impl Rgba {
    pub const fn hex(v: u32, a: f32) -> Self {
        Rgba(
            ((v >> 16) & 0xff) as f32 / 255.0,
            ((v >> 8) & 0xff) as f32 / 255.0,
            (v & 0xff) as f32 / 255.0,
            a,
        )
    }
    pub fn alpha(self, a: f32) -> Self {
        Rgba(self.0, self.1, self.2, self.3 * a)
    }
    pub fn color(self) -> Color {
        Color::from_rgba(self.0, self.1, self.2, self.3.clamp(0.0, 1.0))
            .unwrap_or(Color::TRANSPARENT)
    }
    pub fn paint(self) -> Paint<'static> {
        let mut p = Paint::default();
        p.set_color(self.color());
        p.anti_alias = true;
        p
    }
    pub fn arr(self) -> [f32; 4] {
        [self.0, self.1, self.2, self.3]
    }
}

pub fn rrect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    // 0.5523 = cubic approximation of a quarter circle
    let k = r * 0.5523;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

pub fn fill_rrect(p: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba) {
    if let Some(path) = rrect(x, y, w, h, r) {
        p.fill_path(
            &path,
            &c.paint(),
            FillRule::Winding,
            xf(),
            None,
        );
    }
}

pub fn stroke_rrect(p: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, width: f32, c: Rgba) {
    if let Some(path) = rrect(x, y, w, h, r) {
        let s = Stroke {
            width,
            ..Default::default()
        };
        p.stroke_path(&path, &c.paint(), &s, xf(), None);
    }
}

/// Wired network glyph, `s` wide around (cx, cy): one box linked to two.
pub fn network_glyph(p: &mut Pixmap, cx: f32, cy: f32, s: f32, c: Rgba) {
    let b = s * 0.34;
    let w = (s * 0.11).max(1.2);
    line(p, cx, cy - s * 0.25, cx, cy, w, c);
    line(p, cx - s * 0.33, cy, cx + s * 0.33, cy, w, c);
    for x in [cx - s * 0.33, cx + s * 0.33] {
        line(p, x, cy, x, cy + s * 0.2, w, c);
        fill_rrect(p, x - b / 2.0, cy + s * 0.5 - b, b, b, b * 0.25, c);
    }
    fill_rrect(p, cx - b / 2.0, cy - s * 0.5, b, b, b * 0.25, c);
}

pub fn fill_circle(p: &mut Pixmap, cx: f32, cy: f32, r: f32, c: Rgba) {
    if let Some(path) = PathBuilder::from_circle(cx, cy, r) {
        p.fill_path(
            &path,
            &c.paint(),
            FillRule::Winding,
            xf(),
            None,
        );
    }
}

pub fn stroke_path(p: &mut Pixmap, path: &Path, width: f32, c: Rgba) {
    let s = Stroke {
        width,
        line_cap: tiny_skia::LineCap::Round,
        line_join: tiny_skia::LineJoin::Round,
        ..Default::default()
    };
    p.stroke_path(path, &c.paint(), &s, xf(), None);
}

pub fn line(p: &mut Pixmap, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, c: Rgba) {
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y1);
    if let Some(path) = pb.finish() {
        stroke_path(p, &path, width, c);
    }
}

/// Draws `src` onto `dst` at (x, y) scaled to w×h.
pub fn blit(dst: &mut Pixmap, src: &Pixmap, x: f32, y: f32, w: f32, h: f32, opacity: f32) {
    let sx = w / src.width() as f32;
    let sy = h / src.height() as f32;
    let paint = tiny_skia::PixmapPaint {
        opacity,
        quality: tiny_skia::FilterQuality::Bicubic,
        ..Default::default()
    };
    dst.draw_pixmap(
        0,
        0,
        src.as_ref(),
        &paint,
        {
            let d = draw_scale();
            Transform::from_row(sx * d, 0.0, 0.0, sy * d, x * d, y * d)
        },
        None,
    );
}

// ---------------------------------------------------------------- text

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Weight {
    Regular,
    Medium,
    Semibold,
    Bold,
}

pub struct Fonts {
    fonts: [ab_glyph::FontVec; 4],
    /// rasterized glyphs by (weight, glyph id, size in 1/4 px)
    cache: std::cell::RefCell<std::collections::HashMap<(u8, u16, u32), std::rc::Rc<GlyphBitmap>>>,
}

struct GlyphBitmap {
    left: i32,
    top: i32,
    w: usize,
    h: usize,
    cov: Vec<u8>,
}

const GLYPH_CACHE_MAX: usize = 2048;

fn fc_match(pattern: &str) -> Option<(String, u32)> {
    let out = std::process::Command::new("fc-match")
        .args(["-f", "%{file}|%{index}|%{family}", pattern])
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout).to_string();
    let mut it = s.splitn(3, '|');
    let file = it.next()?.to_string();
    let index = it.next()?.parse().unwrap_or(0);
    let family = it.next().unwrap_or("");
    let wanted = pattern.split(':').next().unwrap_or("");
    // fc-match always answers; only accept the family we asked for (or anything for the last resort)
    (wanted == "sans-serif" || family.to_lowercase().contains(&wanted.to_lowercase()))
        .then_some((file, index))
}

fn load_font(weight: &str) -> ab_glyph::FontVec {
    // SF Pro is used only if the user installed it; Inter is the open fallback.
    for family in ["SF Pro Text", "SF Pro Display", "Inter", "sans-serif"] {
        if let Some((file, index)) = fc_match(&format!("{family}:{weight}")) {
            if let Ok(bytes) = std::fs::read(&file) {
                if let Ok(font) = ab_glyph::FontVec::try_from_vec_and_index(bytes, index) {
                    tracing::info!("font {weight}: {file}");
                    return font;
                }
            }
        }
    }
    panic!("no usable font found (install Inter or any sans-serif font)");
}

impl Fonts {
    pub fn load() -> Self {
        let weights = ["weight=regular", "weight=medium", "weight=semibold", "weight=bold"];
        let fonts: Vec<_> = std::thread::scope(|s| {
            let hs: Vec<_> = weights.iter().map(|w| s.spawn(move || load_font(w))).collect();
            hs.into_iter().map(|h| h.join().expect("font loader panicked")).collect()
        });
        Fonts {
            fonts: fonts.try_into().expect("four font weights"),
            cache: Default::default(),
        }
    }

    fn font(&self, w: Weight) -> &ab_glyph::FontVec {
        &self.fonts[w as usize]
    }

    pub fn width(&self, text: &str, size: f32, w: Weight) -> f32 {
        use ab_glyph::{Font, ScaleFont};
        let font = self.font(w).as_scaled(ab_glyph::PxScale::from(size));
        let mut x = 0.0;
        let mut prev = None;
        for ch in text.chars() {
            let id = font.glyph_id(ch);
            if let Some(p) = prev {
                x += font.kern(p, id);
            }
            x += font.h_advance(id);
            prev = Some(id);
        }
        x
    }

    /// Coverage bitmap of one glyph, from the cache when possible.
    fn glyph(&self, w: Weight, id: ab_glyph::GlyphId, size: f32) -> Option<std::rc::Rc<GlyphBitmap>> {
        use ab_glyph::Font;
        let key = (w as u8, id.0, (size * 4.0).round() as u32);
        if let Some(g) = self.cache.borrow().get(&key) {
            return Some(g.clone());
        }
        let outlined = self.font(w).outline_glyph(id.with_scale_and_position(size, ab_glyph::point(0.0, 0.0)))?;
        let b = outlined.px_bounds();
        let (gw, gh) = (b.width() as usize, b.height() as usize);
        let mut cov = vec![0u8; gw * gh];
        outlined.draw(|x, y, c| {
            if let Some(v) = cov.get_mut(y as usize * gw + x as usize) {
                *v = (c.clamp(0.0, 1.0) * 255.0) as u8;
            }
        });
        let g = std::rc::Rc::new(GlyphBitmap { left: b.min.x as i32, top: b.min.y as i32, w: gw, h: gh, cov });
        let mut cache = self.cache.borrow_mut();
        if cache.len() >= GLYPH_CACHE_MAX {
            cache.clear();
        }
        cache.insert(key, g.clone());
        Some(g)
    }

    /// Drops cached glyph bitmaps (memory pressure).
    pub fn trim(&self) {
        self.cache.borrow_mut().clear();
    }

    /// Truncates with an ellipsis to fit `max` pixels.
    pub fn ellipsize(&self, text: &str, size: f32, w: Weight, max: f32) -> String {
        if self.width(text, size, w) <= max {
            return text.to_string();
        }
        let mut s: Vec<char> = text.chars().collect();
        while !s.is_empty() {
            s.pop();
            let t: String = s.iter().collect::<String>() + "…";
            if self.width(&t, size, w) <= max {
                return t;
            }
        }
        String::new()
    }

    /// Draws text with its baseline at `baseline`. Returns the advance.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&self, p: &mut Pixmap, text: &str, x: f32, baseline: f32, size: f32, w: Weight, c: Rgba) -> f32 {
        use ab_glyph::{Font, ScaleFont};
        // rasterize at device resolution so HiDPI text stays sharp
        let d = draw_scale();
        let (x, baseline, size) = (x * d, baseline * d, size * d);
        let font = self.font(w).as_scaled(ab_glyph::PxScale::from(size));
        let (pw, ph) = (p.width() as i32, p.height() as i32);
        let mut pen = x;
        let mut prev = None;
        for ch in text.chars() {
            let id = font.glyph_id(ch);
            if let Some(pr) = prev {
                pen += font.kern(pr, id);
            }
            prev = Some(id);
            if let Some(g) = self.glyph(w, id, size) {
                let gx = pen.round() as i32 + g.left;
                let gy = baseline.round() as i32 + g.top;
                let data = p.data_mut();
                for row in 0..g.h as i32 {
                    let y = gy + row;
                    if y < 0 || y >= ph {
                        continue;
                    }
                    for col in 0..g.w as i32 {
                        let xx = gx + col;
                        if xx < 0 || xx >= pw {
                            continue;
                        }
                        let a = g.cov[row as usize * g.w + col as usize] as f32 / 255.0 * c.3;
                        if a <= 0.0 {
                            continue;
                        }
                        let i = ((y * pw + xx) * 4) as usize;
                        let inv = 1.0 - a;
                        data[i] = (c.0 * a * 255.0 + data[i] as f32 * inv) as u8;
                        data[i + 1] = (c.1 * a * 255.0 + data[i + 1] as f32 * inv) as u8;
                        data[i + 2] = (c.2 * a * 255.0 + data[i + 2] as f32 * inv) as u8;
                        data[i + 3] = (a * 255.0 + data[i + 3] as f32 * inv) as u8;
                    }
                }
            }
            pen += font.h_advance(id);
        }
        (pen - x) / d
    }
}

/// Wraps text into lines that fit `max` pixels.
pub fn wrap(
    fonts: &Fonts,
    text: &str,
    size: f32,
    w: Weight,
    max: f32,
    max_lines: usize,
) -> Vec<String> {
    let mut lines = vec![];
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let cand = if cur.is_empty() {
            word.to_string()
        } else {
            format!("{cur} {word}")
        };
        if fonts.width(&cand, size, w) > max && !cur.is_empty() {
            lines.push(std::mem::take(&mut cur));
            cur = word.to_string();
        } else {
            cur = cand;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        let last = lines.pop().unwrap();
        lines.push(fonts.ellipsize(&(last + " …"), size, w, max));
    }
    lines
}
