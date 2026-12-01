//! Shell aggregate: owns every shell component, routes pointer/keyboard input
//! to them and produces their render elements.
use super::{
    contains,
    control_center::{CcResult, ControlCenter, StatusPoller},
    dock::Dock,
    menu::DropMenu,
    menubar::{self, Hit, MenuBar},
    notifications::{Closed, Notifications},
    spotlight::Spotlight,
    switcher::Switcher,
    wallpaper::Wallpaper,
    Action, GlassCtx, Resources, Theme, WinInfo, MENUBAR_H,
};
use crate::{
    config::Config,
    render::{Shaders, WayhoeElement},
};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                texture::{TextureBuffer, TextureRenderElement},
                Kind,
            },
            gles::{GlesRenderer, GlesTexture},
            ImportMem,
        },
    },
    input::keyboard::{keysyms, Keysym},
    utils::{Logical, Point, Rectangle, Transform},
};
use std::collections::HashMap;

pub struct WallpaperTex {
    size: (i32, i32),
    dark: bool,
    tex: TextureBuffer<GlesTexture>,
    blur: TextureBuffer<GlesTexture>,
    blur_size: (u32, u32),
    dark_text: bool,
}

#[derive(Default)]
pub struct Press {
    pub consumed: bool,
    pub action: Option<Action>,
    pub closed: Option<Closed>,
}

impl Press {
    fn eaten(action: Option<Action>) -> Self {
        Press {
            consumed: true,
            action,
            closed: None,
        }
    }
}

pub struct Ui {
    pub res: Resources,
    pub theme: Theme,
    pub menubar: MenuBar,
    pub menu: Option<DropMenu>,
    pub dock: Dock,
    pub cc: Option<ControlCenter>,
    pub poller: StatusPoller,
    pub notifs: Notifications,
    pub switcher: Option<Switcher>,
    pub spotlight: Option<Spotlight>,
    pub stage_manager: bool,
    pub gallery: Option<super::widgets::Gallery>,
    /// frame-timing HUD text (wayhoe msg fps)
    pub perf: Option<String>,
    perf_layer: super::Layer,
    /// screen recording since (red indicator under the menu bar)
    pub recording: Option<std::time::Instant>,
    rec_layer: super::Layer,
    /// focused app's global menu (set each frame by the compositor)
    pub app_menu: Option<(crate::appmenu::Address, Vec<crate::appmenu::Node>)>,
    pub app_menu_layouts: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<crate::appmenu::Address, Vec<crate::appmenu::Node>>>>,
    pub snap_preview: Option<Rectangle<i32, Logical>>,
    pub shaders: Option<Shaders>,
    walls: HashMap<String, WallpaperTex>,
    backdrop: Option<crate::blur::Backdrop>,
    pub out_size: (i32, i32),
    pub fullscreen: bool,
    cmd_glyph: String,
    pub expired: Vec<Closed>,
    pub osd: Option<super::osd::Osd>,
    pub lock: Option<super::lock::Lock>,
    /// idle: draw black until the next input
    pub blanked: bool,
    pub shot_select: Option<crate::screenshot::Select>,
    pub auth: Option<super::auth_dialog::AuthDialog>,
    pub launchpad: Option<super::launchpad::Launchpad>,
    pub clip_history: Vec<String>,
    pub clip_picker: Option<super::clipboard::Picker>,
    pub widgets: super::widgets::Widgets,
    /// short name of the active keyboard layout when several are configured
    pub input_label: Option<String>,
    /// small wallpaper copy for Mission Control desktop tiles
    pub wall_thumb: Option<super::draw::tiny_skia::Pixmap>,
    shot_preview: Option<ShotPreview>,
}

struct ShotPreview {
    at: std::time::Instant,
    thumb: Option<super::draw::tiny_skia::Pixmap>,
    path: Option<std::path::PathBuf>,
    layer: super::Layer,
    rect: Rectangle<i32, Logical>,
}

