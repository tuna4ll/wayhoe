//! Polkit "Authentication Required" sheet.
use super::{
    contains,
    draw::{fill_circle, fill_rrect, stroke_rrect, wrap, Rgba, Weight},
    hash_of,
    lock::Phase,
    GlassCtx, Layer, Resources, Theme,
};
use crate::render::WayhoeElement;
use smithay::{
    backend::renderer::gles::GlesRenderer,
    input::keyboard::{keysyms as ks, Keysym},
    utils::{Logical, Point, Rectangle},
};
use std::{sync::mpsc, time::Instant};

pub enum Outcome {
    Submit(String),
    Cancel,
}

pub struct AuthDialog {
    pub message: String,
    pub user: String,
    pub cookie: String,
    pub password: String,
    pub phase: Phase,
    reply: Option<mpsc::Sender<bool>>,
    layer: Layer,
    pub rect: Rectangle<i32, Logical>,
    cancel: Rectangle<i32, Logical>,
    ok: Rectangle<i32, Logical>,
    opened: Instant,
}

const W: i32 = 380;

impl AuthDialog {
    pub fn new(message: String, user: String, cookie: String, reply: mpsc::Sender<bool>) -> Self {
        AuthDialog {
            message,
            user,
            cookie,
            password: String::new(),
            phase: Phase::Typing,
            reply: Some(reply),
            layer: Layer::default(),
            rect: Rectangle::default(),
            cancel: Rectangle::default(),
            ok: Rectangle::default(),
            opened: Instant::now(),
        }
    }

    /// Tell polkit the outcome; the dialog closes afterwards.
    pub fn finish(&mut self, ok: bool) {
        self.password.clear();
        if let Some(r) = self.reply.take() {
            let _ = r.send(ok);
        }
    }

    pub fn failed(&mut self) {
        self.password.clear();
        self.phase = Phase::Failed(Instant::now());
    }

    pub fn key(&mut self, sym: Keysym, text: Option<String>) -> Option<Outcome> {
        if self.phase == Phase::Checking {
            return None;
        }
        if matches!(self.phase, Phase::Failed(_)) {
            self.phase = Phase::Typing;
        }
        match sym.raw() {
            ks::KEY_Escape => return Some(Outcome::Cancel),
            ks::KEY_Return | ks::KEY_KP_Enter if !self.password.is_empty() => {
                self.phase = Phase::Checking;
                return Some(Outcome::Submit(self.password.clone()));
            }
            ks::KEY_BackSpace => {
                self.password.pop();
            }
            _ => {
                if let Some(t) =
                    text.filter(|t| !t.is_empty() && t.chars().all(|c| !c.is_control()))
                {
                    self.password.push_str(&t);
                }
            }
        }
        None
    }

    pub fn click(&mut self, p: Point<f64, Logical>) -> Option<Outcome> {
        if contains(self.cancel, p) {
            return Some(Outcome::Cancel);
        }
        if contains(self.ok, p) && !self.password.is_empty() && self.phase != Phase::Checking {
            self.phase = Phase::Checking;
            return Some(Outcome::Submit(self.password.clone()));
        }
        None
    }

