#![allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
//! Wayhoe Settings: a System Settings–style app. Edits ~/.config/wayhoe/config.toml;
//! the compositor picks changes up live.
#[path = "../shell/apps.rs"]
mod apps;
#[path = "../config.rs"]
mod config;
#[path = "../shell/draw.rs"]
mod draw;
#[path = "../shell/netparse.rs"]
mod netparse;
mod shell {
    pub(crate) use super::{apps, draw};
}

use config::{config_path, Config, OutputConfig};
use shell::draw::{
    blit, fill_circle, fill_rrect, line, stroke_path, stroke_rrect,
    tiny_skia::{PathBuilder, Pixmap},
    Fonts, Rgba, Weight,
};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_output, delegate_pointer, delegate_registry, delegate_seat,
    delegate_shm, delegate_xdg_shell, delegate_xdg_window,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::EventLoop,
        calloop_wayland_source::WaylandSource,
        client::{
            globals::registry_queue_init,
            protocol::{wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
            Connection, QueueHandle,
        },
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        xdg::{
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgShell,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use std::time::Duration;

const SIDEBAR: f32 = 230.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Section {
    Network,
    Bluetooth,
    Sound,
    Notifications,
    Accessibility,
    Appearance,
    Wallpaper,
    Dock,
    Displays,
    Keyboard,
    Mouse,
    LockScreen,
    DateTime,
    About,
}

const SECTIONS: [(Section, &str, u32); 14] = [
    (Section::Network, "Wi-Fi & Network", 0x007aff),
    (Section::Bluetooth, "Bluetooth", 0x007aff),
    (Section::Sound, "Sound", 0xff2d55),
    (Section::Notifications, "Notifications", 0xff3b30),
    (Section::Appearance, "Appearance", 0x1c1c1e),
    (Section::Accessibility, "Accessibility", 0x007aff),
    (Section::Wallpaper, "Wallpaper", 0x34aadc),
    (Section::Dock, "Desktop & Dock", 0x1c1c1e),
    (Section::Displays, "Displays", 0x007aff),
    (Section::Keyboard, "Keyboard", 0x8e8e93),
    (Section::Mouse, "Mouse & Trackpad", 0x8e8e93),
    (Section::LockScreen, "Lock Screen", 0x1c1c1e),
    (Section::DateTime, "Date & Time", 0x8e8e93),
    (Section::About, "About", 0x8e8e93),
];

/// What a click on a hit area does.
#[derive(Clone, Debug)]
enum Hit {
    Section(Section),
    Theme(bool),
    Toggle(&'static str),
    Slider(&'static str, f32, f32),
    Idle(u32),
    Layout(&'static str),
    CursorSize(u32),
    Wallpaper(String),
    Unpin(String),
    Mode(String, String),
    Widget(&'static str),
    /// run a system tool (nmcli, bluetoothctl, pactl), then re-read the section
    Run(Vec<String>),
    /// a `wayhoe msg` command
    Msg(&'static str),
    Corner(u8, &'static str),
    DndFrom(i32),
    DndTo(i32),
}

struct Output {
    name: String,
    current: String,
    modes: Vec<String>,
}

struct App {
    registry: RegistryState,
    seat: SeatState,
    outputs_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    window: Window,
    pointer: Option<wl_pointer::WlPointer>,
    width: u32,
    height: u32,
    configured: bool,
    dirty: bool,
    exit: bool,

    fonts: Fonts,
    icons: shell::apps::IconTheme,
    apps: std::collections::HashMap<String, shell::apps::App>,
    cfg: Config,
    section: Section,
    hits: Vec<(f32, f32, f32, f32, Hit)>,
    hover: Option<usize>,
    drag: Option<(&'static str, f32, f32, f32, f32)>,
    pointer_pos: (f64, f64),
    wallpapers: Vec<(String, Option<Pixmap>)>,
    outputs: Vec<Output>,
    about: Vec<(String, String)>,
    /// Wi-Fi/wired, Bluetooth or sound rows of the open section, and the radio state
    rows: Vec<netparse::Item>,
    radio_on: bool,
}

/// Command output (C locale) or empty.
fn tool(cmd: &str, args: &[&str]) -> String {
    std::process::Command::new(cmd).args(args).env("LC_ALL", "C").stderr(std::process::Stdio::null()).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default()
}

/// Rows and on/off state for the Network, Bluetooth and Sound sections.
fn read_rows(s: Section) -> (Vec<netparse::Item>, bool) {
    match s {
        Section::Network => {
            let cons = tool("nmcli", &["-t", "-f", "NAME,TYPE,DEVICE", "con", "show"]);
            let mut v = netparse::parse_wired(&cons);
            v.extend(netparse::parse_wifi(&tool("nmcli", &["-t", "-f", "IN-USE,SSID,SIGNAL,SECURITY", "dev", "wifi", "list", "--rescan", "no"]), &cons));
            (v, tool("nmcli", &["-t", "-f", "WIFI", "radio"]).trim() == "enabled")
        }
        Section::Bluetooth => {
            let v = netparse::parse_bt(&tool("bluetoothctl", &["devices"]), &tool("bluetoothctl", &["devices", "Paired"]), &tool("bluetoothctl", &["devices", "Connected"]));
            (v, tool("bluetoothctl", &["show"]).lines().any(|l| l.trim() == "Powered: yes"))
        }
        Section::Sound => {
            let mut v = netparse::parse_pactl(&tool("pactl", &["-f", "json", "list", "sinks"]), &tool("pactl", &["get-default-sink"]), 0);
            v.extend(netparse::parse_pactl(&tool("pactl", &["-f", "json", "list", "sources"]), &tool("pactl", &["get-default-source"]), 1));
            (v, true)
        }
        _ => (vec![], false),
    }
}

fn dark(cfg: &Config) -> bool {
    cfg.dark()
}

struct Pal {
    bg: Rgba,
    sidebar: Rgba,
    card: Rgba,
    label: Rgba,
    secondary: Rgba,
    sep: Rgba,
    accent: Rgba,
}

fn pal(d: bool) -> Pal {
    if d {
        Pal {
            bg: Rgba::hex(0x1e1e20, 1.0),
            sidebar: Rgba::hex(0x2a2a2d, 1.0),
            card: Rgba::hex(0x2c2c2e, 1.0),
            label: Rgba::hex(0xffffff, 0.9),
            secondary: Rgba::hex(0xffffff, 0.55),
            sep: Rgba::hex(0xffffff, 0.1),
            accent: Rgba::hex(0x0a84ff, 1.0),
        }
    } else {
        Pal {
            bg: Rgba::hex(0xf2f2f5, 1.0),
            sidebar: Rgba::hex(0xe8e8ed, 1.0),
            card: Rgba::hex(0xffffff, 1.0),
            label: Rgba::hex(0x000000, 0.86),
            secondary: Rgba::hex(0x000000, 0.5),
            sep: Rgba::hex(0x000000, 0.08),
            accent: Rgba::hex(0x007aff, 1.0),
        }
    }
}

fn read_first(path: &str, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let line = text.lines().find(|l| l.starts_with(key))?;
    Some(
        line.split_once([':', '='])?
            .1
            .trim()
            .trim_matches('"')
            .to_string(),
    )
}

fn about_info() -> Vec<(String, String)> {
    let mut v = vec![];
    if let Some(os) = read_first("/etc/os-release", "PRETTY_NAME") {
        v.push(("System".into(), os));
    }
    if let Ok(k) = std::fs::read_to_string("/proc/sys/kernel/osrelease") {
        v.push(("Kernel".into(), k.trim().into()));
    }
    if let Some(cpu) = read_first("/proc/cpuinfo", "model name") {
        v.push(("Processor".into(), cpu));
    }
    let gpu = std::fs::read_dir("/proc/driver/nvidia/gpus")
        .ok()
        .and_then(|mut d| d.next())
        .and_then(|e| {
            read_first(
                &format!("{}/information", e.ok()?.path().display()),
                "Model",
            )
        });
    if let Some(g) = gpu {
        v.push(("Graphics".into(), g));
    }
    if let Some(mem) = read_first("/proc/meminfo", "MemTotal") {
        let kb: f64 = mem
            .split_whitespace()
            .next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0.0);
        v.push(("Memory".into(), format!("{:.0} GB", kb / 1024.0 / 1024.0)));
    }
    v.push(("Wayhoe".into(), env!("CARGO_PKG_VERSION").into()));
    v
}

fn wayhoe_msg(args: &[&str]) -> Option<String> {
    let exe = std::env::current_exe().ok()?.with_file_name("wayhoe");
    let bin = if exe.exists() {
        exe.display().to_string()
    } else {
        "wayhoe".into()
    };
    let out = std::process::Command::new(bin)
        .arg("msg")
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

fn find_wallpapers() -> Vec<(String, Option<Pixmap>)> {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut v = vec![(String::new(), None)];
    for dir in [
        "Pictures",
        "Resimler",
        "Pictures/Wallpapers",
        "Resimler/Duvar Kağıtları",
    ] {
        let Ok(rd) = std::fs::read_dir(format!("{home}/{dir}")) else {
            continue;
        };
        let mut files: Vec<_> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                matches!(
                    p.extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.to_lowercase())
                        .as_deref(),
                    Some("jpg" | "jpeg" | "png" | "webp")
                )
            })
            .collect();
        files.sort();
        for f in files.into_iter().take(16) {
            let thumb = image::open(&f)
                .ok()
                .map(|i| i.thumbnail(320, 180).to_rgba8())
                .and_then(|i| shell::apps::pixmap_from_rgba(i.as_raw(), i.width(), i.height()));
            v.push((f.display().to_string(), thumb));
        }
    }
    v
}

fn read_outputs() -> Vec<Output> {
    let Some(text) = wayhoe_msg(&["outputs"]) else {
        return vec![];
    };
    text.replace("\\n", "\n")
        .lines()
        .filter_map(|l| {
            let mut parts = l.splitn(3, ' ');
            let name = parts.next()?.to_string();
            let current = parts.next()?.to_string();
            let modes = parts
                .next()
                .map(|m| {
                    m.trim_matches(['[', ']'])
                        .split_whitespace()
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            Some(Output {
                name,
                current,
                modes,
            })
        })
        .collect()
}

// ------------------------------------------------------------------ widgets

impl App {
    fn hit(&mut self, x: f32, y: f32, w: f32, h: f32, hit: Hit) {
        self.hits.push((x, y, w, h, hit));
    }

    fn save(&mut self) {
        let path = config_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match toml::to_string_pretty(&self.cfg) {
            Ok(text) => {
                if let Err(e) = std::fs::write(&path, text) {
                    eprintln!("cannot write {}: {e}", path.display());
                }
                let _ = wayhoe_msg(&["reload"]);
            }
            Err(e) => eprintln!("config: {e}"),
        }
        self.dirty = true;
    }

    fn apply(&mut self, hit: Hit, x: f64) {
        match hit {
            Hit::Section(s) => {
                self.section = s;
                (self.rows, self.radio_on) = read_rows(s);
                if s == Section::Wallpaper && self.wallpapers.is_empty() {
                    self.wallpapers = find_wallpapers();
                }
                if s == Section::Displays {
                    self.outputs = read_outputs();
                }
                if s == Section::About && self.about.is_empty() {
                    self.about = about_info();
                }
                self.dirty = true;
                return;
            }
            Hit::Theme(d) => self.cfg.theme = if d { "dark" } else { "light" }.into(),
            Hit::Toggle(k) => match k {
                "natural_scroll" => self.cfg.natural_scroll = !self.cfg.natural_scroll,
                "tap_to_click" => self.cfg.tap_to_click = !self.cfg.tap_to_click,
                "clock_24h" => self.cfg.clock_24h = !self.cfg.clock_24h,
                "notification_sound" => self.cfg.notification_sound = !self.cfg.notification_sound,
                "reduce_transparency" => self.cfg.reduce_transparency = !self.cfg.reduce_transparency,
                "shake_to_find" => self.cfg.shake_to_find = !self.cfg.shake_to_find,
                "caps_escape" => {
                    self.cfg.keyboard_options = if self.cfg.keyboard_options.contains("caps:escape")
                    {
                        String::new()
                    } else {
                        "caps:escape".into()
                    };
                }
                "magnify" => {
                    self.cfg.dock_magnification = if self.cfg.dock_magnification > 1.01 {
                        1.0
                    } else {
                        1.6
                    }
                }
                _ => {}
            },
            Hit::Slider(k, x0, w) => {
                let t = ((x as f32 - x0) / w).clamp(0.0, 1.0);
                match k {
                    "dock_size" => self.cfg.dock_icon_size = (32.0 + t * 48.0).round(),
                    "dock_mag" => self.cfg.dock_magnification = 1.0 + t,
                    "radius" => self.cfg.corner_radius = (6.0 + t * 22.0).round(),
                    _ => {}
                }
                self.drag = Some((k, x0, 0.0, w, 0.0));
                self.dirty = true;
                return; // saved on release
            }
            Hit::Idle(m) => self.cfg.idle_minutes = m,
            Hit::Run(cmd) => {
                if std::env::var_os("WAYHOE_DRY_RUN").is_some() {
                    eprintln!("dry run: {}", cmd.join(" "));
                } else if let Some((c, a)) = cmd.split_first() {
                    let _ = std::process::Command::new(c).args(a).status();
                }
                (self.rows, self.radio_on) = read_rows(self.section);
                self.dirty = true;
                return;
            }
            Hit::Msg(m) => {
                let _ = wayhoe_msg(&m.split_whitespace().collect::<Vec<_>>());
                self.dirty = true;
                return;
            }
            Hit::Corner(i, a) => {
                let hc = &mut self.cfg.hot_corners;
                *[&mut hc.top_left, &mut hc.top_right, &mut hc.bottom_left, &mut hc.bottom_right][i as usize] = a.into();
            }
            Hit::DndFrom(h) => self.cfg.dnd_from = h,
            Hit::DndTo(h) => self.cfg.dnd_to = h,
            Hit::Layout(l) => self.cfg.keyboard_layout = l.into(),
            Hit::CursorSize(s) => self.cfg.cursor_size = s,
            Hit::Wallpaper(p) => self.cfg.wallpaper = p,
            Hit::Unpin(id) => self.cfg.dock.retain(|d| d != &id),
            Hit::Widget(w) => {
                if self.cfg.widgets.iter().any(|x| x == w) {
                    self.cfg.widgets.retain(|x| x != w);
                } else {
                    self.cfg.widgets.push(w.into());
                }
            }
            Hit::Mode(out, mode) => {
                match self.cfg.outputs.iter_mut().find(|o| o.name == out) {
                    Some(o) => o.mode = mode.clone(),
                    None => self.cfg.outputs.push(OutputConfig {
                        name: out.clone(),
                        mode: mode.clone(),
                        ..Default::default()
                    }),
                }
                if let Some(o) = self.outputs.iter_mut().find(|o| o.name == out) {
                    o.current = mode;
                }
            }
        }
        self.save();
    }

    // ------------------------------------------------------------- drawing

    fn draw_ui(&mut self, p: &mut Pixmap) {
        self.hits.clear();
        let d = dark(&self.cfg);
        let c = pal(d);
        let (w, h) = (p.width() as f32, p.height() as f32);
        p.fill(c.bg.color());
        // sidebar
        fill_rrect(p, 8.0, 8.0, SIDEBAR - 8.0, h - 16.0, 14.0, c.sidebar);
        let user = std::env::var("USER").unwrap_or_default();
        fill_circle(p, 34.0, 40.0, 16.0, Rgba::hex(0x8e8e93, 1.0));
        let ini = user
            .chars()
            .next()
            .unwrap_or('?')
            .to_uppercase()
            .to_string();
        self.fonts.draw(
            p,
            &ini,
            34.0 - self.fonts.width(&ini, 15.0, Weight::Semibold) / 2.0,
            45.5,
            15.0,
            Weight::Semibold,
            Rgba::hex(0xffffff, 1.0),
        );
        self.fonts
            .draw(p, &user, 58.0, 38.0, 13.0, Weight::Semibold, c.label);
        self.fonts.draw(
            p,
            "Wayhoe Account",
            58.0,
            53.0,
            11.0,
            Weight::Regular,
            c.secondary,
        );
        let mut y = 76.0;
        for (i, (s, name, color)) in SECTIONS.iter().enumerate() {
            if i == 3 || i == 4 || i == 11 || i == 13 {
                y += 10.0;
            }
            let sel = *s == self.section;
            if sel {
                fill_rrect(p, 16.0, y, SIDEBAR - 24.0, 28.0, 7.0, c.accent);
            }
            fill_rrect(p, 24.0, y + 4.0, 20.0, 20.0, 5.0, Rgba::hex(*color, 1.0));
            glyph(p, *s, 34.0, y + 14.0);
            let tc = if sel {
                Rgba::hex(0xffffff, 1.0)
            } else {
                c.label
            };
            self.fonts
                .draw(p, name, 54.0, y + 18.5, 13.0, Weight::Regular, tc);
            self.hit(16.0, y, SIDEBAR - 24.0, 28.0, Hit::Section(*s));
            y += 30.0;
        }
        // content
        let x0 = SIDEBAR + 24.0;
        let cw = (w - x0 - 28.0).min(640.0);
        let title = SECTIONS
            .iter()
            .find(|s| s.0 == self.section)
            .map(|s| s.1)
            .unwrap_or("");
        self.fonts
            .draw(p, title, x0, 40.0, 20.0, Weight::Bold, c.label);
        let mut y = 62.0;
        match self.section {
            Section::Appearance => {
                y = self.card_title(p, "Appearance", x0, y, &c);
                for (i, (label, is_dark)) in [("Light", false), ("Dark", true)].iter().enumerate() {
                    let bx = x0 + 16.0 + i as f32 * 150.0;
                    let sel = d == *is_dark;
                    let bg = if *is_dark {
                        Rgba::hex(0x1c1c1e, 1.0)
                    } else {
                        Rgba::hex(0xdfe6f0, 1.0)
                    };
                    fill_rrect(p, bx, y, 120.0, 78.0, 10.0, bg);
                    fill_rrect(
                        p,
                        bx + 18.0,
                        y + 16.0,
                        84.0,
                        50.0,
                        6.0,
                        if *is_dark {
                            Rgba::hex(0x3a3a3c, 1.0)
                        } else {
                            Rgba::hex(0xffffff, 1.0)
                        },
                    );
                    for (k, col) in [0xff5f57u32, 0xfebc2e, 0x28c840].iter().enumerate() {
                        fill_circle(
                            p,
                            bx + 26.0 + k as f32 * 8.0,
                            y + 23.0,
                            2.5,
                            Rgba::hex(*col, 1.0),
                        );
                    }
                    if sel {
                        stroke_rrect(p, bx - 3.0, y - 3.0, 126.0, 84.0, 12.0, 3.0, c.accent);
                    }
                    let lw = self.fonts.width(label, 12.0, Weight::Medium);
                    self.fonts.draw(
                        p,
                        label,
                        bx + 60.0 - lw / 2.0,
                        y + 98.0,
                        12.0,
                        Weight::Medium,
                        c.label,
                    );
                    self.hit(bx, y, 120.0, 104.0, Hit::Theme(*is_dark));
                }
                y += 128.0;
                y = self.card_title(p, "Windows", x0, y, &c);
                let r = self.cfg.corner_radius;
                y = self.slider_row(
                    p,
                    "Corner radius",
                    "radius",
                    (r - 6.0) / 22.0,
                    &format!("{r:.0} pt"),
                    x0,
                    y,
                    cw,
                    &c,
                );
                let _ = y;
            }
            Section::Wallpaper => {
                let walls = std::mem::take(&mut self.wallpapers);
                let (tw, th) = (160.0, 90.0);
                let cols = ((cw + 16.0) / (tw + 16.0)).floor().max(1.0) as usize;
                for (i, (path, thumb)) in walls.iter().enumerate() {
                    let (cx, cy) = (
                        x0 + (i % cols) as f32 * (tw + 16.0),
                        y + (i / cols) as f32 * (th + 36.0),
                    );
                    if cy + th > h {
                        break;
                    }
                    match thumb {
                        Some(t) => blit(p, t, cx, cy, tw, th, 1.0),
                        None => {
                            // the built-in wallpaper
                            fill_rrect(p, cx, cy, tw, th, 8.0, Rgba::hex(0x2a73d9, 1.0));
                            fill_rrect(p, cx, cy, tw, th * 0.55, 8.0, Rgba::hex(0x9fd3ff, 1.0));
                        }
                    }
                    if self.cfg.wallpaper == *path {
                        stroke_rrect(
                            p,
                            cx - 3.0,
                            cy - 3.0,
                            tw + 6.0,
                            th + 6.0,
                            10.0,
                            3.0,
                            c.accent,
                        );
                    }
                    let name = if path.is_empty() {
                        "Wayhoe".to_string()
                    } else {
                        std::path::Path::new(path)
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_default()
                    };
                    let name = self.fonts.ellipsize(&name, 11.0, Weight::Regular, tw);
                    self.fonts.draw(
                        p,
                        &name,
                        cx,
                        cy + th + 17.0,
                        11.0,
                        Weight::Regular,
                        c.secondary,
                    );
                    self.hit(cx, cy, tw, th, Hit::Wallpaper(path.clone()));
                }
                if walls.len() <= 1 {
                    self.fonts.draw(
                        p,
                        "Put images in ~/Pictures to see them here.",
                        x0,
                        y + 150.0,
                        12.0,
                        Weight::Regular,
                        c.secondary,
                    );
                }
                self.wallpapers = walls;
            }
            Section::Dock => {
                y = self.card_title(p, "Dock", x0, y, &c);
                let s = self.cfg.dock_icon_size;
                y = self.slider_row(
                    p,
                    "Size",
                    "dock_size",
                    (s - 32.0) / 48.0,
                    &format!("{s:.0}"),
                    x0,
                    y,
                    cw,
                    &c,
                );
                let on = self.cfg.dock_magnification > 1.01;
                y = self.toggle_row(p, "Magnification", "magnify", on, x0, y, cw, &c);
                if on {
                    let m = self.cfg.dock_magnification;
                    y = self.slider_row(
                        p,
                        "Magnification amount",
                        "dock_mag",
                        (m - 1.0).clamp(0.0, 1.0),
                        &format!("{:.0}%", m * 100.0),
                        x0,
                        y,
                        cw,
                        &c,
                    );
                }
                y += 16.0;
                y = self.card_title(p, "Widgets", x0, y, &c);
                let ws = self.cfg.widgets.clone();
                y = self.chips(
                    p,
                    "Show on the desktop",
                    [("clock", "Clock"), ("calendar", "Calendar"), ("upnext", "Up Next"), ("weather", "Weather"), ("system", "System"), ("battery", "Batteries")].iter().map(|(k, n)| (n.to_string(), ws.iter().any(|w| w == k), Hit::Widget(k))).collect(),
                    x0,
                    y,
                    cw,
                    &c,
                );
                y = self.card_title(p, "Hot Corners", x0, y, &c);
                let actions: [(&'static str, &str); 6] = [("", "—"), ("mission-control", "Mission Control"), ("apps", "Apps"), ("stage-manager", "Stage Manager"), ("lock", "Lock Screen"), ("show-desktop", "Desktop")];
                let hc = self.cfg.hot_corners.clone();
                for (i, (name, cur)) in [("Top left", hc.top_left), ("Top right", hc.top_right), ("Bottom left", hc.bottom_left), ("Bottom right", hc.bottom_right)].into_iter().enumerate() {
                    y = self.chips(p, name, actions.iter().map(|(a, n)| (n.to_string(), cur == *a, Hit::Corner(i as u8, a))).collect(), x0, y, cw, &c);
                }
                fill_rrect(p, x0, y + 4.0, cw, 44.0, 10.0, c.card);
                self.fonts.draw(p, "Stage Manager", x0 + 16.0, y + 31.0, 13.0, Weight::Regular, c.label);
                let bx = x0 + cw - 86.0;
                fill_rrect(p, bx, y + 15.0, 70.0, 22.0, 6.0, c.sep);
                self.fonts.draw(p, "Toggle", bx + 16.0, y + 30.5, 12.0, Weight::Regular, c.label);
                self.hit(bx, y + 15.0, 70.0, 22.0, Hit::Msg("stage-manager"));
                y += 60.0;
                y = self.card_title(p, "Apps in the Dock", x0, y, &c);
                let pinned = self.cfg.dock.clone();
                for id in pinned {
                    if y + 40.0 > h {
                        break;
                    }
                    fill_rrect(p, x0, y, cw, 40.0, 0.0, c.card);
                    if let Some(icon) = self.icons.load(
                        &[
                            self.apps.get(&id).map(|a| a.icon.as_str()).unwrap_or(""),
                            &id,
                        ],
                        48,
                    ) {
                        blit(p, &icon, x0 + 12.0, y + 6.0, 28.0, 28.0, 1.0);
                    }
                    let name = self
                        .apps
                        .get(&id)
                        .map(|a| a.name.clone())
                        .unwrap_or(id.clone());
                    self.fonts.draw(
                        p,
                        &name,
                        x0 + 50.0,
                        y + 25.0,
                        13.0,
                        Weight::Regular,
                        c.label,
                    );
                    let bx = x0 + cw - 76.0;
                    fill_rrect(p, bx, y + 9.0, 64.0, 22.0, 6.0, c.sep);
                    self.fonts.draw(
                        p,
                        "Remove",
                        bx + 10.0,
                        y + 24.5,
                        12.0,
                        Weight::Regular,
                        c.label,
                    );
                    self.hit(bx, y + 9.0, 64.0, 22.0, Hit::Unpin(id.clone()));
                    line(p, x0 + 50.0, y + 40.0, x0 + cw, y + 40.0, 1.0, c.sep);
                    y += 40.0;
                }
            }
            Section::Displays => {
                let outs = std::mem::take(&mut self.outputs);
                if outs.is_empty() {
                    self.fonts.draw(
                        p,
                        "Wayhoe is not reachable.",
                        x0,
                        y + 20.0,
                        13.0,
                        Weight::Regular,
                        c.secondary,
                    );
                }
                for o in &outs {
                    y = self.card_title(p, &format!("{} — {}", o.name, o.current), x0, y, &c);
                    let (cur_size, cur_hz) = o.current.split_once('@').unwrap_or((&o.current, ""));
                    let mut sizes: Vec<&str> =
                        o.modes.iter().filter_map(|m| m.split('@').next()).collect();
                    sizes.dedup();
                    sizes.truncate(10);
                    y = self.chips(
                        p,
                        "Resolution",
                        sizes
                            .iter()
                            .map(|s| {
                                (
                                    s.to_string(),
                                    *s == cur_size,
                                    Hit::Mode(o.name.clone(), s.to_string()),
                                )
                            })
                            .collect(),
                        x0,
                        y,
                        cw,
                        &c,
                    );
                    let mut rates: Vec<&str> = o
                        .modes
                        .iter()
                        .filter(|m| m.starts_with(&format!("{cur_size}@")))
                        .filter_map(|m| m.split('@').nth(1))
                        .collect();
                    rates.sort_by_key(|r| std::cmp::Reverse(r.parse::<u32>().unwrap_or(0)));
                    rates.dedup();
                    y = self.chips(
                        p,
                        "Refresh rate",
                        rates
                            .iter()
                            .map(|r| {
                                (
                                    format!("{r} Hz"),
                                    *r == cur_hz,
                                    Hit::Mode(o.name.clone(), format!("{cur_size}@{r}")),
                                )
                            })
                            .collect(),
                        x0,
                        y,
                        cw,
                        &c,
                    );
                    y += 12.0;
                }
                self.outputs = outs;
            }
            Section::Keyboard => {
                y = self.card_title(p, "Input source", x0, y, &c);
                let layouts: [(&'static str, &str); 10] = [
                    ("tr", "Turkish Q"),
                    ("tr(f)", "Turkish F"),
                    ("us", "U.S."),
                    ("gb", "British"),
                    ("de", "German"),
                    ("fr", "French"),
                    ("es", "Spanish"),
                    ("it", "Italian"),
                    ("ru", "Russian"),
                    ("ar", "Arabic"),
                ];
                let cur = self.cfg.keyboard_layout.clone();
                y = self.chips(
                    p,
                    "Layout",
                    layouts
                        .iter()
                        .map(|(id, n)| (n.to_string(), cur == *id, Hit::Layout(id)))
                        .collect(),
                    x0,
                    y,
                    cw,
                    &c,
                );
                let caps = self.cfg.keyboard_options.contains("caps:escape");
                y = self.toggle_row(
                    p,
                    "Caps Lock acts as Escape",
                    "caps_escape",
                    caps,
                    x0,
                    y + 8.0,
                    cw,
                    &c,
                );
                y = self.card_title(p, "Shortcuts", x0, y + 8.0, &c);
                for (k, what) in [
                    ("⌘Space", "Spotlight"),
                    ("⌘Tab / ⌥Tab", "Switch apps"),
                    ("⌘` / ⌥`", "Next window of the app"),
                    ("⌃⌘↑ / ⌃⌘↓", "Mission Control / App Exposé"),
                    ("⌘D", "Show desktop"),
                    ("⌘E", "Files"),
                    ("⌘L", "Lock screen"),
                    ("⇧⌘3 / ⇧⌘4 / Print", "Screenshot"),
                    ("⇧⌘6", "Record the screen (again to stop)"),
                    ("⌘W / ⌥F4", "Close window"),
                ] {
                    if y + 30.0 > h {
                        break;
                    }
                    fill_rrect(p, x0, y, cw, 30.0, 0.0, c.card);
                    self.fonts.draw(p, what, x0 + 16.0, y + 20.0, 13.0, Weight::Regular, c.label);
                    let kw = self.fonts.width(k, 12.0, Weight::Medium);
                    self.fonts.draw(p, k, x0 + cw - 16.0 - kw, y + 20.0, 12.0, Weight::Medium, c.secondary);
                    y += 30.0;
                }
                let _ = y;
            }
            Section::Mouse => {
                y = self.card_title(p, "Pointer", x0, y, &c);
                y = self.toggle_row(
                    p,
                    "Natural scrolling",
                    "natural_scroll",
                    self.cfg.natural_scroll,
                    x0,
                    y,
                    cw,
                    &c,
                );
                y = self.toggle_row(
                    p,
                    "Tap to click",
                    "tap_to_click",
                    self.cfg.tap_to_click,
                    x0,
                    y,
                    cw,
                    &c,
                );
                let cs = self.cfg.cursor_size;
                y = self.chips(
                    p,
                    "Cursor size",
                    [24u32, 32, 48]
                        .iter()
                        .map(|s| (format!("{s}"), cs == *s, Hit::CursorSize(*s)))
                        .collect(),
                    x0,
                    y + 8.0,
                    cw,
                    &c,
                );
                let _ = y;
            }
            Section::LockScreen => {
                y = self.card_title(p, "Lock and turn display off when inactive", x0, y, &c);
                let cur = self.cfg.idle_minutes;
                let opts = [
                    (0u32, "Never"),
                    (2, "2 min"),
                    (5, "5 min"),
                    (10, "10 min"),
                    (20, "20 min"),
                    (30, "30 min"),
                    (60, "1 hour"),
                ];
                y = self.chips(
                    p,
                    "After",
                    opts.iter()
                        .map(|(m, n)| (n.to_string(), cur == *m, Hit::Idle(*m)))
                        .collect(),
                    x0,
                    y,
                    cw,
                    &c,
                );
                self.fonts.draw(
                    p,
                    "Lock now with ⌃⌘Q.",
                    x0,
                    y + 24.0,
                    12.0,
                    Weight::Regular,
                    c.secondary,
                );
            }
            Section::DateTime => {
                y = self.card_title(p, "Time", x0, y, &c);
                y = self.toggle_row(
                    p,
                    "24-hour time",
                    "clock_24h",
                    self.cfg.clock_24h,
                    x0,
                    y,
                    cw,
                    &c,
                );
                let now = chrono::Local::now();
                self.fonts.draw(
                    p,
                    &now.format("%A, %-d %B %Y").to_string(),
                    x0,
                    y + 28.0,
                    13.0,
                    Weight::Regular,
                    c.secondary,
                );
            }
            Section::Network | Section::Bluetooth | Section::Sound => {
                let sec = self.section;
                if sec != Section::Sound {
                    let (label, cmd): (&str, Vec<&str>) = if sec == Section::Network {
                        ("Wi-Fi", vec!["nmcli", "radio", "wifi", if self.radio_on { "off" } else { "on" }])
                    } else {
                        ("Bluetooth", vec!["bluetoothctl", "power", if self.radio_on { "off" } else { "on" }])
                    };
                    fill_rrect(p, x0, y, cw, 44.0, 10.0, c.card);
                    self.fonts.draw(p, label, x0 + 16.0, y + 27.0, 13.0, Weight::Regular, c.label);
                    let (tx, ty) = (x0 + cw - 56.0, y + 11.0);
                    fill_rrect(p, tx, ty, 40.0, 22.0, 11.0, if self.radio_on { c.accent } else { c.sep.alpha(2.5) });
                    fill_circle(p, if self.radio_on { tx + 29.0 } else { tx + 11.0 }, ty + 11.0, 9.0, Rgba::hex(0xffffff, 1.0));
                    self.hit(tx, ty, 40.0, 22.0, Hit::Run(cmd.into_iter().map(String::from).collect()));
                    y += 60.0;
                }
                let rows = self.rows.clone();
                let mut section_label = None;
                if rows.is_empty() {
                    let msg = match sec {
                        Section::Network => "No networks found",
                        Section::Bluetooth => "No devices (is Bluetooth on?)",
                        _ => "No sound devices",
                    };
                    self.fonts.draw(p, msg, x0 + 4.0, y + 20.0, 13.0, Weight::Regular, c.secondary);
                }
                for it in rows {
                    if y + 44.0 > h {
                        break;
                    }
                    let head = match (sec, it.section) {
                        (Section::Sound, 0) => "Output",
                        (Section::Sound, _) => "Input",
                        (Section::Network, 1) => "Wired",
                        (Section::Network, _) => "Wi-Fi networks",
                        _ => "Devices",
                    };
                    if section_label != Some(head) {
                        section_label = Some(head);
                        y = self.card_title(p, head, x0, y, &c);
                    }
                    fill_rrect(p, x0, y, cw, 40.0, 0.0, c.card);
                    let label = self.fonts.ellipsize(&it.label, 13.0, Weight::Regular, cw - 160.0);
                    self.fonts.draw(p, &label, x0 + 16.0, y + 25.0, 13.0, Weight::Regular, c.label);
                    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
                    // what the button does (None = just a status)
                    let (text, cmd): (&str, Option<Vec<String>>) = match sec {
                        Section::Sound if it.active => ("Selected", None),
                        Section::Sound => ("Use", Some(s(&["pactl", if it.section == 0 { "set-default-sink" } else { "set-default-source" }, &it.id]))),
                        Section::Network if it.section == 1 => (if it.active { "Disconnect" } else { "Connect" }, Some(s(&["nmcli", "con", if it.active { "down" } else { "up" }, "id", &it.id]))),
                        Section::Network if it.active => ("Connected", None),
                        Section::Network if it.known => ("Connect", Some(s(&["nmcli", "con", "up", "id", &it.id]))),
                        // a new secured network asks for its password in Control Center
                        Section::Network if it.secure => ("Use Control Center", None),
                        Section::Network => ("Connect", Some(s(&["nmcli", "dev", "wifi", "connect", &it.id]))),
                        _ if it.active => ("Disconnect", Some(s(&["bluetoothctl", "disconnect", &it.id]))),
                        _ if it.secure => ("Connect", Some(s(&["bluetoothctl", "connect", &it.id]))),
                        _ => ("Pair", Some(s(&["bluetoothctl", "pair", &it.id]))),
                    };
                    let tw = self.fonts.width(text, 12.0, Weight::Regular) + 20.0;
                    let bx = x0 + cw - tw - 12.0;
                    if let Some(cmd) = cmd {
                        fill_rrect(p, bx, y + 9.0, tw, 22.0, 6.0, c.sep);
                        self.hit(bx, y + 9.0, tw, 22.0, Hit::Run(cmd));
                    }
                    self.fonts.draw(p, text, bx + 10.0, y + 24.5, 12.0, Weight::Regular, if it.active { c.accent } else { c.label });
                    line(p, x0 + 16.0, y + 40.0, x0 + cw, y + 40.0, 1.0, c.sep);
                    y += 40.0;
                }
            }
            Section::Notifications => {
                y = self.card_title(p, "Notifications", x0, y, &c);
                y = self.toggle_row(p, "Play a sound", "notification_sound", self.cfg.notification_sound, x0, y, cw, &c);
                y += 8.0;
                y = self.card_title(p, "Do Not Disturb on a schedule", x0, y, &c);
                let (from, to) = (self.cfg.dnd_from, self.cfg.dnd_to);
                y = self.chips(p, "From", [-1, 20, 21, 22, 23, 0].iter().map(|h| (if *h < 0 { "Off".to_string() } else { format!("{h:02}:00") }, from == *h, Hit::DndFrom(*h))).collect(), x0, y, cw, &c);
                if from >= 0 {
                    y = self.chips(p, "Until", [6, 7, 8, 9].iter().map(|h| (format!("{h:02}:00"), to == *h, Hit::DndTo(*h))).collect(), x0, y + 4.0, cw, &c);
                }
                let _ = y;
            }
            Section::Accessibility => {
                y = self.card_title(p, "Display", x0, y, &c);
                y = self.toggle_row(p, "Reduce transparency", "reduce_transparency", self.cfg.reduce_transparency, x0, y, cw, &c);
                for (label, msg) in [("Invert colors (⌃⌥⌘8)", "invert"), ("Zoom in (⌥⌘=)", "zoom in"), ("Zoom out (⌥⌘-)", "zoom out")] {
                    fill_rrect(p, x0, y, cw, 44.0, 10.0, c.card);
                    self.fonts.draw(p, label, x0 + 16.0, y + 27.0, 13.0, Weight::Regular, c.label);
                    let bx = x0 + cw - 86.0;
                    fill_rrect(p, bx, y + 11.0, 70.0, 22.0, 6.0, c.sep);
                    self.fonts.draw(p, "Toggle", bx + 16.0, y + 26.5, 12.0, Weight::Regular, c.label);
                    self.hit(bx, y + 11.0, 70.0, 22.0, Hit::Msg(msg));
                    y += 52.0;
                }
                y += 8.0;
                y = self.card_title(p, "Pointer", x0, y, &c);
                y = self.toggle_row(p, "Shake mouse pointer to locate", "shake_to_find", self.cfg.shake_to_find, x0, y, cw, &c);
                let _ = y;
            }
            Section::About => {
                fill_circle(p, x0 + cw / 2.0, y + 60.0, 48.0, c.accent);
                let mark = "W";
                self.fonts.draw(
                    p,
                    mark,
                    x0 + cw / 2.0 - self.fonts.width(mark, 44.0, Weight::Bold) / 2.0,
                    y + 76.0,
                    44.0,
                    Weight::Bold,
                    Rgba::hex(0xffffff, 1.0),
                );
                let t = "Wayhoe";
                self.fonts.draw(
                    p,
                    t,
                    x0 + cw / 2.0 - self.fonts.width(t, 24.0, Weight::Bold) / 2.0,
                    y + 144.0,
                    24.0,
                    Weight::Bold,
                    c.label,
                );
                y += 170.0;
                fill_rrect(p, x0, y, cw, self.about.len() as f32 * 36.0, 10.0, c.card);
                for (k, v) in &self.about {
                    self.fonts
                        .draw(p, k, x0 + 16.0, y + 23.0, 13.0, Weight::Regular, c.label);
                    let v = self.fonts.ellipsize(v, 13.0, Weight::Regular, cw * 0.6);
                    let vw = self.fonts.width(&v, 13.0, Weight::Regular);
                    self.fonts.draw(
                        p,
                        &v,
                        x0 + cw - 16.0 - vw,
                        y + 23.0,
                        13.0,
                        Weight::Regular,
                        c.secondary,
                    );
                    y += 36.0;
                }
            }
        }
    }

    fn card_title(&self, p: &mut Pixmap, t: &str, x: f32, y: f32, c: &Pal) -> f32 {
        self.fonts
            .draw(p, t, x + 4.0, y + 14.0, 13.0, Weight::Semibold, c.label);
        y + 24.0
    }

    #[allow(clippy::too_many_arguments)]
    fn toggle_row(
        &mut self,
        p: &mut Pixmap,
        label: &str,
        key: &'static str,
        on: bool,
        x: f32,
        y: f32,
        w: f32,
        c: &Pal,
    ) -> f32 {
        fill_rrect(p, x, y, w, 44.0, 10.0, c.card);
        self.fonts
            .draw(p, label, x + 16.0, y + 27.0, 13.0, Weight::Regular, c.label);
        let (tx, ty) = (x + w - 56.0, y + 11.0);
        fill_rrect(
            p,
            tx,
            ty,
            40.0,
            22.0,
            11.0,
            if on { c.accent } else { c.sep.alpha(2.5) },
        );
        fill_circle(
            p,
            if on { tx + 29.0 } else { tx + 11.0 },
            ty + 11.0,
            9.0,
            Rgba::hex(0xffffff, 1.0),
        );
        self.hit(tx, ty, 40.0, 22.0, Hit::Toggle(key));
        y + 52.0
    }

    #[allow(clippy::too_many_arguments)]
    fn slider_row(
        &mut self,
        p: &mut Pixmap,
        label: &str,
        key: &'static str,
        t: f32,
        value: &str,
        x: f32,
        y: f32,
        w: f32,
        c: &Pal,
    ) -> f32 {
        fill_rrect(p, x, y, w, 44.0, 10.0, c.card);
        self.fonts
            .draw(p, label, x + 16.0, y + 27.0, 13.0, Weight::Regular, c.label);
        let (sx, sw) = (x + w * 0.42, w * 0.42);
        fill_rrect(p, sx, y + 20.0, sw, 4.0, 2.0, c.sep.alpha(2.0));
        fill_rrect(p, sx, y + 20.0, sw * t.clamp(0.0, 1.0), 4.0, 2.0, c.accent);
        fill_circle(
            p,
            sx + sw * t.clamp(0.0, 1.0),
            y + 22.0,
            9.0,
            Rgba::hex(0xffffff, 1.0),
        );
        stroke_path_circle(
            p,
            sx + sw * t.clamp(0.0, 1.0),
            y + 22.0,
            9.0,
            c.sep.alpha(2.0),
        );
        let vw = self.fonts.width(value, 12.0, Weight::Regular);
        self.fonts.draw(
            p,
            value,
            x + w - 16.0 - vw,
            y + 27.0,
            12.0,
            Weight::Regular,
            c.secondary,
        );
        self.hit(
            sx - 10.0,
            y + 6.0,
            sw + 20.0,
            32.0,
            Hit::Slider(key, sx, sw),
        );
        y + 52.0
    }

    #[allow(clippy::too_many_arguments)]
    fn chips(
        &mut self,
        p: &mut Pixmap,
        label: &str,
        items: Vec<(String, bool, Hit)>,
        x: f32,
        y: f32,
        w: f32,
        c: &Pal,
    ) -> f32 {
        self.fonts.draw(
            p,
            label,
            x + 4.0,
            y + 14.0,
            12.0,
            Weight::Regular,
            c.secondary,
        );
        let mut cx = x;
        let mut cy = y + 22.0;
        for (text, sel, hit) in items {
            let tw = self.fonts.width(&text, 12.0, Weight::Medium) + 24.0;
            if cx + tw > x + w {
                cx = x;
                cy += 34.0;
            }
            fill_rrect(
                p,
                cx,
                cy,
                tw,
                26.0,
                13.0,
                if sel { c.accent } else { c.card },
            );
            self.fonts.draw(
                p,
                &text,
                cx + 12.0,
                cy + 17.5,
                12.0,
                Weight::Medium,
                if sel {
                    Rgba::hex(0xffffff, 1.0)
                } else {
                    c.label
                },
            );
            self.hit(cx, cy, tw, 26.0, hit);
            cx += tw + 8.0;
        }
        cy + 40.0
    }
}

fn stroke_path_circle(p: &mut Pixmap, cx: f32, cy: f32, r: f32, c: Rgba) {
    let mut pb = PathBuilder::new();
    pb.push_circle(cx, cy, r);
    if let Some(path) = pb.finish() {
        stroke_path(p, &path, 0.8, c);
    }
}

/// White glyph on a sidebar icon tile.
fn glyph(p: &mut Pixmap, s: Section, cx: f32, cy: f32) {
    let w = Rgba::hex(0xffffff, 1.0);
    match s {
        Section::Appearance => {
            stroke_path_circle(p, cx, cy, 6.0, w);
            let mut pb = PathBuilder::new();
            pb.move_to(cx, cy - 6.0);
            pb.cubic_to(cx + 8.0, cy - 6.0, cx + 8.0, cy + 6.0, cx, cy + 6.0);
            pb.close();
            if let Some(path) = pb.finish() {
                p.fill_path(
                    &path,
                    &w.paint(),
                    resvg::tiny_skia::FillRule::Winding,
                    Default::default(),
                    None,
                );
            }
        }
        Section::Wallpaper => {
            let mut pb = PathBuilder::new();
            pb.move_to(cx - 7.0, cy + 5.0);
            pb.line_to(cx - 2.0, cy - 3.0);
            pb.line_to(cx + 1.0, cy + 1.0);
            pb.line_to(cx + 3.5, cy - 2.0);
            pb.line_to(cx + 7.0, cy + 5.0);
            pb.close();
            if let Some(path) = pb.finish() {
                p.fill_path(
                    &path,
                    &w.paint(),
                    resvg::tiny_skia::FillRule::Winding,
                    Default::default(),
                    None,
                );
            }
        }
        Section::Dock => {
            stroke_rrect(p, cx - 7.0, cy - 6.0, 14.0, 12.0, 2.0, 1.4, w);
            fill_rrect(p, cx - 5.0, cy + 1.5, 10.0, 2.5, 1.0, w);
        }
        Section::Displays => {
            stroke_rrect(p, cx - 7.0, cy - 6.0, 14.0, 9.0, 1.5, 1.4, w);
            line(p, cx, cy + 3.0, cx, cy + 6.0, 1.4, w);
            line(p, cx - 3.5, cy + 6.0, cx + 3.5, cy + 6.0, 1.4, w);
        }
        Section::Keyboard => {
            stroke_rrect(p, cx - 7.5, cy - 4.5, 15.0, 9.0, 1.5, 1.3, w);
            for i in 0..4 {
                fill_rrect(p, cx - 5.5 + i as f32 * 3.2, cy - 2.0, 1.8, 1.8, 0.4, w);
            }
            fill_rrect(p, cx - 4.0, cy + 1.5, 8.0, 1.5, 0.5, w);
        }
        Section::Mouse => stroke_rrect(p, cx - 4.0, cy - 6.5, 8.0, 13.0, 4.0, 1.4, w),
        Section::LockScreen => {
            stroke_rrect(p, cx - 3.5, cy - 7.0, 7.0, 8.0, 3.5, 1.4, w);
            fill_rrect(p, cx - 5.5, cy - 1.5, 11.0, 8.0, 2.0, w);
        }
        Section::DateTime => {
            stroke_path_circle(p, cx, cy, 6.5, w);
            line(p, cx, cy, cx, cy - 4.0, 1.3, w);
            line(p, cx, cy, cx + 3.0, cy + 1.5, 1.3, w);
        }
        Section::About => {
            fill_circle(p, cx, cy - 4.0, 1.4, w);
            fill_rrect(p, cx - 1.0, cy - 1.0, 2.0, 7.0, 1.0, w);
        }
        Section::Network => {
            for (i, r) in [3.0f32, 6.5].iter().enumerate() {
                stroke_rrect(p, cx - r, cy + 4.0 - r, r * 2.0, r * 2.0, *r, 1.3 + i as f32 * 0.1, w);
            }
            fill_rrect(p, cx - 8.0, cy + 4.5, 16.0, 4.0, 0.0, Rgba::hex(0x007aff, 1.0));
        }
        Section::Bluetooth => {
            line(p, cx - 3.0, cy - 3.0, cx + 3.0, cy + 3.0, 1.3, w);
            line(p, cx + 3.0, cy + 3.0, cx, cy + 6.0, 1.3, w);
            line(p, cx, cy + 6.0, cx, cy - 6.0, 1.3, w);
            line(p, cx, cy - 6.0, cx + 3.0, cy - 3.0, 1.3, w);
            line(p, cx + 3.0, cy - 3.0, cx - 3.0, cy + 3.0, 1.3, w);
        }
        Section::Sound => {
            fill_rrect(p, cx - 6.0, cy - 2.5, 4.0, 5.0, 1.0, w);
            line(p, cx - 2.0, cy - 2.5, cx + 2.0, cy - 6.0, 1.4, w);
            line(p, cx - 2.0, cy + 2.5, cx + 2.0, cy + 6.0, 1.4, w);
            line(p, cx + 2.0, cy - 6.0, cx + 2.0, cy + 6.0, 1.4, w);
        }
        Section::Notifications => {
            stroke_rrect(p, cx - 6.0, cy - 5.0, 12.0, 10.0, 3.0, 1.4, w);
            fill_circle(p, cx + 5.0, cy - 5.0, 2.5, w);
        }
        Section::Accessibility => {
            fill_circle(p, cx, cy - 5.0, 1.6, w);
            line(p, cx - 5.0, cy - 2.0, cx + 5.0, cy - 2.0, 1.4, w);
            line(p, cx, cy - 2.0, cx, cy + 2.0, 1.4, w);
            line(p, cx, cy + 2.0, cx - 3.0, cy + 6.0, 1.4, w);
            line(p, cx, cy + 2.0, cx + 3.0, cy + 6.0, 1.4, w);
        }
    }
}

// --------------------------------------------------------------- wayland

impl App {
    fn draw(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured {
            return;
        }
        let (w, h) = (self.width, self.height);
        let Some(mut pix) = Pixmap::new(w, h) else {
            return;
        };
        self.draw_ui(&mut pix);
        let stride = w as i32 * 4;
        let Ok((buffer, canvas)) =
            self.pool
                .create_buffer(w as i32, h as i32, stride, wl_shm::Format::Argb8888)
        else {
            return;
        };
        // RGBA (premultiplied) -> BGRA
        for (dst, src) in canvas.as_chunks_mut::<4>().0.iter_mut().zip(pix.data().as_chunks::<4>().0) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
        let surface = self.window.wl_surface();
        surface.damage_buffer(0, 0, w as i32, h as i32);
        surface.frame(qh, surface.clone());
        if buffer.attach_to(surface).is_ok() {
            self.window.commit();
        }
        self.dirty = false;
    }

    fn on_pointer(&mut self, e: &PointerEvent) {
        let (x, y) = e.position;
        self.pointer_pos = (x, y);
        match e.kind {
            PointerEventKind::Motion { .. } => {
                if let Some((k, x0, _, w, _)) = self.drag {
                    self.apply(Hit::Slider(k, x0, w), x);
                }
                let hover = self.hits.iter().position(|(hx, hy, hw, hh, _)| {
                    x as f32 >= *hx && x as f32 <= hx + hw && y as f32 >= *hy && y as f32 <= hy + hh
                });
                if hover != self.hover {
                    self.hover = hover;
                }
            }
            PointerEventKind::Press { button: 0x110, .. } => {
                let hit = self
                    .hits
                    .iter()
                    .find(|(hx, hy, hw, hh, _)| {
                        x as f32 >= *hx
                            && x as f32 <= hx + hw
                            && y as f32 >= *hy
                            && y as f32 <= hy + hh
                    })
                    .map(|h| h.4.clone());
                if let Some(hit) = hit {
                    self.apply(hit, x);
                }
            }
            PointerEventKind::Release { .. } if self.drag.take().is_some() => self.save(),
            _ => {}
        }
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        if self.dirty {
            self.draw(qh);
        }
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }
    fn configure(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        self.width = configure.new_size.0.map(|v| v.get()).unwrap_or(self.width);
        self.height = configure.new_size.1.map(|v| v.get()).unwrap_or(self.height);
        self.configured = true;
        self.draw(qh);
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        cap: Capability,
    ) {
        if cap == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat.get_pointer(qh, &seat).ok();
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        cap: Capability,
    ) {
        if cap == Capability::Pointer {
            if let Some(p) = self.pointer.take() {
                p.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for e in events {
            if &e.surface == self.window.wl_surface() {
                self.on_pointer(e);
            }
        }
        if self.dirty {
            self.draw(qh);
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(App);
delegate_output!(App);
delegate_shm!(App);
delegate_seat!(App);
delegate_pointer!(App);
delegate_xdg_shell!(App);
delegate_xdg_window!(App);
delegate_registry!(App);

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let conn = Connection::connect_to_env()?;
    let (globals, queue) = registry_queue_init(&conn)?;
    let qh = queue.handle();
    let mut event_loop: EventLoop<App> = EventLoop::try_new()?;
    WaylandSource::new(conn.clone(), queue)
        .insert(event_loop.handle())
        .map_err(|e| format!("{e}"))?;

    let compositor = CompositorState::bind(&globals, &qh)?;
    let xdg = XdgShell::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;
    let surface = compositor.create_surface(&qh);
    let window = xdg.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title("System Settings");
    window.set_app_id("wayhoe-settings");
    window.set_min_size(Some((760, 520)));
    window.commit();

    let cfg = Config::load();
    let section = match std::env::args().nth(1).as_deref() {
        Some("wallpaper") => Section::Wallpaper,
        Some("dock") => Section::Dock,
        Some("displays") => Section::Displays,
        Some("keyboard") => Section::Keyboard,
        Some("about") => Section::About,
        Some("network") | Some("wifi") => Section::Network,
        Some("bluetooth") => Section::Bluetooth,
        Some("sound") => Section::Sound,
        Some("notifications") => Section::Notifications,
        Some("accessibility") => Section::Accessibility,
        _ => Section::Appearance,
    };
    let (w, h) = (900, 620);
    let mut app = App {
        registry: RegistryState::new(&globals),
        seat: SeatState::new(&globals, &qh),
        outputs_state: OutputState::new(&globals, &qh),
        pool: SlotPool::new((w * h * 4) as usize, &shm)?,
        shm,
        window,
        pointer: None,
        width: w,
        height: h,
        configured: false,
        dirty: true,
        exit: false,
        fonts: Fonts::load(),
        icons: shell::apps::IconTheme::new(&cfg.icon_theme),
        apps: shell::apps::load_apps(),
        cfg,
        section: Section::Appearance,
        hits: vec![],
        hover: None,
        drag: None,
        pointer_pos: (0.0, 0.0),
        wallpapers: vec![],
        outputs: vec![],
        about: vec![],
        rows: vec![],
        radio_on: false,
    };
    app.apply(Hit::Section(section), 0.0);
    while !app.exit {
        event_loop.dispatch(Duration::from_millis(100), &mut app)?;
        // keep the clock-ish bits fresh without busy redraws
        if app.dirty && app.configured {
            app.draw(&qh);
        }
    }
    Ok(())
}
