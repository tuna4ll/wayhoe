#![allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
//! Quick Look: `wayhoe-quicklook FILE...` previews images and text files (any
//! other file shows its icon, size and date). Space / Escape close it, ← / →
//! step through the files given.
#[path = "../shell/apps.rs"]
mod apps;
#[path = "../config.rs"]
mod config;
#[path = "../shell/draw.rs"]
mod draw;

use draw::{blit, fill_rrect, tiny_skia::Pixmap, Fonts, Rgba, Weight};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_output, delegate_registry, delegate_seat, delegate_shm, delegate_xdg_shell, delegate_xdg_window,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::EventLoop,
        calloop_wayland_source::WaylandSource,
        client::{
            globals::registry_queue_init,
            protocol::{wl_keyboard, wl_output, wl_seat, wl_shm, wl_surface},
            Connection, QueueHandle,
        },
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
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
use std::path::{Path, PathBuf};

const TEXT_EXT: &[&str] = &["txt", "md", "rs", "toml", "json", "yaml", "yml", "ini", "conf", "cfg", "log", "sh", "py", "js", "ts", "c", "h", "cpp", "hpp", "go", "java", "html", "css", "xml", "csv", "desktop", "lua", "fish", "zsh"];
const IMAGE_EXT: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff", "ico", "svg"];

enum Content {
    Image(Pixmap),
    Text(Vec<String>),
    Other { icon: Option<Pixmap>, info: String },
}

fn ext(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

fn human_size(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GB", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1u64 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.0} KB", n as f64 / 1024.0),
        n => format!("{n} bytes"),
    }
}

fn load(p: &Path, icons: &apps::IconTheme) -> Content {
    let e = ext(p);
    if e == "svg" {
        if let Some(pix) = apps::render_icon(p, 1024) {
            return Content::Image(pix);
        }
    } else if IMAGE_EXT.contains(&e.as_str()) {
        if let Ok(img) = image::open(p) {
            // previews never need more than a 2K image
            let img = if img.width() > 2560 || img.height() > 2560 { img.thumbnail(2560, 2560) } else { img };
            let rgba = img.to_rgba8();
            if let Some(pix) = apps::pixmap_from_rgba(rgba.as_raw(), rgba.width(), rgba.height()) {
                return Content::Image(pix);
            }
        }
    }
    let meta = std::fs::metadata(p).ok();
    let small = meta.as_ref().map(|m| m.is_file() && m.len() < 4 << 20).unwrap_or(false);
    if small && (TEXT_EXT.contains(&e.as_str()) || e.is_empty()) {
        if let Ok(s) = std::fs::read_to_string(p) {
            return Content::Text(s.lines().take(400).map(|l| l.replace('\t', "    ")).collect());
        }
    }
    let kind = if meta.as_ref().map(|m| m.is_dir()).unwrap_or(false) {
        "folder"
    } else if IMAGE_EXT.contains(&e.as_str()) {
        "image-x-generic"
    } else if ["mp4", "mkv", "webm", "mov", "avi"].contains(&e.as_str()) {
        "video-x-generic"
    } else if ["mp3", "flac", "ogg", "wav", "opus", "m4a"].contains(&e.as_str()) {
        "audio-x-generic"
    } else if e == "pdf" {
        "application-pdf"
    } else {
        "text-x-generic"
    };
    let modified = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%-d %B %Y at %H:%M").to_string())
        .unwrap_or_default();
    let size = meta.as_ref().map(|m| if m.is_dir() { "Folder".to_string() } else { human_size(m.len()) }).unwrap_or_default();
    Content::Other { icon: icons.load(&[kind, "unknown", "text-x-generic"], 256), info: format!("{size}  ·  Modified {modified}") }
}

struct App {
    registry: RegistryState,
    seat: SeatState,
    outputs_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    window: Window,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    width: u32,
    height: u32,
    configured: bool,
    exit: bool,
    dark: bool,
    fonts: Fonts,
    icons: apps::IconTheme,
    files: Vec<PathBuf>,
    index: usize,
    content: Content,
}

impl App {
    fn show(&mut self, i: usize) {
        self.index = i;
        let p = self.files[i].clone();
        self.content = load(&p, &self.icons);
        let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        self.window.set_title(if self.files.len() > 1 { format!("{name}  ({}/{})", i + 1, self.files.len()) } else { name });
    }