impl Ui {
    pub fn new(cfg: &Config) -> Self {
        let res = Resources::new(&cfg.icon_theme);
        Ui {
            res,
            theme: Theme { dark: cfg.dark(), solid: cfg.reduce_transparency },
            menubar: MenuBar::default(),
            menu: None,
            dock: Dock::default(),
            cc: None,
            poller: StatusPoller::start(),
            notifs: Notifications::default(),
            switcher: None,
            spotlight: None,
            stage_manager: false,
            gallery: None,
            perf: None,
            perf_layer: super::Layer::default(),
            recording: None,
            rec_layer: super::Layer::default(),
            app_menu: None,
            app_menu_layouts: Default::default(),
            snap_preview: None,
            shaders: None,
            walls: HashMap::new(),
            backdrop: None,
            out_size: (1920, 1080),
            fullscreen: false,
            cmd_glyph: "⌘".into(),
            expired: vec![],
            osd: None,
            lock: None,
            blanked: false,
            shot_select: None,
            auth: None,
            launchpad: None,
            clip_history: vec![],
            clip_picker: None,
            widgets: Default::default(),
            input_label: None,
            wall_thumb: None,
            shot_preview: None,
        }
    }

    /// Is any glass on screen? (skip the live blur for full-screen games)
    pub fn needs_backdrop(&self) -> bool {
        std::env::var_os("WAYHOE_NO_BLUR").is_none()
            && (!self.fullscreen
                || self.menu.is_some()
                || self.cc.is_some()
                || self.switcher.is_some()
                || self.spotlight.is_some()
                || self.auth.is_some()
                || self.launchpad.is_some()
                || self.clip_picker.is_some()
                || self.notifs.animating()
                || self.osd.is_some())
    }

    pub fn animating(&self) -> bool {
        self.dock.animating()
            || self.notifs.animating()
            || self.menu.as_ref().map(|m| m.animating()).unwrap_or(false)
            || self.cc.as_ref().map(|c| c.animating()).unwrap_or(false)
            || self.gallery.as_ref().map(|g| g.animating()).unwrap_or(false)
            || self.widgets.drag.is_some()
            || self.spotlight.is_some()
            || self.shot_preview.is_some()
            || self.auth.as_ref().map(|a| a.animating()).unwrap_or(false)
            || self
                .launchpad
                .as_ref()
                .map(|l| l.animating())
                .unwrap_or(false)
            || self.lock.as_ref().map(|l| l.animating()).unwrap_or(false)
    }

    /// Anything that grabs the keyboard?
    pub fn wants_keyboard(&self) -> bool {
        self.auth.is_some()
            || self.spotlight.is_some()
            || self.launchpad.is_some()
            || self.clip_picker.is_some()
            || self.cc.as_ref().map(|c| c.wants_keyboard()).unwrap_or(false)
            || self.gallery.is_some()
    }

    /// Right-click on the bare desktop.
    pub fn desktop_menu(&mut self, p: Point<f64, Logical>) {
        self.close_popups();
        let items = vec![
            super::menu::entry("Edit Widgets…", "", Some(Action::EditWidgets)),
            super::menu::entry("Change Wallpaper…", "", Some(Action::Spawn("wayhoe-settings wallpaper".into()))),
        ];
        self.menu = Some(DropMenu::new(&self.res, usize::MAX, p.x as i32, p.y as i32, items));
    }

    fn focused_app(&self, wins: &[WinInfo]) -> String {
        wins.iter()
            .find(|w| w.focused)
            .map(|w| self.res.app_name(&w.app_id))
            .unwrap_or_default()
    }

    fn open_menu(&mut self, i: usize, wins: &[WinInfo]) {
        let app = self.focused_app(wins);
        let has_window = wins.iter().any(|w| w.focused);
        let x = self.menubar.menus.get(i).map(|m| m.loc.x).unwrap_or(0);
        let own = self.app_menu.as_ref().and_then(|(addr, nodes)| {
            let n = nodes.iter().filter(|n| !n.label.is_empty()).nth(i.checked_sub(2)?)?;
            Some((addr.clone(), n.clone()))
        });
        let items = match own {
            Some((addr, node)) => {
                crate::appmenu::about_to_show(self.app_menu_layouts.clone(), addr, node.id);
                menubar::app_menu_items(&node)
            }
            None => menubar::items(i, if app.is_empty() { menubar::DESKTOP } else { &app }, has_window, &self.cmd_glyph),
        };
        self.menu = Some(DropMenu::new(&self.res, i, x, MENUBAR_H + 2, items));
        self.cc = None;
        self.notifs.center_open = None;
    }