    pub fn render(
        &mut self,
        r: &mut GlesRenderer,
        res: &Resources,
        theme: Theme,
        size: (i32, i32),
        glass: &GlassCtx,
        out: &mut Vec<WayhoeElement>,
    ) {
        let f = &res.fonts;
        let lines = wrap(f, &self.message, 13.0, Weight::Regular, (W - 48) as f32, 4);
        let h = 20 + 52 + 14 + 22 + lines.len() as i32 * 18 + 16 + 34 + 16 + 32 + 20;
        let shake = match self.phase {
            Phase::Failed(t) if t.elapsed().as_secs_f32() < 0.45 => {
                let s = t.elapsed().as_secs_f32();
                ((s * 40.0).sin() * 12.0 * (1.0 - s / 0.45)) as i32
            }
            _ => 0,
        };
        self.rect = Rectangle::new(
            ((size.0 - W) / 2 + shake, size.1 / 3 - h / 2).into(),
            (W, h).into(),
        );
        let by = self.rect.loc.y + h - 20 - 32;
        self.cancel = Rectangle::new((self.rect.loc.x + 24, by).into(), ((W - 60) / 2, 32).into());
        self.ok = Rectangle::new(
            (self.rect.loc.x + 36 + (W - 60) / 2, by).into(),
            ((W - 60) / 2, 32).into(),
        );
        let (pw, phase, user) = (
            self.password.chars().count(),
            format!("{:?}", self.phase),
            self.user.clone(),
        );
        let blink = (self.opened.elapsed().as_millis() / 530).is_multiple_of(2);
        self.layer.update(
            hash_of((theme.dark, pw, &phase, &lines, blink)),
            self.rect,
            |p| {
                let cx = W as f32 / 2.0;
                // padlock glyph
                fill_circle(p, cx, 46.0, 26.0, theme.accent());
                stroke_rrect(
                    p,
                    cx - 7.0,
                    30.0,
                    14.0,
                    16.0,
                    7.0,
                    2.6,
                    Rgba::hex(0xffffff, 1.0),
                );
                fill_rrect(
                    p,
                    cx - 11.0,
                    41.0,
                    22.0,
                    17.0,
                    4.0,
                    Rgba::hex(0xffffff, 1.0),
                );
                let mut y = 20.0 + 52.0 + 14.0;
                let t = "Authentication Required";
                f.draw(
                    p,
                    t,
                    cx - f.width(t, 15.0, Weight::Bold) / 2.0,
                    y + 14.0,
                    15.0,
                    Weight::Bold,
                    theme.label(),
                );
                y += 22.0;
                for l in &lines {
                    f.draw(
                        p,
                        l,
                        cx - f.width(l, 13.0, Weight::Regular) / 2.0,
                        y + 13.0,
                        13.0,
                        Weight::Regular,
                        theme.secondary(),
                    );
                    y += 18.0;
                }
                y += 16.0;
                fill_rrect(p, 24.0, y, W as f32 - 48.0, 30.0, 8.0, theme.tile());
                stroke_rrect(
                    p,
                    24.5,
                    y + 0.5,
                    W as f32 - 49.0,
                    29.0,
                    8.0,
                    1.0,
                    if phase.starts_with("Failed") {
                        Rgba::hex(0xff3b30, 0.9)
                    } else {
                        theme.accent().alpha(0.8)
                    },
                );
                if pw == 0 {
                    let ph = format!("Password for {user}");
                    f.draw(
                        p,
                        &ph,
                        34.0,
                        y + 20.0,
                        13.0,
                        Weight::Regular,
                        theme.secondary().alpha(0.7),
                    );
                } else {
                    for i in 0..pw.min(28) {
                        fill_circle(p, 38.0 + i as f32 * 11.0, y + 15.0, 3.3, theme.label());
                    }
                }
                if blink && phase == "Typing" {
                    let x = if pw == 0 {
                        33.0
                    } else {
                        34.0 + pw.min(28) as f32 * 11.0
                    };
                    fill_rrect(p, x, y + 7.0, 1.5, 16.0, 0.75, theme.accent());
                }
                let bw = (W - 60) as f32 / 2.0;
                let by = (h - 20 - 32) as f32;
                fill_rrect(p, 24.0, by, bw, 32.0, 10.0, theme.tile());
                let c = "Cancel";
                f.draw(
                    p,
                    c,
                    24.0 + (bw - f.width(c, 13.0, Weight::Medium)) / 2.0,
                    by + 21.0,
                    13.0,
                    Weight::Medium,
                    theme.label(),
                );
                fill_rrect(p, 36.0 + bw, by, bw, 32.0, 10.0, theme.accent());
                let o = if phase == "Checking" {
                    "Checking…"
                } else {
                    "OK"
                };
                f.draw(
                    p,
                    o,
                    36.0 + bw + (bw - f.width(o, 13.0, Weight::Medium)) / 2.0,
                    by + 21.0,
                    13.0,
                    Weight::Medium,
                    Rgba::hex(0xffffff, 1.0),
                );
            },
        );
        let a = super::ease_out(self.opened.elapsed().as_secs_f32() / 0.2);
        if let Some(e) = self.layer.element(r, a) {
            out.push(e);
        }
        let mut st = theme.panel_glass(24.0);
        st.alpha = a;
        out.push(glass.panel(self.rect, &st));
        out.push(glass.shadow(self.rect, 24.0, a));
    }

    pub fn animating(&self) -> bool {
        self.opened.elapsed().as_secs_f32() < 0.25
            || matches!(self.phase, Phase::Failed(_) | Phase::Checking)
    }
}

impl Drop for AuthDialog {
    fn drop(&mut self) {
        // a dialog that disappears without an answer counts as cancelled
        self.finish(false);
    }
}