    fn draw(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured {
            return;
        }
        let (w, h) = (self.width, self.height);
        let Some(mut pix) = Pixmap::new(w, h) else { return };
        let (bg, fg, sub) = if self.dark {
            (Rgba::hex(0x1e1e20, 1.0), Rgba::hex(0xf5f5f7, 1.0), Rgba::hex(0x98989d, 1.0))
        } else {
            (Rgba::hex(0xf5f5f7, 1.0), Rgba::hex(0x1d1d1f, 1.0), Rgba::hex(0x6e6e73, 1.0))
        };
        fill_rrect(&mut pix, 0.0, 0.0, w as f32, h as f32, 0.0, bg);
        let (wf, hf) = (w as f32, h as f32);
        match &self.content {
            Content::Image(img) => {
                // fit, never upscale past 1:1
                let s = (wf / img.width() as f32).min(hf / img.height() as f32).min(1.0);
                let (iw, ih) = (img.width() as f32 * s, img.height() as f32 * s);
                blit(&mut pix, img, (wf - iw) / 2.0, (hf - ih) / 2.0, iw, ih, 1.0);
            }
            Content::Text(lines) => {
                let mut y = 28.0;
                for l in lines {
                    if y > hf {
                        break;
                    }
                    self.fonts.draw(&mut pix, l, 20.0, y, 13.0, Weight::Regular, fg);
                    y += 19.0;
                }
            }
            Content::Other { icon, info } => {
                if let Some(icon) = icon {
                    blit(&mut pix, icon, wf / 2.0 - 96.0, hf / 2.0 - 150.0, 192.0, 192.0, 1.0);
                }
                let name = self.files[self.index].file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let nw = self.fonts.width(&name, 20.0, Weight::Semibold);
                self.fonts.draw(&mut pix, &name, (wf - nw) / 2.0, hf / 2.0 + 80.0, 20.0, Weight::Semibold, fg);
                let iw = self.fonts.width(info, 13.0, Weight::Regular);
                self.fonts.draw(&mut pix, info, (wf - iw) / 2.0, hf / 2.0 + 106.0, 13.0, Weight::Regular, sub);
            }
        }
        let Ok((buffer, canvas)) = self.pool.create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888) else { return };
        for (dst, src) in canvas.as_chunks_mut::<4>().0.iter_mut().zip(pix.data().as_chunks::<4>().0) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
        let surface = self.window.wl_surface();
        surface.damage_buffer(0, 0, w as i32, h as i32);
        if buffer.attach_to(surface).is_ok() {
            self.window.commit();
        }
        let _ = qh;
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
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
    fn configure(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &Window, configure: WindowConfigure, _: u32) {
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
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat.get_keyboard(qh, &seat, None).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for App {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {}
    fn press_key(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, e: KeyEvent) {
        let n = self.files.len();
        match e.keysym {
            Keysym::space | Keysym::Escape => self.exit = true,
            Keysym::Right | Keysym::Down if n > 1 => {
                self.show((self.index + 1) % n);
                self.draw(qh);
            }
            Keysym::Left | Keysym::Up if n > 1 => {
                self.show((self.index + n - 1) % n);
                self.draw(qh);
            }
            _ => {}
        }
    }
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: Modifiers, _: u32) {}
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
delegate_keyboard!(App);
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
    let files: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
    if files.is_empty() {
        eprintln!("usage: wayhoe-quicklook FILE...");
        std::process::exit(2);
    }
    let conn = Connection::connect_to_env()?;
    let (globals, queue) = registry_queue_init(&conn)?;
    let qh = queue.handle();
    let mut event_loop: EventLoop<App> = EventLoop::try_new()?;
    WaylandSource::new(conn.clone(), queue).insert(event_loop.handle()).map_err(|e| format!("{e}"))?;
    let compositor = CompositorState::bind(&globals, &qh)?;
    let xdg = XdgShell::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;
    let window = xdg.create_window(compositor.create_surface(&qh), WindowDecorations::RequestServer, &qh);
    window.set_app_id("wayhoe-quicklook");
    window.set_min_size(Some((320, 240)));

    let cfg = config::Config::load();
    let icons = apps::IconTheme::new(&cfg.icon_theme);
    let content = load(&files[0], &icons);
    // open at the image's size (within reason), else a document-sized window
    let (w, h) = match &content {
        Content::Image(p) => {
            let s = (1200.0 / p.width() as f32).min(800.0 / p.height() as f32).min(1.0);
            (((p.width() as f32 * s) as u32).max(320), ((p.height() as f32 * s) as u32).max(240))
        }
        Content::Text(_) => (760, 680),
        Content::Other { .. } => (520, 420),
    };
    let mut app = App {
        registry: RegistryState::new(&globals),
        seat: SeatState::new(&globals, &qh),
        outputs_state: OutputState::new(&globals, &qh),
        pool: SlotPool::new((w * h * 4) as usize, &shm)?,
        shm,
        window,
        keyboard: None,
        width: w,
        height: h,
        configured: false,
        exit: false,
        dark: cfg.dark(),
        fonts: Fonts::load(),
        icons,
        files,
        index: 0,
        content,
    };
    app.show(0);
    app.window.commit();
    while !app.exit {
        event_loop.dispatch(std::time::Duration::from_millis(500), &mut app)?;
    }
    Ok(())
}
