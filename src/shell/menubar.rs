//! Transparent top menu bar.
use super::{
    contains,
    control_center::Status,
    draw::{
        fill_circle, fill_rrect, stroke_path, stroke_rrect, tiny_skia::PathBuilder, Rgba, Weight,
    },
    hash_of,
    menu::{entry, Item},
    Action, Layer, Resources, Theme, MENUBAR_H,
};
use crate::render::WayhoeElement;
use smithay::{
    backend::renderer::gles::GlesRenderer,
    utils::{Logical, Point, Rectangle},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Hit {
    Menu(usize),
    ControlCenter,
    Clock,
    Wifi,
    Input,
}

#[derive(Default)]
pub struct MenuBar {
    layer: Layer,
    pub menus: Vec<Rectangle<i32, Logical>>,
    pub cc: Rectangle<i32, Logical>,
    pub wifi: Rectangle<i32, Logical>,
    /// keyboard layout indicator (only with several layouts)
    pub input: Rectangle<i32, Logical>,
    pub clock: Rectangle<i32, Logical>,
}

/// The app named in the menu bar while no window has the focus: Wayhoe's own
/// file manager, which the desktop belongs to.
pub const DESKTOP: &str = "Files";

/// Menu titles; `app_menus` (the app's own menus) replace File…Help when present.
pub fn titles(app: &str, app_menus: &[String]) -> Vec<String> {
    let app = if app.is_empty() { DESKTOP } else { app };
    // index 0 is the logo
    let mut v = vec![String::new(), app.to_string()];
    if app_menus.is_empty() {
        v.extend(["File", "Edit", "View", "Window", "Help"].map(String::from));
    } else {
        v.extend(app_menus.iter().cloned());
    }
    v
}

/// Drop-down rows for one of the app's own menus (submenus shown inline).
pub fn app_menu_items(node: &crate::appmenu::Node) -> Vec<Item> {
    fn push(out: &mut Vec<Item>, n: &crate::appmenu::Node, indent: &str) {
        if n.separator {
            if !matches!(out.last(), None | Some(Item::Sep)) {
                out.push(Item::Sep);
            }
            return;
        }
        if n.label.is_empty() {
            return;
        }
        let mark = match n.toggle {
            Some(true) => "✓ ",
            Some(false) => "   ",
            None => "",
        };
        let label = format!("{indent}{mark}{}", n.label);
        if n.children.is_empty() {
            out.push(entry(&label, &n.shortcut, n.enabled.then_some(Action::AppMenu(n.id))));
        } else {
            out.push(entry(&label, "▸", None));
            for c in &n.children {
                push(out, c, &format!("{indent}    "));
            }
        }
    }
    let mut out = vec![];
    for c in &node.children {
        push(&mut out, c, "");
    }
    while matches!(out.last(), Some(Item::Sep)) {
        out.pop();
    }
    out
}

/// Menu contents. `cmd` is the shortcut prefix glyph.
pub fn items(idx: usize, app: &str, has_window: bool, cmd: &str) -> Vec<Item> {
    let w = |a: Action| has_window.then_some(a);
    let k = |s: &str| format!("{cmd}{s}");
    match idx {
        0 => vec![
            entry("About Wayhoe", "", Some(Action::ShowShortcuts)),
            Item::Sep,
            entry(
                "System Settings…",
                "",
                Some(Action::Launch("wayhoe-settings".into())),
            ),
            Item::Sep,
            entry("Force Quit…", "", w(Action::QuitFocusedApp)),
            Item::Sep,
            entry("Sleep", "", Some(Action::Sleep)),
            entry(
                "Restart…",
                "",
                Some(Action::Spawn("systemctl reboot".into())),
            ),
            entry(
                "Shut Down…",
                "",
                Some(Action::Spawn("systemctl poweroff".into())),
            ),
            Item::Sep,
            entry("Lock Screen", &format!("⌃{cmd}Q"), Some(Action::Lock)),
            entry("Log Out", &format!("⇧{cmd}Q"), Some(Action::Exit)),
        ],
        1 => vec![
            entry(&format!("About {app}"), "", None),
            Item::Sep,
            entry(&format!("Hide {app}"), &k("H"), w(Action::HideFocusedApp)),
            entry("Hide Others", &format!("⌥{cmd}H"), Some(Action::HideOthers)),
            Item::Sep,
            entry(&format!("Quit {app}"), &k("Q"), w(Action::QuitFocusedApp)),
        ],
        2 => vec![
            entry(
                "New Window",
                &k("N"),
                w(Action::SendKeys(vec![KEY_LEFTCTRL, KEY_N])),
            ),
            entry(
                "Open…",
                &k("O"),
                w(Action::SendKeys(vec![KEY_LEFTCTRL, KEY_O])),
            ),
            Item::Sep,
            entry("Close Window", &k("W"), w(Action::CloseFocused)),
            entry(
                "Save",
                &k("S"),
                w(Action::SendKeys(vec![KEY_LEFTCTRL, KEY_S])),
            ),
        ],
        3 => vec![
            entry(
                "Undo",
                &k("Z"),
                w(Action::SendKeys(vec![KEY_LEFTCTRL, KEY_Z])),
            ),
            entry(
                "Redo",
                &format!("⇧{cmd}Z"),
                w(Action::SendKeys(vec![KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_Z])),
            ),
            Item::Sep,
            entry(
                "Cut",
                &k("X"),
                w(Action::SendKeys(vec![KEY_LEFTCTRL, KEY_X])),
            ),
            entry(
                "Copy",
                &k("C"),
                w(Action::SendKeys(vec![KEY_LEFTCTRL, KEY_C])),
            ),
            entry(
                "Paste",
                &k("V"),
                w(Action::SendKeys(vec![KEY_LEFTCTRL, KEY_V])),
            ),
            entry(
                "Select All",
                &k("A"),
                w(Action::SendKeys(vec![KEY_LEFTCTRL, KEY_A])),
            ),
        ],
        4 => vec![entry(
            "Enter Full Screen",
            &format!("⌃{cmd}F"),
            w(Action::FullscreenFocused),
        )],
        5 => vec![
            entry("Minimize", &k("M"), w(Action::MinimizeFocused)),
            entry("Zoom", "", w(Action::ZoomFocused)),
            Item::Sep,
            entry("Arrange Left & Right", "", w(Action::Arrange(2))),
            entry("Arrange in Thirds", "", w(Action::Arrange(3))),
            entry("Arrange in Quarters", "", w(Action::Arrange(4))),
            Item::Sep,
            entry("Bring All to Front", "", Some(Action::RaiseAll)),
        ],
        _ => vec![entry("Wayhoe Help", "", Some(Action::ShowShortcuts))],
    }
}

// evdev key codes used for synthesized shortcuts
pub const KEY_LEFTCTRL: u32 = 29;
pub const KEY_LEFTSHIFT: u32 = 42;
pub const KEY_A: u32 = 30;
pub const KEY_S: u32 = 31;
pub const KEY_O: u32 = 24;
pub const KEY_N: u32 = 49;
pub const KEY_Z: u32 = 44;
pub const KEY_X: u32 = 45;
pub const KEY_C: u32 = 46;
pub const KEY_V: u32 = 47;

fn draw_logo(p: &mut resvg::tiny_skia::Pixmap, cx: f32, cy: f32, c: Rgba) {
    // Wayhoe mark: a ring with a wave through it
    let mut ring = PathBuilder::new();
    ring.push_circle(cx, cy, 6.8);
    if let Some(path) = ring.finish() {
        stroke_path(p, &path, 1.6, c);
    }
    let mut pb = PathBuilder::new();
    pb.move_to(cx - 4.6, cy + 0.6);
    pb.cubic_to(cx - 2.6, cy - 3.0, cx - 0.6, cy - 3.0, cx, cy);
    pb.cubic_to(cx + 0.6, cy + 3.0, cx + 2.6, cy + 3.0, cx + 4.6, cy - 0.6);
    if let Some(path) = pb.finish() {
        stroke_path(p, &path, 1.6, c);
    }
}

fn draw_wifi(p: &mut resvg::tiny_skia::Pixmap, cx: f32, by: f32, c: Rgba, on: bool) {
    let c2 = if on { c } else { c.alpha(0.35) };
    for (i, r) in [3.0f32, 6.5, 10.0].iter().enumerate() {
        let mut pb = PathBuilder::new();
        let a0 = std::f32::consts::PI * 1.25;
        let steps = 12;
        for s in 0..=steps {
            let a = a0 + std::f32::consts::PI * 0.5 * s as f32 / steps as f32;
            let (x, y) = (cx + r * a.cos(), by + r * a.sin());
            if s == 0 {
                pb.move_to(x, y)
            } else {
                pb.line_to(x, y)
            }
        }
        if let Some(path) = pb.finish() {
            if i > 0 {
                stroke_path(p, &path, 1.9, c2);
            }
        }
    }
    fill_circle(p, cx, by - 1.2, 1.6, c2);
}

fn draw_cc_icon(p: &mut resvg::tiny_skia::Pixmap, x: f32, cy: f32, c: Rgba) {
    // two toggle pills
    stroke_rrect(p, x, cy - 6.5, 15.0, 5.5, 2.75, 1.3, c);
    fill_circle(p, x + 4.0, cy - 3.75, 1.6, c);
    stroke_rrect(p, x, cy + 1.0, 15.0, 5.5, 2.75, 1.3, c);
    fill_circle(p, x + 11.0, cy + 3.75, 1.6, c);
}

fn draw_battery(
    p: &mut resvg::tiny_skia::Pixmap,
    x: f32,
    cy: f32,
    pct: u8,
    charging: bool,
    c: Rgba,
) {
    stroke_rrect(p, x, cy - 5.5, 24.0, 11.0, 3.5, 1.1, c.alpha(0.6));
    fill_rrect(p, x + 25.0, cy - 2.0, 1.6, 4.0, 0.8, c.alpha(0.6));
    let w = 20.0 * pct as f32 / 100.0;
    let fill = if pct <= 15 && !charging {
        Rgba::hex(0xff3b30, 1.0)
    } else {
        c
    };
    fill_rrect(p, x + 2.0, cy - 3.5, w.max(1.5), 7.0, 2.0, fill);
}

impl MenuBar {
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        r: &mut GlesRenderer,
        res: &Resources,
        theme: Theme,
        width: i32,
        app: &str,
        open: Option<usize>,
        status: &Status,
        dark_text: bool,
        clock_24h: bool,
        input_label: Option<String>,
        app_menus: &[String],
        out: &mut Vec<WayhoeElement>,
    ) {
        let now = chrono::Local::now();
        let clock = if clock_24h {
            now.format("%a %b %-d  %H:%M").to_string()
        } else {
            now.format("%a %b %-d  %-I:%M %p").to_string()
        };
        let titles = titles(app, app_menus);
        let f = &res.fonts;
        // layout
        let mut x = 14;
        self.menus.clear();
        for (i, t) in titles.iter().enumerate() {
            let w = if i == 0 {
                20
            } else {
                f.width(
                    t,
                    13.0,
                    if i == 1 {
                        Weight::Bold
                    } else {
                        Weight::Regular
                    },
                )
                .ceil() as i32
            };
            self.menus.push(Rectangle::new(
                (x - 8, 0).into(),
                (w + 16, MENUBAR_H).into(),
            ));
            x += w + 18;
        }
        let cw = f.width(&clock, 13.0, Weight::Medium).ceil() as i32;
        self.clock = Rectangle::new((width - 12 - cw - 8, 0).into(), (cw + 16, MENUBAR_H).into());
        self.cc = Rectangle::new((self.clock.loc.x - 32, 0).into(), (32, MENUBAR_H).into());
        self.wifi = Rectangle::new((self.cc.loc.x - 32, 0).into(), (32, MENUBAR_H).into());
        self.input = match &input_label {
            Some(_) => Rectangle::new((self.wifi.loc.x - 40, 0).into(), (40, MENUBAR_H).into()),
            None => Rectangle::default(),
        };
        let battery_x = if input_label.is_some() { self.input.loc.x } else { self.wifi.loc.x } - 40;
        let input_rect = self.input;

        let fg = if dark_text {
            Rgba::hex(0x000000, 0.88)
        } else {
            Rgba::hex(0xffffff, 1.0)
        };
        let shadow = if dark_text {
            Rgba::hex(0xffffff, 0.25)
        } else {
            Rgba::hex(0x000000, 0.28)
        };
        let key = hash_of((
            theme.dark,
            dark_text,
            &clock,
            &titles,
            open,
            width,
            status.wifi_on,
            status.wifi_connected,
            status.wired,
            status.battery,
            &input_label,
        ));
        let menus = self.menus.clone();
        let (cc, wifi, clk) = (self.cc, self.wifi, self.clock);
        self.layer.update(
            key,
            Rectangle::new((0, 0).into(), (width, MENUBAR_H).into()),
            |p| {
                let base = 16.5;
                let hi = if dark_text {
                    Rgba::hex(0x000000, 0.12)
                } else {
                    Rgba::hex(0xffffff, 0.22)
                };
                if let Some(o) = open {
                    if let Some(m) = menus.get(o) {
                        fill_rrect(
                            p,
                            m.loc.x as f32,
                            2.0,
                            m.size.w as f32,
                            (MENUBAR_H - 4) as f32,
                            7.0,
                            hi,
                        );
                    }
                }
                for (i, t) in titles.iter().enumerate() {
                    let m = menus[i];
                    if i == 0 {
                        draw_logo(
                            p,
                            m.loc.x as f32 + 18.0,
                            MENUBAR_H as f32 / 2.0 + 0.5,
                            shadow,
                        );
                        draw_logo(p, m.loc.x as f32 + 18.0, MENUBAR_H as f32 / 2.0, fg);
                        continue;
                    }
                    let wgt = if i == 1 {
                        Weight::Bold
                    } else {
                        Weight::Regular
                    };
                    f.draw(p, t, m.loc.x as f32 + 8.0, base + 0.7, 13.0, wgt, shadow);
                    f.draw(p, t, m.loc.x as f32 + 8.0, base, 13.0, wgt, fg);
                }
                if let Some((pct, charging)) = status.battery {
                    draw_battery(
                        p,
                        battery_x as f32,
                        MENUBAR_H as f32 / 2.0,
                        pct,
                        charging,
                        fg,
                    );
                }
                if let Some(l) = &input_label {
                    // macOS-style input source badge
                    let x = input_rect.loc.x as f32 + 4.0;
                    super::draw::stroke_rrect(p, x, 5.0, 28.0, 14.0, 4.0, 1.2, fg);
                    let lw = f.width(l, 10.0, Weight::Bold);
                    f.draw(p, l, x + (28.0 - lw) / 2.0, 15.5, 10.0, Weight::Bold, fg);
                }
                if status.wired {
                    super::draw::network_glyph(p, wifi.loc.x as f32 + 15.0, MENUBAR_H as f32 / 2.0, 15.0, fg);
                } else {
                    draw_wifi(
                        p,
                        wifi.loc.x as f32 + 15.0,
                        MENUBAR_H as f32 / 2.0 + 6.0,
                        fg,
                        status.wifi_on.unwrap_or(true) && status.wifi_connected,
                    );
                }
                draw_cc_icon(p, cc.loc.x as f32 + 7.5, MENUBAR_H as f32 / 2.0, fg);
                f.draw(
                    p,
                    &clock,
                    clk.loc.x as f32 + 8.0,
                    base + 0.7,
                    13.0,
                    Weight::Medium,
                    shadow,
                );
                f.draw(
                    p,
                    &clock,
                    clk.loc.x as f32 + 8.0,
                    base,
                    13.0,
                    Weight::Medium,
                    fg,
                );
            },
        );
        if let Some(e) = self.layer.element(r, 1.0) {
            out.push(e);
        }
    }

    pub fn hit(&self, p: Point<f64, Logical>) -> Option<Hit> {
        if p.y >= MENUBAR_H as f64 {
            return None;
        }
        if let Some(i) = self.menus.iter().position(|m| contains(*m, p)) {
            return Some(Hit::Menu(i));
        }
        if contains(self.cc, p) {
            return Some(Hit::ControlCenter);
        }
        if contains(self.clock, p) {
            return Some(Hit::Clock);
        }
        if contains(self.input, p) {
            return Some(Hit::Input);
        }
        contains(self.wifi, p).then_some(Hit::Wifi)
    }
}
