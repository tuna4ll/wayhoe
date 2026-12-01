//! Control Center: Wi-Fi, Bluetooth, Do Not Disturb, Appearance, Sound, Display.
//! System state is read with the usual CLI tools (nmcli, bluetoothctl, wpctl,
//! brightnessctl) on a background thread; missing tools just hide the module.
use super::{
    contains,
    draw::{fill_circle, fill_rrect, stroke_path, tiny_skia::PathBuilder, Rgba, Weight},
    hash_of, GlassCtx, Layer, Resources, Theme,
};
use crate::render::WayhoeElement;
use smithay::{
    backend::renderer::gles::GlesRenderer,
    utils::{Logical, Point, Rectangle},
};
use std::{
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub wifi_on: Option<bool>,
    pub wifi_connected: bool,
    pub wifi_ssid: String,
    /// connected through a cable, not Wi-Fi
    pub wired: bool,
    pub bt_on: Option<bool>,
    pub volume: Option<f32>,
    pub muted: bool,
    pub brightness: Option<f32>,
    pub battery: Option<(u8, bool)>,
    pub media: Option<Media>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Media {
    pub player: String,
    pub title: String,
    pub artist: String,
    /// local file for the cover (file:// art URLs only)
    pub art: String,
    pub playing: bool,
}

/// MPRIS: the playing player, else the first one.
fn read_media() -> Option<Media> {
    use zbus::zvariant::OwnedValue;
    let conn = zbus::blocking::Connection::session().ok()?;
    let dbus = zbus::blocking::fdo::DBusProxy::new(&conn).ok()?;
    let mut best: Option<Media> = None;
    for name in dbus.list_names().ok()? {
        if !name.starts_with("org.mpris.MediaPlayer2.") {
            continue;
        }
        let proxy = zbus::blocking::Proxy::new(
            &conn,
            name.to_string(),
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2.Player",
        )
        .ok()?;
        let status: String = proxy.get_property("PlaybackStatus").unwrap_or_default();
        let meta: std::collections::HashMap<String, OwnedValue> =
            proxy.get_property("Metadata").unwrap_or_default();
        let s = |k: &str| {
            meta.get(k)
                .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
                .unwrap_or_default()
        };
        let artist = meta
            .get("xesam:artist")
            .and_then(|v| Vec::<String>::try_from(v.try_clone().ok()?).ok())
            .map(|a| a.join(", "))
            .unwrap_or_default();
        let m = Media {
            player: name.to_string(),
            title: s("xesam:title"),
            artist,
            art: s("mpris:artUrl")
                .strip_prefix("file://")
                .map(String::from)
                .unwrap_or_default(),
            playing: status == "Playing",
        };
        if m.title.is_empty() {
            continue;
        }
        if m.playing || best.is_none() {
            let playing = m.playing;
            best = Some(m);
            if playing {
                break;
            }
        }
    }
    best
}

/// Play/pause, next or previous on a player (blocking; run off-thread).
pub fn media_call(player: &str, method: &str) {
    if let Ok(conn) = zbus::blocking::Connection::session() {
        let _ = conn.call_method(
            Some(player),
            "/org/mpris/MediaPlayer2",
            Some("org.mpris.MediaPlayer2.Player"),
            method,
            &(),
        );
    }
}

/// Runs a status tool with a 2 s limit (bluetoothctl hangs without bluetoothd).
pub fn run_tool(cmd: &str, args: &[&str]) -> Option<String> {
    use std::io::Read;
    // C locale: the parsers below expect English tool output
    let mut child = Command::new(cmd)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait().ok()? {
            break st;
        }
        if start.elapsed() > Duration::from_secs(2) {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    status.success().then_some(out)
}

fn read_status() -> Status {
    let mut s = Status::default();
    if let Some(o) = run_tool("nmcli", &["-t", "-f", "WIFI", "radio"]) {
        s.wifi_on = Some(o.trim() == "enabled");
    }
    if let Some(o) = run_tool("nmcli", &["-t", "-f", "TYPE,STATE,CONNECTION", "device"]) {
        for l in o.lines() {
            let f: Vec<&str> = l.split(':').collect();
            if f.len() >= 3 && f[1] == "connected" && (f[0] == "wifi" || f[0] == "ethernet") {
                if f[0] == "wifi" || !s.wifi_connected {
                    s.wifi_ssid = f[2].to_string();
                    s.wired = f[0] == "ethernet";
                }
                s.wifi_connected = true;
            }
        }
    } else if let Some(iface) = std::fs::read_to_string("/proc/net/route").ok().as_deref().and_then(default_route) {
        // no NetworkManager: the interface of the default route
        s.wifi_connected = true;
        s.wired = !is_wireless(&iface);
        s.wifi_ssid = iface;
    }
    if let Some(o) = run_tool("bluetoothctl", &["show"]) {
        s.bt_on = o
            .lines()
            .find(|l| l.trim().starts_with("Powered:"))
            .map(|l| l.contains("yes"));
    }
    if let Some(o) = run_tool("wpctl", &["get-volume", "@DEFAULT_AUDIO_SINK@"]) {
        // "Volume: 0.45 [MUTED]"
        s.volume = o.split_whitespace().nth(1).and_then(|v| v.parse().ok());
        s.muted = o.contains("MUTED");
    }
    if let (Some(cur), Some(max)) = (run_tool("brightnessctl", &["g"]), run_tool("brightnessctl", &["m"])) {
        if let (Ok(c), Ok(m)) = (cur.trim().parse::<f32>(), max.trim().parse::<f32>()) {
            if m > 0.0
                && std::path::Path::new("/sys/class/backlight")
                    .read_dir()
                    .map(|mut d| d.next().is_some())
                    .unwrap_or(false)
            {
                s.brightness = Some(c / m);
            }
        }
    }
    s.media = read_media();
    if let Ok(rd) = std::fs::read_dir("/sys/class/power_supply") {
        for e in rd.flatten() {
            let p = e.path();
            if std::fs::read_to_string(p.join("type"))
                .map(|t| t.trim() == "Battery")
                .unwrap_or(false)
            {
                let cap = std::fs::read_to_string(p.join("capacity"))
                    .ok()
                    .and_then(|c| c.trim().parse().ok());
                let st = std::fs::read_to_string(p.join("status")).unwrap_or_default();
                if let Some(c) = cap {
                    s.battery = Some((c, st.trim() == "Charging" || st.trim() == "Full"));
                }
            }
        }
    }
    s
}

/// Interface of the default route in /proc/net/route.
fn default_route(table: &str) -> Option<String> {
    table.lines().skip(1).find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.len() > 1 && f[1] == "00000000").then(|| f[0].to_string())
    })
}

