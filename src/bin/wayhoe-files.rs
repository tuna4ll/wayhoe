#![allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
//! Wayhoe Files: a Finder-style file manager. Sidebar with the XDG folders,
//! icon and list views, image thumbnails, back/forward, drag files onto a
//! folder to move them, Space for Quick Look, Super+Backspace to the Trash.
#[path = "../shell/apps.rs"]
mod apps;
#[path = "../config.rs"]
mod config;
#[path = "../shell/draw.rs"]
mod draw;

use draw::{blit, fill_circle, fill_rrect, line, stroke_rrect, tiny_skia::Pixmap, Fonts, Rgba, Weight};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_output, delegate_pointer, delegate_registry, delegate_seat, delegate_shm, delegate_xdg_shell, delegate_xdg_window,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::EventLoop,
        calloop_wayland_source::WaylandSource,
        client::{
            globals::registry_queue_init,
            protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
            Connection, QueueHandle,
        },
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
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
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, mpsc, Arc, Mutex},
    time::{Instant, SystemTime},
};

const SIDEBAR: f32 = 190.0;
const TOOLBAR: f32 = 48.0;
const CELL_W: f32 = 104.0;
const CELL_H: f32 = 104.0;
const ICON: f32 = 64.0;
const ROW_H: f32 = 26.0;
const LIST_HEAD: f32 = 26.0;

const IMAGE_EXT: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff", "ico", "svg"];

#[derive(Clone, Debug)]
struct Entry {
    path: PathBuf,
    name: String,
    dir: bool,
    size: u64,
    modified: Option<SystemTime>,
}

fn ext(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

/// Icon names (best first) and the "Kind" column text.
fn kind(e: &Entry, sidebar: &[(String, PathBuf, &'static str)]) -> (Vec<&'static str>, &'static str) {
    if e.dir {
        let special = sidebar.iter().find(|(_, p, _)| *p == e.path).map(|s| s.2);
        return (special.into_iter().chain(["folder"]).collect(), "Folder");
    }
    match ext(&e.path).as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "ico" | "svg" => (vec!["image-x-generic"], "Image"),
        "mp4" | "mkv" | "webm" | "mov" | "avi" => (vec!["video-x-generic"], "Movie"),
        "mp3" | "flac" | "ogg" | "wav" | "opus" | "m4a" => (vec!["audio-x-generic"], "Audio"),
        "pdf" => (vec!["application-pdf", "x-office-document"], "PDF Document"),
        "zip" | "tar" | "gz" | "xz" | "zst" | "7z" | "rar" | "bz2" => (vec!["package-x-generic", "application-x-archive"], "Archive"),
        "txt" | "md" | "log" => (vec!["text-x-generic"], "Plain Text"),
        "rs" | "py" | "js" | "ts" | "c" | "h" | "cpp" | "go" | "java" | "sh" | "toml" | "json" | "yaml" | "yml" | "html" | "css" => (vec!["text-x-script", "text-x-generic"], "Source Code"),
        "doc" | "docx" | "odt" => (vec!["x-office-document"], "Document"),
        "xls" | "xlsx" | "ods" => (vec!["x-office-spreadsheet"], "Spreadsheet"),
        "ppt" | "pptx" | "odp" => (vec!["x-office-presentation"], "Presentation"),
        "desktop" | "appimage" => (vec!["application-x-executable"], "Application"),
        _ => (vec!["text-x-generic", "unknown"], "Document"),
    }
}

fn human_size(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GB", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1u64 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.0} KB", n as f64 / 1024.0),
        n => format!("{n} bytes"),
    }
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
}