    fn close_popups(&mut self) {
        self.menu = None;
        self.cc = None;
        self.notifs.center_open = None;
    }

    /// Returns true when the pointer is over shell UI (clients get no focus).
    pub fn toggle_launchpad(&mut self) {
        match &mut self.launchpad {
            Some(l) => l.close(),
            None => {
                self.close_popups();
                self.spotlight = None;
                self.launchpad = Some(super::launchpad::Launchpad::new(&self.res));
            }
        }
    }

    /// Wheel over shell UI; true if consumed.
    pub fn axis(&mut self, dy: f64) -> bool {
        match &mut self.launchpad {
            Some(l) if dy.abs() > 0.5 => {
                l.scroll(dy > 0.0);
                true
            }
            Some(_) => true,
            None => false,
        }
    }

    pub fn motion(&mut self, p: Point<f64, Logical>, wins: &[WinInfo], cfg: &Config) -> bool {
        if self.widgets.motion(p) {
            return true;
        }
        if let Some(l) = &mut self.launchpad {
            l.motion(p);
            return true;
        }
        if let Some(cc) = &mut self.cc {
            cc.motion(p, &self.poller);
            if cc.drag.is_some() {
                return true;
            }
        }
        if let Some(m) = &mut self.menu {
            m.motion(p);
            // sliding across the menu bar switches menus, like macOS
            if let Some(Hit::Menu(i)) = self.menubar.hit(p) {
                if i != m.owner {
                    self.open_menu(i, wins);
                }
            }
            return true;
        }
        let dock_zone = self
            .dock
            .hover_zone(cfg.dock_icon_size, cfg.dock_magnification);
        let over_dock = !self.fullscreen && contains(dock_zone, p) && self.spotlight.is_none();
        self.dock.set_pointer(over_dock.then_some(p));
        let over_notif = self.notifs.hit(p);
        self.notifs.motion(over_notif.then_some(p));
        over_dock
            || over_notif
            || self.spotlight.is_some()
            || self
                .cc
                .as_ref()
                .map(|c| contains(c.rect, p))
                .unwrap_or(false)
            || (!self.fullscreen && p.y < MENUBAR_H as f64)
    }