fn is_wireless(iface: &str) -> bool {
    iface.starts_with("wl") || std::path::Path::new("/sys/class/net").join(iface).join("wireless").exists()
}

/// Background poller; `poke()` forces a refresh soon.
#[derive(Clone)]
pub struct StatusPoller {
    pub status: Arc<Mutex<Status>>,
    /// set by `poke()`, waited on by the poller thread
    poke: Arc<(Mutex<bool>, std::sync::Condvar)>,
}

impl StatusPoller {
    pub fn start() -> Self {
        let status = Arc::new(Mutex::new(Status {
            wifi_connected: true,
            ..Default::default()
        }));
        let poke = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let (s2, p2) = (status.clone(), poke.clone());
        std::thread::Builder::new()
            .name("wayhoe-status".into())
            .spawn(move || loop {
                let st = read_status();
                *s2.lock().unwrap() = st;
                // every 10 s, or as soon as poked; asleep in between
                let (flag, wake) = &*p2;
                let poked = flag.lock().unwrap();
                let mut poked = wake.wait_timeout_while(poked, Duration::from_secs(10), |p| !*p).unwrap().0;
                *poked = false;
            })
            .ok();
        StatusPoller { status, poke }
    }

    pub fn get(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn poke(&self) {
        let (flag, wake) = &*self.poke;
        *flag.lock().unwrap() = true;
        wake.notify_one();
    }

    /// MPRIS command on the current player, then refresh.
    pub fn media(&self, method: &'static str) {
        let player = self.get().media.map(|m| m.player);
        let me = self.clone();
        std::thread::spawn(move || {
            match player {
                Some(p) => media_call(&p, method),
                // nothing known yet: ask every player
                None => {
                    if let Some(m) = read_media() {
                        media_call(&m.player, method);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(150));
            me.poke();
        });
    }

    /// Run a state-changing command off the main thread, then refresh.
    pub fn exec(&self, cmd: Vec<String>) {
        self.exec_seq(vec![cmd]);
    }

    /// Several commands one after another (each waits for the previous).
    pub fn exec_seq(&self, cmds: Vec<Vec<String>>) {
        if std::env::var_os("WAYHOE_DRY_RUN").is_some() {
            for c in &cmds {
                tracing::info!("dry run: {}", c.join(" "));
            }
            return;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            for cmd in cmds {
                if let Some((c, a)) = cmd.split_first() {
                    let _ = Command::new(c).args(a).status();
                }
            }
            me.poke();
        });
    }

    /// A command that reads a secret from stdin (kept off the command line).
    pub fn exec_stdin(&self, cmd: Vec<String>, input: String) {
        if std::env::var_os("WAYHOE_DRY_RUN").is_some() {
            tracing::info!("dry run: {} (with {} bytes on stdin)", cmd.join(" "), input.len());
            return;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            use std::io::Write;
            if let Some((c, a)) = cmd.split_first() {
                if let Ok(mut child) = Command::new(c).args(a).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).spawn() {
                    if let Some(mut si) = child.stdin.take() {
                        let _ = si.write_all(input.as_bytes());
                    }
                    let _ = child.wait();
                }
            }
            me.poke();
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Control {
    Wifi,
    Bluetooth,
    Dnd,
    Appearance,
    StageManager,
    Volume,
    Brightness,
    Media,
}

pub enum CcResult {
    None,
    ToggleDnd,
    SetDark(bool),
    ToggleStage,
}

pub const WIDTH: i32 = 320;
const PAD: i32 = 12;
const GAP: i32 = 10;
const TILE_R: f32 = 18.0;

pub struct ControlCenter {
    layer: Layer,
    pub rect: Rectangle<i32, Logical>,
    pub tiles: Vec<(Control, Rectangle<i32, Logical>)>,
    pub drag: Option<Control>,
    /// slider value shown while dragging, before the tool reports back
    pub pending: Option<(Control, f32)>,
    pub opened: Instant,
    last_set: Instant,
    /// Wi-Fi / Bluetooth / Sound list instead of the tiles
    pub detail: Option<super::cc_detail::Detail>,
    /// Stage Manager state, for its tile
    pub stage_on: bool,
}

impl ControlCenter {
    pub fn new(right: i32, top: i32, st: &Status) -> Self {
        let x = right - WIDTH - 8;
        let y = top + 6;
        let inner = WIDTH - PAD * 2;
        let half = (inner - GAP) / 2;
        let mut tiles = vec![];
        let mut cy = y + PAD;
        // connectivity tile (left, two rows) + DND / Appearance (right)
        let conn_h = 2 * 58 + GAP;
        tiles.push((
            Control::Wifi,
            Rectangle::new((x + PAD, cy).into(), (half, conn_h / 2).into()),
        ));
        tiles.push((
            Control::Bluetooth,
            Rectangle::new((x + PAD, cy + conn_h / 2).into(), (half, conn_h / 2).into()),
        ));
        tiles.push((
            Control::Dnd,
            Rectangle::new((x + PAD + half + GAP, cy).into(), (half, 58).into()),
        ));
        tiles.push((
            Control::Appearance,
            Rectangle::new(
                (x + PAD + half + GAP, cy + 58 + GAP).into(),
                (half, 58).into(),
            ),
        ));
        cy += conn_h + GAP;
        tiles.push((Control::StageManager, Rectangle::new((x + PAD, cy).into(), (half, 58).into())));
        cy += 58 + GAP;
        if st.brightness.is_some() {
            tiles.push((
                Control::Brightness,
                Rectangle::new((x + PAD, cy).into(), (inner, 62).into()),
            ));
            cy += 62 + GAP;
        }
        if st.volume.is_some() {
            tiles.push((
                Control::Volume,
                Rectangle::new((x + PAD, cy).into(), (inner, 62).into()),
            ));
            cy += 62 + GAP;
        }
        if st.media.is_some() {
            tiles.push((
                Control::Media,
                Rectangle::new((x + PAD, cy).into(), (inner, 76).into()),
            ));
            cy += 76 + GAP;
        }
        let h = cy - GAP + PAD - y;
        ControlCenter {
            layer: Layer::default(),
            rect: Rectangle::new((x, y).into(), (WIDTH, h).into()),
            tiles,
            drag: None,
            pending: None,
            opened: Instant::now(),
            last_set: Instant::now(),
            detail: None,
            stage_on: false,
        }
    }

    pub fn open_detail(&mut self, pane: super::cc_detail::Pane) {
        self.detail = Some(super::cc_detail::Detail::new(pane));
    }

    pub fn wants_keyboard(&self) -> bool {
        self.detail.as_ref().map(|d| d.password.is_some()).unwrap_or(false)
    }

    pub fn key(&mut self, sym: u32, text: Option<String>, poller: &StatusPoller) {
        if let Some(d) = &mut self.detail {
            d.key(sym, text, poller);
        }
    }

    fn press_detail(&mut self, p: Point<f64, Logical>, poller: &StatusPoller) {
        use super::cc_detail::Pane;
        let st = poller.get();
        let Some(d) = &mut self.detail else { return };
        if contains(d.toggle_rect(self.rect), p) && d.pane != Pane::Sound {
            let (cmd, on) = if d.pane == Pane::Wifi {
                let on = st.wifi_on.unwrap_or(false);
                (["nmcli", "radio", "wifi", if on { "off" } else { "on" }], on)
            } else {
                let on = st.bt_on.unwrap_or(false);
                (["bluetoothctl", "power", if on { "off" } else { "on" }, ""], on)
            };
            poller.exec(cmd.iter().filter(|s| !s.is_empty()).map(|s| s.to_string()).collect());
            let mut s = poller.status.lock().unwrap();
            if d.pane == Pane::Wifi { s.wifi_on = Some(!on) } else { s.bt_on = Some(!on) }
            return;
        }
        if contains(d.back_rect(self.rect), p) {
            self.detail = None;
            return;
        }
        if let Some((_, item)) = d.rows.iter().find(|(r, _)| contains(*r, p)).cloned() {
            d.click_row(&item, poller);
        }
    }

    fn tile_at(&self, p: Point<f64, Logical>) -> Option<(Control, Rectangle<i32, Logical>)> {
        self.tiles.iter().copied().find(|(_, r)| contains(*r, p))
    }

    fn slider_value(r: Rectangle<i32, Logical>, p: Point<f64, Logical>) -> f32 {
        ((p.x as f32 - (r.loc.x + 14) as f32) / (r.size.w - 28) as f32).clamp(0.0, 1.0)
    }

    pub fn press(&mut self, p: Point<f64, Logical>, poller: &StatusPoller, dark: bool) -> CcResult {
        if self.detail.is_some() {
            self.press_detail(p, poller);
            return CcResult::None;
        }
        let st = poller.get();
        let Some((c, r)) = self.tile_at(p) else {
            return CcResult::None;
        };
        // the label side of a tile (or a slider's title) opens its list
        let pane = match c {
            Control::Wifi if p.x as i32 > r.loc.x + 46 => Some(super::cc_detail::Pane::Wifi),
            Control::Bluetooth if p.x as i32 > r.loc.x + 46 => Some(super::cc_detail::Pane::Bluetooth),
            Control::Volume if (p.y as i32) < r.loc.y + 28 => Some(super::cc_detail::Pane::Sound),
            _ => None,
        };
        if let Some(pane) = pane {
            self.open_detail(pane);
            return CcResult::None;
        }
        match c {
            // a cable has nothing to switch off here
            Control::Wifi if st.wired => {}
            Control::Wifi => {
                let on = st.wifi_on.unwrap_or(false);
                poller.exec(
                    ["nmcli", "radio", "wifi", if on { "off" } else { "on" }]
                        .map(String::from)
                        .to_vec(),
                );
                *poller.status.lock().unwrap() = Status {
                    wifi_on: Some(!on),
                    ..st
                };
            }
            Control::Bluetooth => {
                let on = st.bt_on.unwrap_or(false);
                poller.exec(
                    ["bluetoothctl", "power", if on { "off" } else { "on" }]
                        .map(String::from)
                        .to_vec(),
                );
                *poller.status.lock().unwrap() = Status {
                    bt_on: Some(!on),
                    ..st
                };
            }
            Control::Dnd => return CcResult::ToggleDnd,
            Control::StageManager => return CcResult::ToggleStage,
            Control::Media => {
                // buttons sit at the right end: prev, play/pause, next
                let rx = p.x as i32 - (r.loc.x + r.size.w);
                match rx {
                    -114..=-80 => poller.media("Previous"),
                    -79..=-44 => poller.media("PlayPause"),
                    -43..=0 => poller.media("Next"),
                    _ => {}
                }
            }
            Control::Appearance => return CcResult::SetDark(!dark),
            Control::Volume | Control::Brightness => {
                self.drag = Some(c);
                self.set_slider(c, Self::slider_value(r, p), poller, true);
            }
        }
        CcResult::None
    }

    fn set_slider(&mut self, c: Control, v: f32, poller: &StatusPoller, force: bool) {
        self.pending = Some((c, v));
        // throttle the external tool while dragging
        if !force && self.last_set.elapsed() < Duration::from_millis(60) {
            return;
        }
        self.last_set = Instant::now();
        let pct = format!("{}%", (v * 100.0).round() as i32);
        match c {
            Control::Volume => poller.exec(vec![
                "wpctl".into(),
                "set-volume".into(),
                "@DEFAULT_AUDIO_SINK@".into(),
                pct,
            ]),
            Control::Brightness => poller.exec(vec!["brightnessctl".into(), "set".into(), pct]),
            _ => {}
        }
    }

    pub fn motion(&mut self, p: Point<f64, Logical>, poller: &StatusPoller) {
        if let Some(c) = self.drag {
            if let Some((_, r)) = self.tiles.iter().find(|(t, _)| *t == c).copied() {
                self.set_slider(c, Self::slider_value(r, p), poller, false);
            }
        }
    }

    pub fn release(&mut self, poller: &StatusPoller) {
        if let (Some(c), Some((_, v))) = (self.drag.take(), self.pending) {
            self.set_slider(c, v, poller, true);
        }
    }

    pub fn render(
        &mut self,
        r: &mut GlesRenderer,
        res: &Resources,
        theme: Theme,
        st: &Status,
        dnd: bool,
        glass: &GlassCtx,
        out: &mut Vec<WayhoeElement>,
    ) {
        // modules appear once the background poll found the tools
        let has = |c: Control| self.tiles.iter().any(|(t, _)| *t == c);
        if (st.volume.is_some() != has(Control::Volume)
            || st.brightness.is_some() != has(Control::Brightness)
            || st.media.is_some() != has(Control::Media))
            && self.drag.is_none()
        {
            let fresh = ControlCenter::new(
                self.rect.loc.x + self.rect.size.w + 8,
                self.rect.loc.y - 6,
                st,
            );
            self.tiles = fresh.tiles;
            self.rect = fresh.rect;
        }
        // drop the optimistic slider value once the tool reports something close
        if self.drag.is_none() {
            if let Some((c, v)) = self.pending {
                let real = if c == Control::Volume {
                    st.volume
                } else {
                    st.brightness
                };
                if real.map(|x| (x - v).abs() < 0.02).unwrap_or(true)
                    || self.last_set.elapsed() > Duration::from_secs(2)
                {
                    self.pending = None;
                }
            }
        }
        if let Some(d) = &mut self.detail {
            use super::cc_detail::Pane;
            d.tick();
            self.rect.size.h = d.height();
            let on = match d.pane {
                Pane::Wifi => Some(st.wifi_on.unwrap_or(false)),
                Pane::Bluetooth => Some(st.bt_on.unwrap_or(false)),
                Pane::Sound => None,
            };
            let key = hash_of((theme.dark, d.pane, d.items(), d.password.clone(), on, self.rect.size.h));
            let (rect, w) = (self.rect, self.rect.size.w as f32);
            self.layer.update(key, rect, |p| d.draw(p, res, theme, w, on, rect.loc));
            let t = super::ease_out(self.opened.elapsed().as_secs_f32() / 0.18);
            if let Some(e) = self.layer.element(r, t) {
                out.push(e);
            }
            let mut style = theme.panel_glass(26.0);
            style.alpha = t;
            out.push(glass.panel(self.rect, &style));
            out.push(glass.shadow(self.rect, 26.0, t));
            return;
        }
        let pending = self.pending;
        let stage_on = self.stage_on;
        let key = hash_of((
            stage_on,
            theme.dark,
            format!("{st:?}"),
            dnd,
            pending.map(|(c, v)| (c, (v * 200.0) as i32)),
        ));
        let tiles = self.tiles.clone();
        let origin = self.rect.loc;
        self.layer.update(key, self.rect, |p| {
            let f = &res.fonts;
            for (c, t) in &tiles {
                let (x, y, w, h) = (
                    (t.loc.x - origin.x) as f32,
                    (t.loc.y - origin.y) as f32,
                    t.size.w as f32,
                    t.size.h as f32,
                );
                if !matches!(c, Control::Bluetooth) {
                    let th = if *c == Control::Wifi { h * 2.0 } else { h };
                    fill_rrect(p, x, y, w, th, TILE_R, theme.tile());
                }
                if let (Control::Media, Some(m)) = (c, &st.media) {
                    let art = (!m.art.is_empty())
                        .then(|| super::apps::render_icon(std::path::Path::new(&m.art), 96))
                        .flatten();
                    match art {
                        Some(a) => super::draw::blit(p, &a, x + 12.0, y + 12.0, 52.0, 52.0, 1.0),
                        None => {
                            fill_rrect(p, x + 12.0, y + 12.0, 52.0, 52.0, 10.0, theme.separator());
                            // eighth note
                            let g = theme.secondary();
                            fill_circle(p, x + 34.0, y + 46.0, 5.0, g);
                            fill_rrect(p, x + 37.5, y + 24.0, 2.0, 22.0, 1.0, g);
                            fill_rrect(p, x + 37.5, y + 24.0, 9.0, 3.0, 1.0, g);
                        }
                    }
                    let tw = w - 76.0 - 124.0;
                    f.draw(
                        p,
                        &f.ellipsize(&m.title, 13.0, Weight::Semibold, tw),
                        x + 76.0,
                        y + 34.0,
                        13.0,
                        Weight::Semibold,
                        theme.label(),
                    );
                    f.draw(
                        p,
                        &f.ellipsize(&m.artist, 12.0, Weight::Regular, tw),
                        x + 76.0,
                        y + 51.0,
                        12.0,
                        Weight::Regular,
                        theme.secondary(),
                    );
                    let g = theme.label();
                    let (bx, by) = (x + w - 97.0, y + h / 2.0);
                    // previous / play-pause / next
                    tri(p, bx + 2.0, by, -1.0, g);
                    tri(p, bx - 5.0, by, -1.0, g);
                    if m.playing {
                        fill_rrect(p, bx + 30.0, by - 7.0, 4.0, 14.0, 1.0, g);
                        fill_rrect(p, bx + 38.0, by - 7.0, 4.0, 14.0, 1.0, g);
                    } else {
                        tri(p, bx + 33.0, by, 1.0, g);
                    }
                    tri(p, bx + 70.0, by, 1.0, g);
                    tri(p, bx + 77.0, by, 1.0, g);
                    continue;
                }
                let (on, label, sub) = match c {
                    Control::Wifi if st.wired => (true, "Ethernet", st.wifi_ssid.clone()),
                    Control::Wifi => (
                        st.wifi_on.unwrap_or(st.wifi_connected),
                        "Wi-Fi",
                        if st.wifi_on == Some(false) {
                            "Off".to_string()
                        } else if st.wifi_ssid.is_empty() {
                            "Not Connected".into()
                        } else {
                            st.wifi_ssid.clone()
                        },
                    ),
                    Control::Bluetooth => (
                        st.bt_on.unwrap_or(false),
                        "Bluetooth",
                        match st.bt_on {
                            Some(true) => "On",
                            Some(false) => "Off",
                            None => "Unavailable",
                        }
                        .into(),
                    ),
                    Control::Dnd => (
                        dnd,
                        "Focus",
                        if dnd { "Do Not Disturb" } else { "Off" }.into(),
                    ),
                    Control::Appearance => (
                        theme.dark,
                        "Appearance",
                        if theme.dark { "Dark" } else { "Light" }.into(),
                    ),
                    Control::StageManager => (stage_on, "Stage Manager", if stage_on { "On" } else { "Off" }.into()),
                    Control::Media => continue,
                    Control::Volume | Control::Brightness => {
                        let v = pending.filter(|(pc, _)| pc == c).map(|(_, v)| v).unwrap_or(
                            if *c == Control::Volume {
                                if st.muted {
                                    0.0
                                } else {
                                    st.volume.unwrap_or(0.0).min(1.0)
                                }
                            } else {
                                st.brightness.unwrap_or(0.0)
                            },
                        );
                        let name = if *c == Control::Volume {
                            "Sound"
                        } else {
                            "Display"
                        };
                        f.draw(
                            p,
                            name,
                            x + 14.0,
                            y + 20.0,
                            13.0,
                            Weight::Semibold,
                            theme.label(),
                        );
                        let (sx, sy, sw, sh) = (x + 14.0, y + 30.0, w - 28.0, 22.0);
                        let track = if theme.dark {
                            Rgba::hex(0xffffff, 0.16)
                        } else {
                            Rgba::hex(0x000000, 0.10)
                        };
                        fill_rrect(p, sx, sy, sw, sh, sh / 2.0, track);
                        let fw = (sw * v).max(sh);
                        fill_rrect(p, sx, sy, fw, sh, sh / 2.0, Rgba::hex(0xffffff, 0.95));
                        // glyph on the track
                        let gc = Rgba::hex(0x000000, 0.45);
                        if *c == Control::Volume {
                            draw_speaker(p, sx + 11.0, sy + sh / 2.0, gc);
                        } else {
                            draw_sun(p, sx + 11.0, sy + sh / 2.0, gc);
                        }
                        continue;
                    }
                };
                // circular toggle + labels
                let (cx, cy) = (x + 28.0, y + h / 2.0);
                let col = if on {
                    theme.accent()
                } else if theme.dark {
                    Rgba::hex(0xffffff, 0.16)
                } else {
                    Rgba::hex(0x000000, 0.09)
                };
                fill_circle(p, cx, cy, 15.0, col);
                let gc = if on {
                    Rgba::hex(0xffffff, 1.0)
                } else {
                    theme.label()
                };
                match c {
                    Control::Wifi if st.wired => super::draw::network_glyph(p, cx, cy, 15.0, gc),
                    Control::Wifi => draw_wifi_glyph(p, cx, cy + 5.0, gc),
                    Control::Bluetooth => draw_bt_glyph(p, cx, cy, gc),
                    Control::Dnd => draw_moon(p, cx, cy, gc, col),
                    Control::StageManager => {
                        // a big window with a strip of small ones on the left
                        fill_rrect(p, cx - 3.0, cy - 6.0, 10.0, 12.0, 2.0, gc);
                        for i in 0..3 {
                            fill_rrect(p, cx - 9.0, cy - 6.0 + i as f32 * 4.5, 4.0, 3.0, 1.0, gc);
                        }
                    }
                    _ => draw_appearance(p, cx, cy, gc),
                }
                f.draw(
                    p,
                    label,
                    x + 52.0,
                    cy - 2.0,
                    13.0,
                    Weight::Semibold,
                    theme.label(),
                );
                let sub = f.ellipsize(&sub, 11.0, Weight::Regular, w - 60.0);
                f.draw(
                    p,
                    &sub,
                    x + 52.0,
                    cy + 12.0,
                    11.0,
                    Weight::Regular,
                    theme.secondary(),
                );
            }
        });
        let t = super::ease_out(self.opened.elapsed().as_secs_f32() / 0.18);
        if let Some(e) = self.layer.element(r, t) {
            out.push(e);
        }
        let mut style = theme.panel_glass(26.0);
        style.alpha = t;
        out.push(glass.panel(self.rect, &style));
        out.push(glass.shadow(self.rect, 26.0, t));
    }

    pub fn animating(&self) -> bool {
        self.opened.elapsed().as_secs_f32() < 0.2
    }
}

/// Small play-style triangle pointing left (-1) or right (+1).
fn tri(p: &mut resvg::tiny_skia::Pixmap, x: f32, cy: f32, dir: f32, c: Rgba) {
    let mut pb = PathBuilder::new();
    pb.move_to(x - 6.0 * dir, cy - 7.0);
    pb.line_to(x + 6.0 * dir, cy);
    pb.line_to(x - 6.0 * dir, cy + 7.0);
    pb.close();
    if let Some(path) = pb.finish() {
        p.fill_path(
            &path,
            &c.paint(),
            resvg::tiny_skia::FillRule::Winding,
            super::draw::xf(),
            None,
        );
    }
}

fn draw_wifi_glyph(p: &mut resvg::tiny_skia::Pixmap, cx: f32, by: f32, c: Rgba) {
    for r in [5.5f32, 9.5] {
        let mut pb = PathBuilder::new();
        for s in 0..=12 {
            let a = std::f32::consts::PI * (1.25 + 0.5 * s as f32 / 12.0);
            let (x, y) = (cx + r * a.cos(), by + r * a.sin());
            if s == 0 {
                pb.move_to(x, y)
            } else {
                pb.line_to(x, y)
            }
        }
        if let Some(path) = pb.finish() {
            stroke_path(p, &path, 2.0, c);
        }
    }
    fill_circle(p, cx, by - 1.5, 1.8, c);
}

fn draw_bt_glyph(p: &mut resvg::tiny_skia::Pixmap, cx: f32, cy: f32, c: Rgba) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - 4.0, cy - 3.5);
    pb.line_to(cx + 4.0, cy + 3.5);
    pb.line_to(cx, cy + 7.0);
    pb.line_to(cx, cy - 7.0);
    pb.line_to(cx + 4.0, cy - 3.5);
    pb.line_to(cx - 4.0, cy + 3.5);
    if let Some(path) = pb.finish() {
        stroke_path(p, &path, 1.6, c);
    }
}

fn draw_moon(p: &mut resvg::tiny_skia::Pixmap, cx: f32, cy: f32, c: Rgba, bg: Rgba) {
    fill_circle(p, cx, cy, 6.5, c);
    fill_circle(p, cx + 3.5, cy - 2.5, 5.5, bg);
}

fn draw_appearance(p: &mut resvg::tiny_skia::Pixmap, cx: f32, cy: f32, c: Rgba) {
    let mut ring = PathBuilder::new();
    ring.push_circle(cx, cy, 6.5);
    if let Some(path) = ring.finish() {
        stroke_path(p, &path, 1.6, c);
    }
    // filled left half
    let mut pb = PathBuilder::new();
    pb.move_to(cx, cy - 6.5);
    pb.cubic_to(cx - 8.7, cy - 6.5, cx - 8.7, cy + 6.5, cx, cy + 6.5);
    pb.close();
    if let Some(path) = pb.finish() {
        p.fill_path(
            &path,
            &c.paint(),
            resvg::tiny_skia::FillRule::Winding,
            super::draw::xf(),
            None,
        );
    }
}

fn draw_speaker(p: &mut resvg::tiny_skia::Pixmap, cx: f32, cy: f32, c: Rgba) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - 5.0, cy - 2.0);
    pb.line_to(cx - 2.5, cy - 2.0);
    pb.line_to(cx + 1.0, cy - 5.0);
    pb.line_to(cx + 1.0, cy + 5.0);
    pb.line_to(cx - 2.5, cy + 2.0);
    pb.line_to(cx - 5.0, cy + 2.0);
    pb.close();
    if let Some(path) = pb.finish() {
        p.fill_path(
            &path,
            &c.paint(),
            resvg::tiny_skia::FillRule::Winding,
            super::draw::xf(),
            None,
        );
    }
}

fn draw_sun(p: &mut resvg::tiny_skia::Pixmap, cx: f32, cy: f32, c: Rgba) {
    fill_circle(p, cx, cy, 3.0, c);
    for i in 0..8 {
        let a = i as f32 * std::f32::consts::FRAC_PI_4;
        super::draw::line(
            p,
            cx + 4.8 * a.cos(),
            cy + 4.8 * a.sin(),
            cx + 6.5 * a.cos(),
            cy + 6.5 * a.sin(),
            1.3,
            c,
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_route_interface() {
        let table = "Iface\tDestination\tGateway \tFlags\n\
                     eth0\t0002A8C0\t00000000\t0001\n\
                     eth0\t00000000\t0102A8C0\t0003\n";
        assert_eq!(super::default_route(table).as_deref(), Some("eth0"));
        assert_eq!(super::default_route("Iface\tDestination\n"), None);
        assert!(super::is_wireless("wlan0"));
    }
}