fn trash_dir() -> PathBuf {
    std::env::var("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".local/share")).join("Trash")
}

/// XDG user directory from ~/.config/user-dirs.dirs.
fn user_dir(key: &str) -> Option<PathBuf> {
    let cfg = std::env::var("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".config"));
    let s = std::fs::read_to_string(cfg.join("user-dirs.dirs")).ok()?;
    let v = s.lines().find(|l| l.starts_with(&format!("XDG_{key}_DIR=")))?.split_once('=')?.1.trim_matches('"').replace("$HOME", &home().to_string_lossy());
    let p = PathBuf::from(v);
    (p != home() && p.is_dir()).then_some(p)
}

fn sidebar_items() -> Vec<(String, PathBuf, &'static str)> {
    let mut v = vec![("Home".to_string(), home(), "user-home")];
    for (key, label, icon) in [
        ("DESKTOP", "Desktop", "user-desktop"),
        ("DOCUMENTS", "Documents", "folder-documents"),
        ("DOWNLOAD", "Downloads", "folder-download"),
        ("PICTURES", "Pictures", "folder-pictures"),
        ("MUSIC", "Music", "folder-music"),
        ("VIDEOS", "Movies", "folder-videos"),
    ] {
        if let Some(p) = user_dir(key) {
            v.push((label.to_string(), p, icon));
        }
    }
    let t = trash_dir().join("files");
    v.push(("Trash".into(), t, "user-trash"));
    v
}

fn read_dir(dir: &Path, hidden: bool) -> Vec<Entry> {
    let mut v: Vec<Entry> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    if !hidden && name.starts_with('.') {
                        return None;
                    }
                    let path = e.path();
                    let meta = std::fs::metadata(&path).ok();
                    Some(Entry {
                        dir: meta.as_ref().map(|m| m.is_dir()).unwrap_or(false),
                        size: meta.as_ref().map(|m| m.len()).unwrap_or(0),
                        modified: meta.and_then(|m| m.modified().ok()),
                        path,
                        name,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    v
}

/// Percent-encodes a path for a .trashinfo file.
fn encode_path(p: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    p.as_os_str()
        .as_bytes()
        .iter()
        .map(|&b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// freedesktop.org Trash: moves `p` into the trash with its .trashinfo. Never
/// copies across filesystems (a failed rename leaves the file where it is).
fn trash(p: &Path) -> std::io::Result<()> {
    let t = trash_dir();
    std::fs::create_dir_all(t.join("files"))?;
    std::fs::create_dir_all(t.join("info"))?;
    let base = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
    let mut name = base.clone();
    let mut n = 1;
    while t.join("files").join(&name).exists() || t.join("info").join(format!("{name}.trashinfo")).exists() {
        n += 1;
        name = format!("{base} {n}");
    }
    let abs = std::fs::canonicalize(p)?;
    let info = format!("[Trash Info]\nPath={}\nDeletionDate={}\n", encode_path(&abs), chrono::Local::now().format("%Y-%m-%dT%H:%M:%S"));
    let info_path = t.join("info").join(format!("{name}.trashinfo"));
    std::fs::write(&info_path, info)?;
    if let Err(e) = std::fs::rename(p, t.join("files").join(&name)) {
        let _ = std::fs::remove_file(info_path);
        return Err(e);
    }
    Ok(())
}

/// Moves `src` into `dir`; refuses to overwrite or to move a folder into itself.
fn move_into(src: &Path, dir: &Path) -> std::io::Result<()> {
    let name = src.file_name().ok_or_else(|| std::io::Error::other("no name"))?;
    let dst = dir.join(name);
    if dst.exists() {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "exists"));
    }
    if dir.starts_with(src) {
        return Err(std::io::Error::other("into itself"));
    }
    std::fs::rename(src, dst)
}

/// A free name in `dir` for `name`: "name", "name copy", "name copy 2"…
fn free_name(dir: &Path, name: &std::ffi::OsStr, copy: bool) -> PathBuf {
    let first = dir.join(name);
    if !copy && !first.exists() {
        return first;
    }
    let p = Path::new(name);
    let (stem, ext) = match (p.file_stem(), p.extension()) {
        (Some(s), Some(e)) if !first.is_dir() => (s.to_string_lossy().to_string(), format!(".{}", e.to_string_lossy())),
        _ => (name.to_string_lossy().to_string(), String::new()),
    };
    (1..)
        .map(|n| dir.join(if n == 1 { format!("{stem} copy{ext}") } else { format!("{stem} copy {n}{ext}") }))
        .find(|c| !c.exists())
        .unwrap()
}

/// Recursive copy that never overwrites (symlinks are copied as links).
fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(src)?;
    if dst.exists() {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "exists"));
    }
    if meta.file_type().is_symlink() {
        std::os::unix::fs::symlink(std::fs::read_link(src)?, dst)
    } else if meta.is_dir() {
        std::fs::create_dir(dst)?;
        for e in std::fs::read_dir(src)? {
            let e = e?;
            copy_tree(&e.path(), &dst.join(e.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(src, dst).map(|_| ())
    }
}

/// Copies `src` into `dir` ("copy" names when the name is taken or it's the same folder).
fn copy_into(src: &Path, dir: &Path) -> std::io::Result<PathBuf> {
    let name = src.file_name().ok_or_else(|| std::io::Error::other("no name"))?;
    if dir.starts_with(src) {
        return Err(std::io::Error::other("into itself"));
    }
    let dst = free_name(dir, name, src.parent() == Some(dir));
    copy_tree(src, &dst)?;
    Ok(dst)
}

/// Renames within the folder; refuses empty names, slashes and taken names.
fn rename_to(src: &Path, new_name: &str) -> std::io::Result<PathBuf> {
    let n = new_name.trim();
    if n.is_empty() || n.contains('/') || n == "." || n == ".." {
        return Err(std::io::Error::other("bad name"));
    }
    let dst = src.with_file_name(n);
    if dst == src {
        return Ok(dst);
    }
    if dst.exists() {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "exists"));
    }
    std::fs::rename(src, &dst)?;
    Ok(dst)
}

fn spawn(cmd: &str, args: &[&Path]) {
    if std::env::var_os("WAYHOE_DRY_RUN").is_some() {
        eprintln!("dry run: {cmd} {args:?}");
        return;
    }
    let _ = std::process::Command::new(cmd).args(args).spawn();
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    Icons,
    List,
}

#[derive(Clone)]
enum Hit {
    Side(usize),
    Item(usize),
    Back,
    Forward,
    View(View),
}

struct Thumbs {
    done: Arc<Mutex<HashMap<PathBuf, Option<Pixmap>>>>,
    queued: std::collections::HashSet<PathBuf>,
    tx: mpsc::Sender<PathBuf>,
    fresh: Arc<AtomicBool>,
}

impl Thumbs {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel::<PathBuf>();
        let done: Arc<Mutex<HashMap<PathBuf, Option<Pixmap>>>> = Default::default();
        let fresh = Arc::new(AtomicBool::new(false));
        let (d2, f2) = (done.clone(), fresh.clone());
        std::thread::spawn(move || {
            for p in rx {
                let pix = if ext(&p) == "svg" {
                    apps::render_icon(&p, 128)
                } else {
                    std::fs::metadata(&p)
                        .ok()
                        .filter(|m| m.len() < 40 << 20)
                        .and_then(|_| image::open(&p).ok())
                        .map(|i| i.thumbnail(128, 128).to_rgba8())
                        .and_then(|i| apps::pixmap_from_rgba(i.as_raw(), i.width(), i.height()))
                };
                d2.lock().unwrap().insert(p, pix);
                f2.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });
        Thumbs { done, queued: Default::default(), tx, fresh }
    }

    fn get(&mut self, p: &Path) -> Option<Pixmap> {
        if let Some(v) = self.done.lock().unwrap().get(p) {
            return v.clone();
        }
        if self.queued.insert(p.to_path_buf()) {
            let _ = self.tx.send(p.to_path_buf());
        }
        None
    }
}

struct App {
    registry: RegistryState,
    seat: SeatState,
    outputs_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    window: Window,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    width: u32,
    height: u32,
    configured: bool,
    dirty: bool,
    exit: bool,
    dark: bool,
    fonts: Fonts,
    icons: apps::IconTheme,
    icon_cache: HashMap<(&'static str, u32), Option<Pixmap>>,
    thumbs: Thumbs,
    sidebar: Vec<(String, PathBuf, &'static str)>,

    dir: PathBuf,
    entries: Vec<Entry>,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    view: View,
    hidden: bool,
    scroll: f32,
    selected: Vec<usize>,
    anchor: Option<usize>,
    mods: Modifiers,
    pos: (f32, f32),
    hits: Vec<(f32, f32, f32, f32, Hit)>,
    last_click: Option<(Instant, usize)>,
    /// pressed on a selected item at this spot; becomes a drag after a few pixels
    press: Option<(f32, f32)>,
    dragging: bool,
    status: String,
    /// paths on the app's clipboard and whether they were cut
    clipboard: Option<(Vec<PathBuf>, bool)>,
    /// rename (entry index) or search text being typed
    edit: Option<Edit>,
    /// current folder filter
    search: String,
    menu: Option<CtxMenu>,
    /// copies running in the background
    busy: Arc<std::sync::atomic::AtomicUsize>,
    done: Arc<AtomicBool>,
}

#[derive(Clone)]
enum Edit {
    Rename(usize, String),
    Search(String),
}

#[derive(Clone, Copy, PartialEq)]
enum Cmd {
    Open,
    QuickLook,
    Rename,
    Duplicate,
    Copy,
    Cut,
    Paste,
    Trash,
    NewFolder,
    Hidden,
    Icons,
    List,
}

struct CtxMenu {
    x: f32,
    y: f32,
    items: Vec<(&'static str, Option<Cmd>)>,
}

impl CtxMenu {
    const W: f32 = 210.0;
    const ROW: f32 = 26.0;

    fn height(&self) -> f32 {
        self.items.iter().map(|(_, c)| if c.is_some() { Self::ROW } else { 9.0 }).sum::<f32>() + 10.0
    }

    fn at(&self, px: f32, py: f32) -> Option<Cmd> {
        if px < self.x || px > self.x + Self::W {
            return None;
        }
        let mut y = self.y + 5.0;
        for (_, c) in &self.items {
            let h = if c.is_some() { Self::ROW } else { 9.0 };
            if py >= y && py < y + h {
                return *c;
            }
            y += h;
        }
        None
    }
}

impl App {
    fn go(&mut self, dir: PathBuf, record: bool) {
        if record && dir != self.dir {
            self.back.push(self.dir.clone());
            self.forward.clear();
        }
        self.dir = dir;
        self.search.clear();
        self.edit = None;
        self.reload();
        self.scroll = 0.0;
        self.selected.clear();
        self.anchor = None;
        let title = self.sidebar.iter().find(|s| s.1 == self.dir).map(|s| s.0.clone()).unwrap_or_else(|| self.dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "/".into()));
        self.window.set_title(title);
    }

    fn reload(&mut self) {
        self.entries = read_dir(&self.dir, self.hidden);
        if !self.search.is_empty() {
            let q = self.search.to_lowercase();
            self.entries.retain(|e| e.name.to_lowercase().contains(&q));
        }
        self.selected.retain(|&i| i < self.entries.len());
        self.dirty = true;
    }

    fn open(&mut self, i: usize) {
        let Some(e) = self.entries.get(i).cloned() else { return };
        if e.dir {
            self.go(e.path, true);
        } else {
            spawn("xdg-open", &[&e.path]);
        }
    }

    fn quick_look(&self) {
        let paths: Vec<&Path> = self.selected.iter().filter_map(|&i| self.entries.get(i)).map(|e| e.path.as_path()).collect();
        if !paths.is_empty() {
            let me = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("wayhoe-quicklook"))).filter(|p| p.exists());
            let ql = me.map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|| "wayhoe-quicklook".into());
            spawn(&ql, &paths);
        }
    }

    fn trash_selected(&mut self) {
        let paths: Vec<PathBuf> = self.selected.iter().filter_map(|&i| self.entries.get(i)).map(|e| e.path.clone()).collect();
        let failed = paths.iter().filter(|p| trash(p).is_err()).count();
        self.status = if failed > 0 { format!("{failed} item(s) could not be moved to the Trash") } else { String::new() };
        self.selected.clear();
        self.reload();
    }

    fn move_selected(&mut self, dir: &Path) {
        let paths: Vec<PathBuf> = self.selected.iter().filter_map(|&i| self.entries.get(i)).map(|e| e.path.clone()).collect();
        let failed = paths.iter().filter(|p| p.as_path() != dir && move_into(p, dir).is_err()).count();
        self.status = if failed > 0 { format!("{failed} item(s) were not moved (name taken or not allowed)") } else { String::new() };
        self.selected.clear();
        self.reload();
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        self.selected.iter().filter_map(|&i| self.entries.get(i)).map(|e| e.path.clone()).collect()
    }

    /// Copies in the background; the folder reloads when they finish.
    fn copy_paths(&mut self, paths: Vec<PathBuf>, dir: PathBuf) {
        let (busy, done) = (self.busy.clone(), self.done.clone());
        busy.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.status = format!("Copying {} item(s)…", paths.len());
        std::thread::spawn(move || {
            let failed = paths.iter().filter(|p| copy_into(p, &dir).is_err()).count();
            if failed > 0 {
                eprintln!("{failed} item(s) could not be copied");
            }
            busy.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            done.store(true, std::sync::atomic::Ordering::Relaxed);
        });
    }

    fn run(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Open => {
                if let Some(&i) = self.selected.first() {
                    self.open(i);
                }
            }
            Cmd::QuickLook => self.quick_look(),
            Cmd::Rename => {
                if let Some(&i) = self.selected.last() {
                    let name = self.entries[i].name.clone();
                    self.edit = Some(Edit::Rename(i, name));
                }
            }
            Cmd::Duplicate => {
                let p = self.selected_paths();
                let d = self.dir.clone();
                self.copy_paths(p, d);
            }
            Cmd::Copy | Cmd::Cut => {
                let p = self.selected_paths();
                if !p.is_empty() {
                    self.status = format!("{} item(s) {}", p.len(), if cmd == Cmd::Cut { "cut" } else { "copied" });
                    self.clipboard = Some((p, cmd == Cmd::Cut));
                }
            }
            Cmd::Paste => match self.clipboard.take() {
                Some((paths, true)) => {
                    // a cut moves once, then the clipboard is empty
                    let dir = self.dir.clone();
                    let failed = paths.iter().filter(|p| p.parent() != Some(dir.as_path()) && move_into(p, &dir).is_err()).count();
                    self.status = if failed > 0 { format!("{failed} item(s) were not moved") } else { String::new() };
                    self.reload();
                }
                Some((paths, false)) => {
                    self.clipboard = Some((paths.clone(), false));
                    let d = self.dir.clone();
                    self.copy_paths(paths, d);
                }
                None => {}
            },
            Cmd::Trash => self.trash_selected(),
            Cmd::NewFolder => self.new_folder(),
            Cmd::Hidden => {
                self.hidden = !self.hidden;
                self.reload();
            }
            Cmd::Icons => self.view = View::Icons,
            Cmd::List => self.view = View::List,
        }
        self.clamp_scroll();
        self.dirty = true;
    }

    fn context_menu(&mut self, x: f32, y: f32, on_item: bool) {
        let items: Vec<(&'static str, Option<Cmd>)> = if on_item {
            vec![
                ("Open", Some(Cmd::Open)),
                ("Quick Look", Some(Cmd::QuickLook)),
                ("", None),
                ("Rename", Some(Cmd::Rename)),
                ("Duplicate", Some(Cmd::Duplicate)),
                ("Copy", Some(Cmd::Copy)),
                ("Cut", Some(Cmd::Cut)),
                ("", None),
                ("Move to Trash", Some(Cmd::Trash)),
            ]
        } else {
            let mut v = vec![("New Folder", Some(Cmd::NewFolder))];
            if self.clipboard.is_some() {
                v.push(("Paste", Some(Cmd::Paste)));
            }
            v.extend([("", None), (if self.hidden { "Hide Hidden Files" } else { "Show Hidden Files" }, Some(Cmd::Hidden)), ("as Icons", Some(Cmd::Icons)), ("as List", Some(Cmd::List))]);
            v
        };
        let mut m = CtxMenu { x, y, items };
        // keep it inside the window
        m.x = m.x.min(self.width as f32 - CtxMenu::W - 4.0).max(4.0);
        m.y = m.y.min(self.height as f32 - m.height() - 4.0).max(4.0);
        self.menu = Some(m);
    }

    fn new_folder(&mut self) {
        let mut name = "untitled folder".to_string();
        let mut n = 1;
        while self.dir.join(&name).exists() {
            n += 1;
            name = format!("untitled folder {n}");
        }
        if std::fs::create_dir(self.dir.join(&name)).is_ok() {
            self.reload();
            if let Some(i) = self.entries.iter().position(|e| e.name == name) {
                self.selected = vec![i];
            }
        }
    }

    fn icon(&mut self, names: &[&'static str], size: u32) -> Option<Pixmap> {
        let key = (names[0], size);
        if let Some(p) = self.icon_cache.get(&key) {
            return p.clone();
        }
        let p = self.icons.load(names, size);
        self.icon_cache.insert(key, p.clone());
        p
    }

    fn content_rect(&self) -> (f32, f32, f32, f32) {
        (SIDEBAR, TOOLBAR, self.width as f32 - SIDEBAR, self.height as f32 - TOOLBAR - 24.0)
    }

    fn columns(&self) -> usize {
        ((self.content_rect().2 - 16.0) / CELL_W).max(1.0) as usize
    }

    fn content_height(&self) -> f32 {
        match self.view {
            View::Icons => (self.entries.len().div_ceil(self.columns())) as f32 * CELL_H + 16.0,
            View::List => LIST_HEAD + self.entries.len() as f32 * ROW_H,
        }
    }

    fn clamp_scroll(&mut self) {
        let max = (self.content_height() - self.content_rect().3).max(0.0);
        self.scroll = self.scroll.clamp(0.0, max);
    }

    /// Keeps the selected item visible after keyboard moves.
    fn reveal(&mut self, i: usize) {
        let (_, _, _, h) = self.content_rect();
        let (top, bottom) = match self.view {
            View::Icons => {
                let row = (i / self.columns()) as f32;
                (row * CELL_H + 8.0, row * CELL_H + 8.0 + CELL_H)
            }
            View::List => (LIST_HEAD + i as f32 * ROW_H, LIST_HEAD + (i + 1) as f32 * ROW_H),
        };
        if top < self.scroll {
            self.scroll = top;
        } else if bottom > self.scroll + h {
            self.scroll = bottom - h;
        }
    }

    fn draw(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured {
            return;
        }
        let (w, h) = (self.width, self.height);
        let Some(mut p) = Pixmap::new(w, h) else { return };
        self.paint(&mut p);
        let Ok((buffer, canvas)) = self.pool.create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888) else { return };
        for (dst, src) in canvas.as_chunks_mut::<4>().0.iter_mut().zip(p.data().as_chunks::<4>().0) {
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

    fn paint(&mut self, p: &mut Pixmap) {
        let (wf, hf) = (self.width as f32, self.height as f32);
        let d = self.dark;
        let bg = if d { Rgba::hex(0x1e1e1e, 1.0) } else { Rgba::hex(0xffffff, 1.0) };
        let side_bg = if d { Rgba::hex(0x2a2a2c, 1.0) } else { Rgba::hex(0xf0eff4, 1.0) };
        let fg = if d { Rgba::hex(0xf5f5f7, 1.0) } else { Rgba::hex(0x1d1d1f, 1.0) };
        let sub = if d { Rgba::hex(0x98989d, 1.0) } else { Rgba::hex(0x6e6e73, 1.0) };
        let sep = if d { Rgba::hex(0xffffff, 0.1) } else { Rgba::hex(0x000000, 0.08) };
        let accent = Rgba::hex(0x0a84ff, 1.0);
        let sel_bg = if d { Rgba::hex(0x0a84ff, 0.45) } else { Rgba::hex(0x0a84ff, 0.18) };
        let hover_bg = if d { Rgba::hex(0xffffff, 0.08) } else { Rgba::hex(0x000000, 0.05) };
        fill_rrect(p, 0.0, 0.0, wf, hf, 0.0, bg);
        self.hits.clear();

        // sidebar
        fill_rrect(p, 0.0, 0.0, SIDEBAR, hf, 0.0, side_bg);
        fill_rrect(p, SIDEBAR - 1.0, 0.0, 1.0, hf, 0.0, sep);
        self.fonts.draw(p, "Favorites", 18.0, 30.0, 11.0, Weight::Semibold, sub);
        let side = self.sidebar.clone();
        for (i, (label, path, icon)) in side.iter().enumerate() {
            let y = 40.0 + i as f32 * 30.0;
            let current = *path == self.dir;
            let drop = self.dragging && self.over(10.0, y, SIDEBAR - 20.0, 28.0);
            if current || drop {
                fill_rrect(p, 10.0, y, SIDEBAR - 20.0, 28.0, 7.0, if drop { sel_bg } else { hover_bg });
            }
            if let Some(ic) = self.icon(&[icon, "folder"], 32) {
                blit(p, &ic, 20.0, y + 5.0, 18.0, 18.0, 1.0);
            }
            self.fonts.draw(p, label, 46.0, y + 19.0, 13.0, Weight::Medium, fg);
            self.hits.push((10.0, y, SIDEBAR - 20.0, 28.0, Hit::Side(i)));
        }

        // toolbar: ‹ › title ............ [icons|list]
        fill_rrect(p, SIDEBAR, TOOLBAR - 1.0, wf - SIDEBAR, 1.0, 0.0, sep);
        let (bx, by) = (SIDEBAR + 16.0, TOOLBAR / 2.0);
        let can_back = !self.back.is_empty();
        let can_fwd = !self.forward.is_empty();
        let c = |on: bool| if on { fg } else { Rgba(sub.0, sub.1, sub.2, 0.4) };
        line(p, bx + 6.0, by - 7.0, bx, by, 2.0, c(can_back));
        line(p, bx, by, bx + 6.0, by + 7.0, 2.0, c(can_back));
        line(p, bx + 26.0, by - 7.0, bx + 32.0, by, 2.0, c(can_fwd));
        line(p, bx + 32.0, by, bx + 26.0, by + 7.0, 2.0, c(can_fwd));
        self.hits.push((bx - 6.0, 8.0, 22.0, 32.0, Hit::Back));
        self.hits.push((bx + 20.0, 8.0, 22.0, 32.0, Hit::Forward));
        let title = self.sidebar.iter().find(|s| s.1 == self.dir).map(|s| s.0.clone()).unwrap_or_else(|| self.dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "/".into()));
        let title = self.fonts.ellipsize(&title, 15.0, Weight::Bold, wf - SIDEBAR - 200.0);
        self.fonts.draw(p, &title, bx + 52.0, by + 5.5, 15.0, Weight::Bold, fg);
        // search field (Ctrl+F)
        let searching = matches!(self.edit, Some(Edit::Search(_))) || !self.search.is_empty();
        if searching {
            let (fx, fw) = (wf - 92.0 - 230.0, 210.0);
            fill_rrect(p, fx, by - 13.0, fw, 26.0, 8.0, hover_bg);
            let text = match &self.edit {
                Some(Edit::Search(t)) => t.clone(),
                _ => self.search.clone(),
            };
            let shown = if text.is_empty() { "Search".to_string() } else { text.clone() };
            let tw = self.fonts.draw(p, &shown, fx + 10.0, by + 4.5, 13.0, Weight::Regular, if text.is_empty() { sub } else { fg });
            if matches!(self.edit, Some(Edit::Search(_))) {
                let cx = if text.is_empty() { fx + 10.0 } else { fx + 10.0 + tw + 1.0 };
                fill_rrect(p, cx, by - 8.0, 1.5, 16.0, 0.0, accent);
            }
        }
        // segmented view switch
        let (sx, sw) = (wf - 92.0, 76.0);
        fill_rrect(p, sx, by - 12.0, sw, 24.0, 7.0, hover_bg);
        let half = sw / 2.0;
        let on_x = if self.view == View::Icons { sx } else { sx + half };
        fill_rrect(p, on_x + 2.0, by - 10.0, half - 4.0, 20.0, 5.0, if d { Rgba::hex(0x636366, 1.0) } else { Rgba::hex(0xffffff, 1.0) });
        for r in 0..2 {
            for c2 in 0..2 {
                fill_rrect(p, sx + 12.0 + c2 as f32 * 7.0, by - 6.0 + r as f32 * 7.0, 5.0, 5.0, 1.0, fg);
            }
        }
        for r in 0..3 {
            fill_rrect(p, sx + half + 11.0, by - 6.0 + r as f32 * 5.0, 16.0, 2.0, 1.0, fg);
        }
        self.hits.push((sx, by - 12.0, half, 24.0, Hit::View(View::Icons)));
        self.hits.push((sx + half, by - 12.0, half, 24.0, Hit::View(View::List)));

        // content, clipped by drawing into its own pixmap
        let (cx, cy, cw, ch) = self.content_rect();
        let Some(mut area) = Pixmap::new(cw.max(1.0) as u32, ch.max(1.0) as u32) else { return };
        fill_rrect(&mut area, 0.0, 0.0, cw, ch, 0.0, bg);
        let side = self.sidebar.clone();
        let entries = self.entries.clone();
        let scroll = self.scroll;
        if entries.is_empty() {
            let msg = if self.dir.is_dir() { "This folder is empty" } else { "Folder not found" };
            let mw = self.fonts.width(msg, 13.0, Weight::Regular);
            self.fonts.draw(&mut area, msg, (cw - mw) / 2.0, ch / 2.0, 13.0, Weight::Regular, sub);
        }
        match self.view {
            View::Icons => {
                let cols = self.columns();
                let pad = (cw - cols as f32 * CELL_W) / 2.0;
                for (i, e) in entries.iter().enumerate() {
                    let (col, row) = ((i % cols) as f32, (i / cols) as f32);
                    let (x, y) = (pad + col * CELL_W, 8.0 + row * CELL_H - scroll);
                    if y + CELL_H < 0.0 || y > ch {
                        continue;
                    }
                    let sel = self.selected.contains(&i);
                    let drop = self.dragging && e.dir && !sel && self.over(cx + x, cy + y, CELL_W, CELL_H);
                    let ix = x + (CELL_W - ICON) / 2.0;
                    if sel || drop {
                        fill_rrect(&mut area, ix - 6.0, y - 2.0, ICON + 12.0, ICON + 8.0, 8.0, hover_bg);
                    }
                    let thumb = (!e.dir && IMAGE_EXT.contains(&ext(&e.path).as_str())).then(|| self.thumbs.get(&e.path)).flatten();
                    match thumb {
                        Some(t) => {
                            let s = (ICON / t.width() as f32).min(ICON / t.height() as f32);
                            let (tw, th) = (t.width() as f32 * s, t.height() as f32 * s);
                            blit(&mut area, &t, ix + (ICON - tw) / 2.0, y + 2.0 + (ICON - th) / 2.0, tw, th, 1.0);
                        }
                        None => {
                            let (names, _) = kind(e, &side);
                            if let Some(ic) = self.icon(&names, 128) {
                                blit(&mut area, &ic, ix, y + 2.0, ICON, ICON, 1.0);
                            }
                        }
                    }
                    if let Some(Edit::Rename(ri, t)) = &self.edit {
                        if *ri == i {
                            let (bx2, by2) = (x + 2.0, y + ICON + 8.0);
                            fill_rrect(&mut area, bx2, by2, CELL_W - 4.0, 20.0, 4.0, bg);
                            stroke_rrect(&mut area, bx2, by2, CELL_W - 4.0, 20.0, 4.0, 1.5, accent);
                            let shown = self.fonts.ellipsize(t, 12.0, Weight::Regular, CELL_W - 14.0);
                            let tw = self.fonts.draw(&mut area, &shown, bx2 + 5.0, by2 + 14.5, 12.0, Weight::Regular, fg);
                            fill_rrect(&mut area, bx2 + 6.0 + tw, by2 + 3.0, 1.5, 14.0, 0.0, accent);
                            self.hits.push((cx + x, cy + y, CELL_W, CELL_H, Hit::Item(i)));
                            continue;
                        }
                    }
                    let label = self.fonts.ellipsize(&e.name, 12.0, Weight::Regular, CELL_W - 10.0);
                    let lw = self.fonts.width(&label, 12.0, Weight::Regular);
                    let (lx, ly) = (x + (CELL_W - lw) / 2.0, y + ICON + 22.0);
                    if sel {
                        fill_rrect(&mut area, lx - 5.0, ly - 13.0, lw + 10.0, 18.0, 5.0, accent);
                    }
                    self.fonts.draw(&mut area, &label, lx, ly, 12.0, Weight::Regular, if sel { Rgba::hex(0xffffff, 1.0) } else { fg });
                    self.hits.push((cx + x, cy + y, CELL_W, CELL_H, Hit::Item(i)));
                }
            }
            View::List => {
                let cols = [("Name", 12.0), ("Date Modified", cw * 0.48), ("Size", cw * 0.72), ("Kind", cw * 0.84)];
                for (i, e) in entries.iter().enumerate() {
                    let y = LIST_HEAD + i as f32 * ROW_H - scroll;
                    if y + ROW_H < LIST_HEAD || y > ch {
                        continue;
                    }
                    let sel = self.selected.contains(&i);
                    let drop = self.dragging && e.dir && !sel && self.over(cx, cy + y, cw, ROW_H);
                    if sel {
                        fill_rrect(&mut area, 8.0, y, cw - 16.0, ROW_H, 5.0, if drop { sel_bg } else { accent });
                    } else if drop {
                        fill_rrect(&mut area, 8.0, y, cw - 16.0, ROW_H, 5.0, sel_bg);
                    } else if i % 2 == 1 {
                        fill_rrect(&mut area, 8.0, y, cw - 16.0, ROW_H, 5.0, hover_bg);
                    }
                    let tc = if sel { Rgba::hex(0xffffff, 1.0) } else { fg };
                    let sc = if sel { Rgba::hex(0xffffff, 0.85) } else { sub };
                    let (names, kind_label) = kind(e, &side);
                    if let Some(ic) = self.icon(&names, 32) {
                        blit(&mut area, &ic, 16.0, y + 4.0, 18.0, 18.0, 1.0);
                    }
                    match &self.edit {
                        Some(Edit::Rename(ri, t)) if *ri == i => {
                            fill_rrect(&mut area, 36.0, y + 3.0, cols[1].1 - 48.0, ROW_H - 6.0, 4.0, bg);
                            stroke_rrect(&mut area, 36.0, y + 3.0, cols[1].1 - 48.0, ROW_H - 6.0, 4.0, 1.5, accent);
                            let tw = self.fonts.draw(&mut area, t, 40.0, y + 17.5, 13.0, Weight::Regular, fg);
                            fill_rrect(&mut area, 41.0 + tw, y + 6.0, 1.5, 14.0, 0.0, accent);
                        }
                        _ => {
                            let name = self.fonts.ellipsize(&e.name, 13.0, Weight::Regular, cols[1].1 - 52.0);
                            self.fonts.draw(&mut area, &name, 40.0, y + 17.5, 13.0, Weight::Regular, tc);
                        }
                    }
                    let date = e.modified.map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%-d %b %Y at %H:%M").to_string()).unwrap_or_else(|| "--".into());
                    self.fonts.draw(&mut area, &date, cols[1].1, y + 17.5, 12.0, Weight::Regular, sc);
                    let size = if e.dir { "--".to_string() } else { human_size(e.size) };
                    self.fonts.draw(&mut area, &size, cols[2].1, y + 17.5, 12.0, Weight::Regular, sc);
                    self.fonts.draw(&mut area, kind_label, cols[3].1, y + 17.5, 12.0, Weight::Regular, sc);
                    self.hits.push((cx, cy + y, cw, ROW_H, Hit::Item(i)));
                }
                // header stays on top of scrolled rows
                fill_rrect(&mut area, 0.0, 0.0, cw, LIST_HEAD, 0.0, bg);
                fill_rrect(&mut area, 0.0, LIST_HEAD - 1.0, cw, 1.0, 0.0, sep);
                for (label, x) in cols {
                    self.fonts.draw(&mut area, label, if label == "Name" { 40.0 } else { x }, 17.0, 11.0, Weight::Semibold, sub);
                }
            }
        }
        // scroll indicator
        let total = self.content_height();
        if total > ch {
            let bar_h = (ch * ch / total).max(30.0);
            let bar_y = (scroll / (total - ch)) * (ch - bar_h);
            fill_rrect(&mut area, cw - 8.0, bar_y + 2.0, 5.0, bar_h - 4.0, 2.5, sep);
        }
        blit(p, &area, cx, cy, cw, ch, 1.0);

        // status bar: item count / free space / messages
        let sy = hf - 24.0;
        fill_rrect(p, SIDEBAR, sy, wf - SIDEBAR, 1.0, 0.0, sep);
        let text = if !self.status.is_empty() {
            self.status.clone()
        } else if !self.selected.is_empty() {
            format!("{} of {} selected", self.selected.len(), self.entries.len())
        } else {
            format!("{} items", self.entries.len())
        };
        let tw = self.fonts.width(&text, 11.0, Weight::Regular);
        self.fonts.draw(p, &text, SIDEBAR + (wf - SIDEBAR - tw) / 2.0, sy + 16.0, 11.0, Weight::Regular, sub);

        // drag ghost: icon and a count badge under the pointer
        if self.dragging {
            let n = self.selected.len();
            if let Some(&first) = self.selected.first() {
                if let Some(e) = self.entries.get(first).cloned() {
                    let (names, _) = kind(&e, &side);
                    if let Some(ic) = self.icon(&names, 128) {
                        blit(p, &ic, self.pos.0 - 24.0, self.pos.1 - 24.0, 48.0, 48.0, 0.7);
                    }
                }
            }
            if n > 1 {
                fill_circle(p, self.pos.0 + 22.0, self.pos.1 - 22.0, 10.0, Rgba::hex(0xff3b30, 1.0));
                let t = n.to_string();
                let w = self.fonts.width(&t, 11.0, Weight::Bold);
                self.fonts.draw(p, &t, self.pos.0 + 22.0 - w / 2.0, self.pos.1 - 18.0, 11.0, Weight::Bold, Rgba::hex(0xffffff, 1.0));
            }
        }
        if let Some(m) = &self.menu {
            let h = m.height();
            fill_rrect(p, m.x + 2.0, m.y + 4.0, CtxMenu::W, h, 10.0, Rgba::hex(0x000000, 0.18));
            fill_rrect(p, m.x, m.y, CtxMenu::W, h, 10.0, if d { Rgba::hex(0x2c2c2e, 0.98) } else { Rgba::hex(0xfbfbfd, 0.98) });
            stroke_rrect(p, m.x, m.y, CtxMenu::W, h, 10.0, 1.0, sep);
            let mut y = m.y + 5.0;
            for (label, c) in &m.items {
                match c {
                    Some(_) => {
                        if self.over(m.x + 5.0, y, CtxMenu::W - 10.0, CtxMenu::ROW) {
                            fill_rrect(p, m.x + 5.0, y, CtxMenu::W - 10.0, CtxMenu::ROW, 6.0, accent);
                        }
                        let col = if self.over(m.x + 5.0, y, CtxMenu::W - 10.0, CtxMenu::ROW) { Rgba::hex(0xffffff, 1.0) } else { fg };
                        self.fonts.draw(p, label, m.x + 16.0, y + 17.5, 13.0, Weight::Regular, col);
                        y += CtxMenu::ROW;
                    }
                    None => {
                        fill_rrect(p, m.x + 12.0, y + 4.0, CtxMenu::W - 24.0, 1.0, 0.0, sep);
                        y += 9.0;
                    }
                }
            }
        }
    }

    fn over(&self, x: f32, y: f32, w: f32, h: f32) -> bool {
        self.pos.0 >= x && self.pos.0 < x + w && self.pos.1 >= y && self.pos.1 < y + h
    }

    fn hit_at(&self, x: f32, y: f32) -> Option<Hit> {
        let (cx, cy, cw, ch) = self.content_rect();
        let in_content = x >= cx && y >= cy && x < cx + cw && y < cy + ch;
        self.hits
            .iter()
            .rev()
            .find(|(hx, hy, hw, hh, hit)| {
                // items scrolled under the toolbar or list header aren't clickable
                let item_ok = !matches!(hit, Hit::Item(_)) || (in_content && (self.view == View::Icons || y >= cy + LIST_HEAD));
                item_ok && x >= *hx && x < hx + hw && y >= *hy && y < hy + hh
            })
            .map(|h| h.4.clone())
    }

    fn on_pointer(&mut self, e: &PointerEvent) {
        let (x, y) = (e.position.0 as f32, e.position.1 as f32);
        self.pos = (x, y);
        match e.kind {
            PointerEventKind::Motion { .. } if self.menu.is_some() => self.dirty = true,
            PointerEventKind::Motion { .. } => {
                if let Some((px, py)) = self.press {
                    if !self.dragging && ((x - px).abs() > 6.0 || (y - py).abs() > 6.0) {
                        self.dragging = true;
                    }
                    if self.dragging {
                        self.dirty = true;
                    }
                }
            }
            PointerEventKind::Press { button, .. } if self.menu.is_some() => {
                let cmd = self.menu.as_ref().and_then(|m| m.at(x, y));
                self.menu = None;
                if let (0x110, Some(c)) = (button, cmd) {
                    self.run(c);
                }
                self.dirty = true;
            }
            PointerEventKind::Press { button: 0x111, .. } => {
                self.finish_edit(true);
                match self.hit_at(x, y) {
                    Some(Hit::Item(i)) => {
                        if !self.selected.contains(&i) {
                            self.selected = vec![i];
                        }
                        self.context_menu(x, y, true);
                    }
                    _ if x >= SIDEBAR && y >= TOOLBAR => {
                        self.selected.clear();
                        self.context_menu(x, y, false);
                    }
                    _ => {}
                }
                self.dirty = true;
            }
            PointerEventKind::Press { button: 0x110, .. } => {
                self.status.clear();
                self.finish_edit(true);
                match self.hit_at(x, y) {
                    Some(Hit::Side(i)) => {
                        let p = self.sidebar[i].1.clone();
                        self.go(p, true);
                    }
                    Some(Hit::Back) => {
                        if let Some(p) = self.back.pop() {
                            self.forward.push(self.dir.clone());
                            self.go(p, false);
                        }
                    }
                    Some(Hit::Forward) => {
                        if let Some(p) = self.forward.pop() {
                            self.back.push(self.dir.clone());
                            self.go(p, false);
                        }
                    }
                    Some(Hit::View(v)) => {
                        self.view = v;
                        self.clamp_scroll();
                    }
                    Some(Hit::Item(i)) => {
                        let double = self.last_click.map(|(t, j)| j == i && t.elapsed().as_millis() < 400).unwrap_or(false);
                        self.last_click = Some((Instant::now(), i));
                        if double {
                            self.open(i);
                            self.last_click = None;
                        } else if self.mods.ctrl || self.mods.logo {
                            match self.selected.iter().position(|&s| s == i) {
                                Some(k) => {
                                    self.selected.remove(k);
                                }
                                None => self.selected.push(i),
                            }
                            self.anchor = Some(i);
                        } else if self.mods.shift {
                            let a = self.anchor.unwrap_or(i);
                            self.selected = (a.min(i)..=a.max(i)).collect();
                        } else {
                            if !self.selected.contains(&i) {
                                self.selected = vec![i];
                            }
                            self.anchor = Some(i);
                            self.press = Some((x, y));
                        }
                    }
                    None => {
                        if x >= SIDEBAR && y >= TOOLBAR {
                            self.selected.clear();
                        }
                    }
                }
                self.dirty = true;
            }
            PointerEventKind::Release { button: 0x110, .. } => {
                if self.dragging {
                    let target = match self.hit_at(x, y) {
                        Some(Hit::Side(i)) => Some(self.sidebar[i].1.clone()),
                        Some(Hit::Item(i)) => self.entries.get(i).filter(|e| e.dir && !self.selected.contains(&i)).map(|e| e.path.clone()),
                        _ => None,
                    };
                    if let Some(t) = target {
                        if t == trash_dir().join("files") {
                            self.trash_selected();
                        } else if self.mods.alt {
                            // Option-drag copies
                            let p = self.selected_paths();
                            self.copy_paths(p, t);
                        } else {
                            self.move_selected(&t);
                        }
                    }
                } else if let (Some(_), Some(Hit::Item(i))) = (self.press, self.hit_at(x, y)) {
                    // plain click on one of several selected items selects just it
                    if !self.mods.shift && !self.mods.ctrl {
                        self.selected = vec![i];
                    }
                }
                self.press = None;
                self.dragging = false;
                self.dirty = true;
            }
            PointerEventKind::Axis { vertical, .. } => {
                let dy = if vertical.absolute != 0.0 { vertical.absolute } else { vertical.discrete as f64 * 40.0 };
                self.scroll += dy as f32;
                self.clamp_scroll();
                self.dirty = true;
            }
            _ => {}
        }
    }

    /// Ends a rename/search; `commit` applies a rename.
    fn finish_edit(&mut self, commit: bool) {
        match self.edit.take() {
            Some(Edit::Rename(i, name)) if commit => {
                if let Some(e) = self.entries.get(i).cloned() {
                    match rename_to(&e.path, &name) {
                        Ok(dst) => {
                            self.reload();
                            self.selected = self.entries.iter().position(|x| x.path == dst).into_iter().collect();
                        }
                        Err(_) => self.status = format!("Can't rename to “{}”", name.trim()),
                    }
                }
            }
            Some(Edit::Search(t)) if !commit => {
                let _ = t;
                self.search.clear();
                self.reload();
            }
            _ => {}
        }
        self.dirty = true;
    }

    /// Typing into the rename box or the search field. True if consumed.
    fn edit_key(&mut self, sym: Keysym, text: Option<&str>) -> bool {
        let Some(edit) = &mut self.edit else { return false };
        let buf = match edit {
            Edit::Rename(_, t) | Edit::Search(t) => t,
        };
        match sym {
            Keysym::Return | Keysym::KP_Enter => {
                self.finish_edit(true);
                return true;
            }
            Keysym::Escape => {
                self.finish_edit(false);
                return true;
            }
            Keysym::BackSpace => {
                buf.pop();
            }
            _ => match text.filter(|t| !t.is_empty() && t.chars().all(|c| !c.is_control())) {
                Some(t) => buf.push_str(t),
                None => return true,
            },
        }
        if let Some(Edit::Search(t)) = &self.edit {
            self.search = t.clone();
            self.reload();
            self.scroll = 0.0;
            self.selected.clear();
        }
        self.dirty = true;
        true
    }

    fn on_key(&mut self, sym: Keysym, text: Option<&str>) {
        if self.edit_key(sym, text) {
            return;
        }
        if self.menu.take().is_some() {
            self.dirty = true;
            if sym == Keysym::Escape {
                return;
            }
        }
        let n = self.entries.len();
        let cur = self.selected.last().copied();
        let step = if self.view == View::Icons { self.columns() } else { 1 };
        let m = self.mods;
        let sel = |app: &mut App, i: usize| {
            app.selected = vec![i];
            app.anchor = Some(i);
            app.reveal(i);
        };
        self.status.clear();
        match sym {
            Keysym::space => self.quick_look(),
            Keysym::BackSpace if m.logo || m.ctrl => self.trash_selected(),
            Keysym::Delete => self.trash_selected(),
            Keysym::Up if m.logo || m.alt => {
                if let Some(parent) = self.dir.parent().map(Path::to_path_buf) {
                    let from = self.dir.clone();
                    self.go(parent, true);
                    if let Some(i) = self.entries.iter().position(|e| e.path == from) {
                        sel(self, i);
                    }
                }
            }
            Keysym::Down if m.logo || m.alt => {
                if let Some(i) = cur {
                    self.open(i);
                }
            }
            Keysym::Return | Keysym::KP_Enter => {
                if let Some(i) = cur {
                    self.open(i);
                }
            }
            Keysym::bracketleft if m.logo || m.ctrl => {
                if let Some(p) = self.back.pop() {
                    self.forward.push(self.dir.clone());
                    self.go(p, false);
                }
            }
            Keysym::bracketright if m.logo || m.ctrl => {
                if let Some(p) = self.forward.pop() {
                    self.back.push(self.dir.clone());
                    self.go(p, false);
                }
            }
            Keysym::n | Keysym::N if (m.logo || m.ctrl) && m.shift => self.new_folder(),
            Keysym::a | Keysym::A if m.logo || m.ctrl => self.selected = (0..n).collect(),
            Keysym::_1 if m.logo || m.ctrl => self.view = View::Icons,
            Keysym::_2 if m.logo || m.ctrl => self.view = View::List,
            Keysym::period | Keysym::greater if (m.logo || m.ctrl) && m.shift => {
                self.hidden = !self.hidden;
                self.reload();
            }
            Keysym::w | Keysym::W | Keysym::q | Keysym::Q if m.logo || m.ctrl => self.exit = true,
            Keysym::Escape if !self.search.is_empty() => {
                self.search.clear();
                self.reload();
            }
            Keysym::Escape => self.selected.clear(),
            Keysym::F2 => self.run(Cmd::Rename),
            Keysym::f | Keysym::F if m.logo || m.ctrl => self.edit = Some(Edit::Search(self.search.clone())),
            Keysym::c | Keysym::C if m.logo || m.ctrl => self.run(Cmd::Copy),
            Keysym::x | Keysym::X if m.logo || m.ctrl => self.run(Cmd::Cut),
            Keysym::v | Keysym::V if m.logo || m.ctrl => self.run(Cmd::Paste),
            Keysym::d | Keysym::D if m.logo || m.ctrl => self.run(Cmd::Duplicate),
            Keysym::Right if n > 0 => sel(self, cur.map(|i| (i + 1).min(n - 1)).unwrap_or(0)),
            Keysym::Left if n > 0 => sel(self, cur.map(|i| i.saturating_sub(1)).unwrap_or(0)),
            Keysym::Down if n > 0 => sel(self, cur.map(|i| (i + step).min(n - 1)).unwrap_or(0)),
            Keysym::Up if n > 0 => sel(self, cur.map(|i| i.saturating_sub(step)).unwrap_or(0)),
            _ => return,
        }
        self.clamp_scroll();
        self.dirty = true;
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        if self.dirty {
            self.draw(qh);
        }
    }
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
        self.clamp_scroll();
        self.draw(qh);
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat.get_pointer(qh, &seat).ok();
        }
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat.get_keyboard(qh, &seat, None).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Pointer {
            if let Some(p) = self.pointer.take() {
                p.release();
            }
        }
        if cap == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for App {
    fn pointer_frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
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

impl KeyboardHandler for App {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {}
    fn press_key(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, e: KeyEvent) {
        self.on_key(e.keysym, e.utf8.as_deref());
        if self.dirty {
            self.draw(qh);
        }
    }
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, m: Modifiers, _: u32) {
        self.mods = m;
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
    let start = std::env::args().nth(1).map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(home);
    let conn = Connection::connect_to_env()?;
    let (globals, queue) = registry_queue_init(&conn)?;
    let qh = queue.handle();
    let mut event_loop: EventLoop<App> = EventLoop::try_new()?;
    WaylandSource::new(conn.clone(), queue).insert(event_loop.handle()).map_err(|e| format!("{e}"))?;
    let compositor = CompositorState::bind(&globals, &qh)?;
    let xdg = XdgShell::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;
    let window = xdg.create_window(compositor.create_surface(&qh), WindowDecorations::RequestServer, &qh);
    window.set_app_id("wayhoe-files");
    window.set_min_size(Some((560, 360)));
    window.commit();

    let cfg = config::Config::load();
    let (w, h) = (920, 580);
    let mut app = App {
        registry: RegistryState::new(&globals),
        seat: SeatState::new(&globals, &qh),
        outputs_state: OutputState::new(&globals, &qh),
        pool: SlotPool::new((w * h * 4) as usize, &shm)?,
        shm,
        window,
        pointer: None,
        keyboard: None,
        width: w,
        height: h,
        configured: false,
        dirty: true,
        exit: false,
        dark: cfg.dark(),
        fonts: Fonts::load(),
        icons: apps::IconTheme::new(&cfg.icon_theme),
        icon_cache: HashMap::new(),
        thumbs: Thumbs::new(),
        sidebar: sidebar_items(),
        dir: PathBuf::new(),
        entries: vec![],
        back: vec![],
        forward: vec![],
        view: View::Icons,
        hidden: false,
        scroll: 0.0,
        selected: vec![],
        anchor: None,
        mods: Modifiers::default(),
        pos: (0.0, 0.0),
        hits: vec![],
        last_click: None,
        press: None,
        dragging: false,
        status: String::new(),
        clipboard: None,
        edit: None,
        search: String::new(),
        menu: None,
        busy: Default::default(),
        done: Default::default(),
    };
    app.go(start, false);
    while !app.exit {
        event_loop.dispatch(std::time::Duration::from_millis(100), &mut app)?;
        // new thumbnails arrived from the worker
        if app.thumbs.fresh.swap(false, std::sync::atomic::Ordering::Relaxed) {
            app.dirty = true;
        }
        if app.done.swap(false, std::sync::atomic::Ordering::Relaxed) {
            if app.busy.load(std::sync::atomic::Ordering::Relaxed) == 0 {
                app.status.clear();
            }
            app.reload();
        }
        if app.dirty && app.configured {
            app.draw(&qh);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wayhoe-files-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn trash_and_move_never_overwrite() {
        let d = tmp("ops");
        std::env::set_var("XDG_DATA_HOME", d.join("data"));
        let f = d.join("a b.txt");
        std::fs::write(&f, "1").unwrap();
        trash(&f).unwrap();
        assert!(!f.exists());
        let t = trash_dir();
        assert_eq!(std::fs::read_to_string(t.join("files/a b.txt")).unwrap(), "1");
        let info = std::fs::read_to_string(t.join("info/a b.txt.trashinfo")).unwrap();
        assert!(info.contains("a%20b.txt"), "{info}");
        // a second file with the same name gets a new trash name
        std::fs::write(&f, "2").unwrap();
        trash(&f).unwrap();
        assert_eq!(std::fs::read_to_string(t.join("files/a b.txt 2")).unwrap(), "2");

        let (src, dst) = (d.join("x"), d.join("dir"));
        std::fs::write(&src, "new").unwrap();
        std::fs::create_dir(&dst).unwrap();
        std::fs::write(dst.join("x"), "old").unwrap();
        assert!(move_into(&src, &dst).is_err());
        assert_eq!(std::fs::read_to_string(dst.join("x")).unwrap(), "old");
        assert!(move_into(&dst, &dst.join("sub")).is_err());
        std::fs::remove_file(dst.join("x")).unwrap();
        move_into(&src, &dst).unwrap();
        assert!(dst.join("x").exists() && !src.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn copy_duplicate_and_rename() {
        let d = tmp("copy");
        std::fs::create_dir_all(d.join("src/inner")).unwrap();
        std::fs::write(d.join("src/inner/a.txt"), "A").unwrap();
        std::fs::write(d.join("note.txt"), "N").unwrap();
        // duplicate in place gets "copy" names, never overwrites
        assert_eq!(copy_into(&d.join("note.txt"), &d).unwrap(), d.join("note copy.txt"));
        assert_eq!(copy_into(&d.join("note.txt"), &d).unwrap(), d.join("note copy 2.txt"));
        // folders copy recursively
        std::fs::create_dir(d.join("dst")).unwrap();
        let c = copy_into(&d.join("src"), &d.join("dst")).unwrap();
        assert_eq!(std::fs::read_to_string(c.join("inner/a.txt")).unwrap(), "A");
        assert!(copy_into(&d.join("src"), &d.join("src/inner")).is_err());
        // rename refuses taken and bad names
        assert!(rename_to(&d.join("note.txt"), "note copy.txt").is_err());
        assert!(rename_to(&d.join("note.txt"), "a/b").is_err());
        assert_eq!(rename_to(&d.join("note.txt"), "renamed.txt").unwrap(), d.join("renamed.txt"));
        assert_eq!(std::fs::read_to_string(d.join("renamed.txt")).unwrap(), "N");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn listing_puts_folders_first() {
        let d = tmp("list");
        std::fs::write(d.join("b.txt"), "").unwrap();
        std::fs::write(d.join(".hidden"), "").unwrap();
        std::fs::create_dir(d.join("Zeta")).unwrap();
        std::fs::write(d.join("A.png"), "").unwrap();
        let names: Vec<String> = read_dir(&d, false).into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["Zeta", "A.png", "b.txt"]);
        assert_eq!(read_dir(&d, true).len(), 4);
        let _ = std::fs::remove_dir_all(&d);
    }
}