    pub fn press(
        &mut self,
        p: Point<f64, Logical>,
        right: bool,
        wins: &[WinInfo],
        cfg: &Config,
    ) -> Press {
        if let Some(a) = &mut self.auth {
            // modal: clicks elsewhere are swallowed
            return Press::eaten(match a.click(p) {
                Some(super::auth_dialog::Outcome::Submit(pw)) => Some(Action::AuthSubmit(pw)),
                Some(super::auth_dialog::Outcome::Cancel) => Some(Action::AuthCancel),
                None => None,
            });
        }
        if let Some(l) = &mut self.launchpad {
            return Press::eaten(l.click(p).map(Action::Launch));
        }
        if let Some(c) = &self.clip_picker {
            return match c.click(p) {
                Some(Some(i)) => Press::eaten(Some(Action::PasteHistory(i))),
                Some(None) => {
                    self.clip_picker = None;
                    Press::eaten(None)
                }
                None => Press::eaten(None),
            };
        }
        if let Some(g) = &self.gallery {
            if contains(g.rect, p) {
                return Press::eaten(g.click(p, &cfg.widgets).map(Action::SetWidgets));
            }
            self.gallery = None;
            return Press::eaten(None);
        }
        if let Some(sp) = &self.shot_preview {
            if contains(sp.rect, p) {
                let a = sp.path.clone().map(Action::OpenPath);
                self.shot_preview = None;
                return Press::eaten(a);
            }
        }
        if let Some(s) = &self.spotlight {
            if !contains(s.rect, p) {
                self.spotlight = None;
            }
            return Press::eaten(None);
        }
        if let Some(m) = &self.menu {
            if contains(m.rect, p) {
                let a = m.click(p);
                if a.is_some() {
                    self.menu = None;
                }
                return Press::eaten(a);
            }
            let owner = m.owner;
            match self.menubar.hit(p) {
                Some(Hit::Menu(i)) if i != owner => self.open_menu(i, wins),
                _ => self.menu = None,
            }
            return Press::eaten(None);
        }
        if let Some(cc) = &mut self.cc {
            if contains(cc.rect, p) {
                return match cc.press(p, &self.poller, self.theme.dark) {
                    CcResult::ToggleDnd => {
                        self.notifs.dnd = !self.notifs.dnd;
                        Press::eaten(None)
                    }
                    CcResult::SetDark(d) => Press::eaten(Some(Action::SetDark(d))),
                    CcResult::ToggleStage => Press::eaten(Some(Action::ToggleStageManager)),
                    CcResult::None => Press::eaten(None),
                };
            }
            self.cc = None;
            if matches!(self.menubar.hit(p), Some(Hit::ControlCenter | Hit::Wifi)) {
                return Press::eaten(None);
            }
            if self.menubar.hit(p).is_none() {
                return Press::eaten(None);
            }
        }
        if self.notifs.center_open.is_some() {
            if contains(self.notifs.center_rect, p) {
                self.notifs.click(p);
                return Press::eaten(None);
            }
            self.notifs.center_open = None;
            if matches!(self.menubar.hit(p), Some(Hit::Clock)) || self.menubar.hit(p).is_none() {
                return Press::eaten(None);
            }
        }
        if self.notifs.hit(p) {
            return Press {
                consumed: true,
                action: None,
                closed: self.notifs.click(p),
            };
        }
        if !self.fullscreen {
            if let Some(hit) = self.menubar.hit(p) {
                match hit {
                    Hit::Menu(i) => self.open_menu(i, wins),
                    Hit::ControlCenter | Hit::Wifi => {
                        self.close_popups();
                        self.poller.poke();
                        let st = self.poller.get();
                        let mut cc = ControlCenter::new(self.out_size.0, MENUBAR_H, &st);
                        // the menu bar Wi-Fi icon opens straight into the network list
                        if hit == Hit::Wifi {
                            cc.open_detail(super::cc_detail::Pane::Wifi);
                        }
                        self.cc = Some(cc);
                    }
                    Hit::Input => return Press::eaten(Some(Action::NextLayout)),
                    Hit::Clock => {
                        self.close_popups();
                        self.notifs.center_open = Some(std::time::Instant::now());
                    }
                }
                return Press::eaten(None);
            }
            if p.y < MENUBAR_H as f64 {
                return Press::eaten(None);
            }
            if contains(
                self.dock
                    .hover_zone(cfg.dock_icon_size, cfg.dock_magnification),
                p,
            ) {
                self.dock.pressed = self.dock.item_at(p);
                let a = self.dock.click(p, right, &self.res);
                return Press::eaten(a);
            }
        }
        Press::default()
    }

    pub fn release(&mut self) {
        self.dock.pressed = None;
        self.widgets.release();
        if let Some(cc) = &mut self.cc {
            cc.release(&self.poller);
        }
    }

    pub fn open_spotlight(&mut self) {
        self.close_popups();
        self.spotlight = if self.spotlight.is_some() {
            None
        } else {
            Some(Spotlight::new())
        };
    }

    /// Keyboard input while a shell surface grabs the keyboard.
    pub fn key(&mut self, sym: Keysym, text: Option<String>) -> Option<Action> {
        if self.gallery.is_some() {
            if matches!(sym.raw(), keysyms::KEY_Escape | keysyms::KEY_Return) {
                self.gallery = None;
            }
            return None;
        }
        if let Some(a) = &mut self.auth {
            return match a.key(sym, text) {
                Some(super::auth_dialog::Outcome::Submit(pw)) => Some(Action::AuthSubmit(pw)),
                Some(super::auth_dialog::Outcome::Cancel) => Some(Action::AuthCancel),
                None => None,
            };
        }
        if let Some(l) = &mut self.launchpad {
            return l.key(sym, text, &self.res).map(Action::Launch);
        }
        if let Some(c) = &mut self.clip_picker {
            return match c.key(sym, self.clip_history.len()) {
                Some(Some(i)) => Some(Action::PasteHistory(i)),
                Some(None) => {
                    self.clip_picker = None;
                    None
                }
                None => None,
            };
        }
        if let Some(cc) = &mut self.cc {
            if cc.wants_keyboard() {
                cc.key(sym.raw(), text, &self.poller);
                return None;
            }
        }
        let s = self.spotlight.as_mut()?;
        match sym.raw() {
            keysyms::KEY_Escape => self.spotlight = None,
            keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
                if s.current().map(|c| c == super::spotlight::CLAUDE).unwrap_or(false) {
                    // the answer shows inside Spotlight, which stays open
                    return (!s.query.trim().is_empty()).then(|| Action::AskClaude(s.query.clone()));
                }
                let a = s.current().cloned().map(|id| match id.strip_prefix(super::spotlight::FILE) {
                    Some(path) => Action::OpenPath(path.into()),
                    None => Action::Launch(id),
                });
                self.spotlight = None;
                return a;
            }
            keysyms::KEY_Down | keysyms::KEY_Tab => {
                s.selected = (s.selected + 1).min(s.results.len().saturating_sub(1))
            }
            keysyms::KEY_Up => s.selected = s.selected.saturating_sub(1),
            keysyms::KEY_BackSpace => {
                s.query.pop();
                s.selected = 0;
                s.update(&self.res);
            }
            _ => {
                if let Some(t) =
                    text.filter(|t| t.chars().all(|c| !c.is_control()) && !t.is_empty())
                {
                    s.query.push_str(&t);
                    s.selected = 0;
                    s.update(&self.res);
                }
            }
        }
        None
    }

    pub fn show_shot_preview(
        &mut self,
        thumb: Option<super::draw::tiny_skia::Pixmap>,
        path: Option<std::path::PathBuf>,
    ) {
        self.shot_preview = Some(ShotPreview {
            at: std::time::Instant::now(),
            thumb,
            path,
            layer: Default::default(),
            rect: Rectangle::default(),
        });
    }

    pub fn invalidate_wallpaper(&mut self) {
        self.walls.clear();
    }

    pub fn set_dark(&mut self, dark: bool) {
        self.theme.dark = dark;
    }

    fn wallpaper(
        &mut self,
        r: &mut GlesRenderer,
        name: &str,
        size: (i32, i32),
        cfg: &Config,
    ) -> Option<&WallpaperTex> {
        let stale = self
            .walls
            .get(name)
            .map(|w| w.size != size || w.dark != self.theme.dark)
            .unwrap_or(true);
        if stale {
            let t0 = std::time::Instant::now();
            let wp = Wallpaper::new(
                &cfg.wallpaper,
                size.0 as u32,
                size.1 as u32,
                self.theme.dark,
            );
            // only the wallpaper itself is opaque; glass samples of the blur get rounded (transparent) corners
            let import = |r: &mut GlesRenderer,
                          data: &[u8],
                          w: u32,
                          h: u32,
                          opaque: bool|
             -> Option<TextureBuffer<GlesTexture>> {
                let tex = r
                    .import_memory(data, Fourcc::Abgr8888, (w as i32, h as i32).into(), false)
                    .ok()?;
                let region =
                    opaque.then(|| vec![Rectangle::from_size((w as i32, h as i32).into())]);
                Some(TextureBuffer::from_texture(
                    r,
                    tex,
                    1,
                    Transform::Normal,
                    region,
                ))
            };
            let tex = import(r, &wp.rgba, wp.w, wp.h, true)?;
            let blur = import(r, &wp.blur, wp.blur_w, wp.blur_h, false)?;
            crate::memlog("wallpaper generated");
            let dark_text = wp.luminance(0, 0, wp.w, MENUBAR_H as u32) > 0.62;
            crate::trim_heap();
            let small = image::imageops::thumbnail(
                &image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(wp.w, wp.h, &wp.rgba[..]).unwrap(),
                384,
                216,
            );
            self.wall_thumb =
                super::apps::pixmap_from_rgba(small.as_raw(), small.width(), small.height());
            tracing::info!(
                "wallpaper {}x{} ready in {:?}",
                size.0,
                size.1,
                t0.elapsed()
            );
            self.walls.insert(
                name.to_string(),
                WallpaperTex {
                    size,
                    dark: self.theme.dark,
                    tex,
                    blur,
                    blur_size: (wp.blur_w, wp.blur_h),
                    dark_text,
                },
            );
        }
        self.walls.get(name)
    }

    /// Wallpaper element plus its static blur (fallback glass source) and
    /// whether menu bar text should be dark.
    pub fn background(
        &mut self,
        r: &mut GlesRenderer,
        output: &str,
        size: (i32, i32),
        cfg: &Config,
    ) -> Option<(WayhoeElement, TextureBuffer<GlesTexture>, (u32, u32), bool)> {
        if self.shaders.is_none() {
            match Shaders::compile(r) {
                Ok(s) => self.shaders = Some(s),
                Err(err) => {
                    tracing::error!("shader compile failed: {err:?}");
                    return None;
                }
            }
        }
        // generated at device resolution, shown at the logical size
        let s = crate::render::render_scale();
        let phys = ((size.0 as f64 * s).round() as i32, (size.1 as f64 * s).round() as i32);
        let wall = self.wallpaper(r, output, phys, cfg)?;
        let el = TextureRenderElement::from_texture_buffer(
            (0.0, 0.0),
            &wall.tex,
            None,
            None,
            Some(smithay::utils::Size::from(size)),
            Kind::Unspecified,
        );
        Some((el.into(), wall.blur.clone(), wall.blur_size, wall.dark_text))
    }

    /// Live blurred copy of `below` for glass; None if the GPU path failed.
    pub fn backdrop(
        &mut self,
        r: &mut GlesRenderer,
        size: (i32, i32),
        below: &[WayhoeElement],
    ) -> Option<(TextureBuffer<GlesTexture>, (u32, u32))> {
        let s = crate::render::render_scale();
        let size = ((size.0 as f64 * s).round() as i32, (size.1 as f64 * s).round() as i32);
        let want = smithay::utils::Size::from(size);
        if self
            .backdrop
            .as_ref()
            .map(|b| b.size() != want)
            .unwrap_or(true)
        {
            self.backdrop = crate::blur::Backdrop::new(r, want, s)
                .map_err(|e| tracing::warn!("live blur disabled: {e:?}"))
                .ok();
        }
        let b = self.backdrop.as_mut()?;
        match b.capture(r, below) {
            Ok(t) => Some((t, ((size.0 / 4) as u32, (size.1 / 4) as u32))),
            Err(e) => {
                tracing::warn!("live blur failed, using wallpaper blur: {e}");
                self.backdrop = None;
                None
            }
        }
    }

    /// Desktop widgets (they sit on the wallpaper, so the static blur is exact).
    pub fn render_widgets(&mut self, r: &mut GlesRenderer, cfg: &Config, blur: &TextureBuffer<GlesTexture>, blur_size: (u32, u32)) -> Vec<WayhoeElement> {
        let mut out = vec![];
        let Some(shaders) = self.shaders.as_ref() else { return out };
        if cfg.widgets.is_empty() {
            return out;
        }
        let glass = GlassCtx { shaders, blur, blur_size };
        let st = self.poller.get();
        self.widgets.render(r, &self.res, self.theme, &cfg.widgets, cfg, &st, &glass, &mut out);
        out
    }

    /// Lock screen over the wallpaper (glass samples the static wallpaper blur).
    pub fn render_lock(
        &mut self,
        r: &mut GlesRenderer,
        size: (i32, i32),
        cfg: &Config,
        blur: TextureBuffer<GlesTexture>,
        blur_size: (u32, u32),
    ) -> Vec<WayhoeElement> {
        let mut out = vec![];
        let (Some(shaders), Some(lock)) = (self.shaders.as_ref(), self.lock.as_mut()) else {
            return out;
        };
        let glass = GlassCtx {
            shaders,
            blur: &blur,
            blur_size,
        };
        lock.render(
            r,
            &self.res,
            self.theme,
            size,
            cfg.clock_24h,
            &glass,
            &mut out,
        );
        out
    }

    /// Shell elements (menu bar, Dock, panels) for the primary output, front first.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        r: &mut GlesRenderer,
        size: (i32, i32),
        wins: &[WinInfo],
        cfg: &Config,
        blur: TextureBuffer<GlesTexture>,
        blur_size: (u32, u32),
        dark_text: bool,
    ) -> Vec<WayhoeElement> {
        let mut top = vec![];
        if self.shaders.is_none() {
            return top;
        }
        self.out_size = size;
        let shaders = self.shaders.take().unwrap();
        let glass = GlassCtx {
            shaders: &shaders,
            blur: &blur,
            blur_size,
        };
        let theme = self.theme;
        let res = &self.res;

        if let Some(sel) = &self.shot_select {
            // dim everything but the selection
            let (w, h) = size;
            let dim = [0.0, 0.0, 0.0, 0.32];
            match sel.rect() {
                Some(rc) => {
                    top.push(
                        shaders
                            .rrect(rc, 0.0, 1.0, [0.0; 4], [1.0, 1.0, 1.0, 0.9])
                            .into(),
                    );
                    let parts = [
                        Rectangle::new((0, 0).into(), (w, rc.loc.y).into()),
                        Rectangle::new(
                            (0, rc.loc.y + rc.size.h).into(),
                            (w, h - rc.loc.y - rc.size.h).into(),
                        ),
                        Rectangle::new((0, rc.loc.y).into(), (rc.loc.x, rc.size.h).into()),
                        Rectangle::new(
                            (rc.loc.x + rc.size.w, rc.loc.y).into(),
                            (w - rc.loc.x - rc.size.w, rc.size.h).into(),
                        ),
                    ];
                    for part in parts.into_iter().filter(|r| r.size.w > 0 && r.size.h > 0) {
                        top.push(shaders.rrect(part, 0.0, 0.0, dim, [0.0; 4]).into());
                    }
                }
                None => top.push(
                    shaders
                        .rrect(
                            Rectangle::from_size((w, h).into()),
                            0.0,
                            0.0,
                            [0.0, 0.0, 0.0, 0.12],
                            [0.0; 4],
                        )
                        .into(),
                ),
            }
        }
        if let Some(sp) = &mut self.shot_preview {
            let t = sp.at.elapsed().as_secs_f32();
            if t > 5.0 {
                self.shot_preview = None;
            } else if let Some(thumb) = &sp.thumb {
                let (tw, th) = (thumb.width() as i32, thumb.height() as i32);
                let slide = ((1.0 - super::ease_out(t / 0.3)) * 300.0) as i32;
                let fade = 1.0 - ((t - 4.6) / 0.4).clamp(0.0, 1.0);
                sp.rect = Rectangle::new(
                    (
                        size.0 - tw - 24 + slide,
                        size.1 - th - 24 - super::dock::Dock::reserved(cfg.dock_icon_size),
                    )
                        .into(),
                    (tw, th).into(),
                );
                let thumb = thumb.clone();
                sp.layer.update(super::hash_of((tw, th)), sp.rect, |p| {
                    super::draw::blit(p, &thumb, 0.0, 0.0, tw as f32, th as f32, 1.0);
                    super::draw::stroke_rrect(
                        p,
                        0.5,
                        0.5,
                        tw as f32 - 1.0,
                        th as f32 - 1.0,
                        6.0,
                        1.0,
                        super::draw::Rgba::hex(0xffffff, 0.8),
                    );
                });
                if let Some(e) = sp.layer.element(r, fade) {
                    top.push(e);
                }
                top.push(glass.shadow(sp.rect, 6.0, fade));
            }
        }
        if let Some(a) = &mut self.auth {
            a.render(r, res, theme, size, &glass, &mut top);
        }
        if self.launchpad.as_ref().map(|l| l.closed()).unwrap_or(false) {
            self.launchpad = None;
            // the grid decoded every app icon; the Dock needs only a few
            self.res.trim();
            crate::trim_heap();
        }
        if let Some(l) = &mut self.launchpad {
            l.render(r, res, theme, size, &glass, &mut top);
        }
        if let Some(c) = &mut self.clip_picker {
            c.render(r, res, theme, size, &self.clip_history, &glass, &mut top);
        }
        if let Some(s) = &mut self.spotlight {
            s.render(r, res, theme, size, &glass, &mut top);
        }
        if let Some(s) = &mut self.switcher {
            s.render(r, res, theme, size, &glass, &mut top);
        }
        // an app menu's contents can arrive after it opened (AboutToShow)
        if let (Some(m), Some((_, nodes))) = (&self.menu, &self.app_menu) {
            if let Some(n) = m.owner.checked_sub(2).and_then(|i| nodes.iter().filter(|n| !n.label.is_empty()).nth(i)) {
                let items = menubar::app_menu_items(n);
                if format!("{items:?}") != format!("{:?}", m.items) {
                    let (owner, loc, opened) = (m.owner, m.rect.loc, m.opened);
                    let mut fresh = DropMenu::new(res, owner, loc.x, loc.y, items);
                    fresh.opened = opened;
                    self.menu = Some(fresh);
                }
            }
        }
        if let Some(m) = &mut self.menu {
            m.render(r, res, theme, &glass, &mut top);
        }
        if let Some(g) = &mut self.gallery {
            g.render(r, res, theme, &cfg.widgets, &glass, &mut top);
        }
        let status = self.poller.get();
        if let Some(cc) = &mut self.cc {
            cc.stage_on = self.stage_manager;
            cc.render(r, res, theme, &status, self.notifs.dnd, &glass, &mut top);
        }
        if let Some(since) = self.recording {
            let s = since.elapsed().as_secs();
            let t = format!("●  {}:{:02}", s / 60, s % 60);
            let rect = Rectangle::new(((size.0 - 96) / 2, MENUBAR_H + 8).into(), (96, 26).into());
            self.rec_layer.update(super::hash_of(&t), rect, |p| {
                super::draw::fill_rrect(p, 0.0, 0.0, 96.0, 26.0, 13.0, super::draw::Rgba::hex(0xff3b30, 0.92));
                let w = res.fonts.width(&t, 12.0, super::draw::Weight::Semibold);
                res.fonts.draw(p, &t, (96.0 - w) / 2.0, 17.5, 12.0, super::draw::Weight::Semibold, super::draw::Rgba::hex(0xffffff, 1.0));
            });
            if let Some(e) = self.rec_layer.element(r, 1.0) {
                top.push(e);
            }
        }
        if let Some(t) = &self.perf {
            let w = res.fonts.width(t, 12.0, super::draw::Weight::Semibold) as i32 + 24;
            let rect = Rectangle::new((size.0 - w - 12, MENUBAR_H + 8).into(), (w, 26).into());
            self.perf_layer.update(super::hash_of((t, w)), rect, |p| {
                super::draw::fill_rrect(p, 0.0, 0.0, w as f32, 26.0, 8.0, super::draw::Rgba::hex(0x000000, 0.72));
                res.fonts.draw(p, t, 12.0, 17.5, 12.0, super::draw::Weight::Semibold, super::draw::Rgba::hex(0x30d158, 1.0));
            });
            if let Some(e) = self.perf_layer.element(r, 1.0) {
                top.push(e);
            }
        }
        if let Some(o) = &mut self.osd {
            if o.alive() {
                o.render(r, res, theme, size.0, &glass, &mut top);
            }
        }
        if self.osd.as_ref().map(|o| !o.alive()).unwrap_or(false) {
            self.osd = None;
        }
        for c in self.notifs.tick() {
            // expirations are reported through `take_expired`
            self.expired.push(c);
        }
        // banners make room for the volume/brightness HUD
        let osd_h = if self.osd.is_some() { 66 } else { 0 };
        self.notifs
            .render(r, res, theme, size.0, osd_h, &glass, &mut top);
        if !self.fullscreen {
            self.dock.render(
                r,
                res,
                theme,
                size,
                &cfg.dock,
                wins,
                cfg.dock_icon_size,
                cfg.dock_magnification,
                &glass,
                &mut top,
            );
            let app = wins
                .iter()
                .find(|w| w.focused)
                .map(|w| res.app_name(&w.app_id))
                .unwrap_or_default();
            let open = self.menu.as_ref().map(|m| m.owner);
            self.menubar.render(
                r,
                res,
                theme,
                size.0,
                &app,
                open,
                &status,
                dark_text,
                cfg.clock_24h,
                self.input_label.clone(),
                &self.app_menu.as_ref().map(|(_, n)| n.iter().filter(|n| !n.label.is_empty()).map(|n| n.label.clone()).collect::<Vec<_>>()).unwrap_or_default(),
                &mut top,
            );
        }
        if let Some(p) = self.snap_preview {
            top.push(
                shaders
                    .rrect(
                        p,
                        cfg.corner_radius,
                        1.0,
                        [1.0, 1.0, 1.0, 0.18],
                        [1.0, 1.0, 1.0, 0.45],
                    )
                    .into(),
            );
        }
        self.shaders = Some(shaders);
        top
    }
}
