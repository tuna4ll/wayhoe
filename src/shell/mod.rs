//! The built-in desktop shell: menu bar, Dock, Control Center, notifications,
//! app switcher and Spotlight. Everything is drawn on the CPU into cached
//! buffers, on top of GPU glass panels.
pub mod apps;
pub mod auth_dialog;
pub mod cc_detail;
pub mod clipboard;
pub mod control_center;
pub mod deco;
pub mod dock;
pub mod draw;
pub mod filesearch;
pub mod ics;
pub mod launchpad;
pub mod lock;
pub mod menu;
pub mod menubar;
pub mod netparse;
pub mod notifications;
pub mod osd;
pub mod spotlight;
pub mod switcher;
pub mod ui;
pub mod wallpaper;
pub mod weather;
pub mod widgets;

use crate::render::{GlassStyle, Shaders, WayhoeElement};
use draw::{tiny_skia::Pixmap, Fonts, Rgba};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                texture::TextureBuffer,
                Kind,
            },
            gles::{GlesRenderer, GlesTexture},
        },
    },
    utils::{Logical, Point, Rectangle, Transform},
};
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
};

pub use ui::Ui;

pub const MENUBAR_H: i32 = 24;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Theme {
    pub dark: bool,
    /// accessibility: reduce transparency
    pub solid: bool,
}

impl Theme {
    pub fn window_bg(&self) -> Rgba {
        if self.dark {
            Rgba::hex(0x2b2b2d, 1.0)
        } else {
            Rgba::hex(0xf5f5f7, 1.0)
        }
    }
    pub fn label(&self) -> Rgba {
        if self.dark {
            Rgba::hex(0xffffff, 0.88)
        } else {
            Rgba::hex(0x000000, 0.85)
        }
    }
    pub fn secondary(&self) -> Rgba {
        if self.dark {
            Rgba::hex(0xffffff, 0.55)
        } else {
            Rgba::hex(0x000000, 0.5)
        }
    }
    pub fn separator(&self) -> Rgba {
        if self.dark {
            Rgba::hex(0xffffff, 0.14)
        } else {
            Rgba::hex(0x000000, 0.12)
        }
    }
    pub fn accent(&self) -> Rgba {
        if self.dark {
            Rgba::hex(0x0a84ff, 1.0)
        } else {
            Rgba::hex(0x007aff, 1.0)
        }
    }
    /// Tile/button fill inside a glass panel.
    pub fn tile(&self) -> Rgba {
        if self.dark {
            Rgba::hex(0xffffff, 0.10)
        } else {
            Rgba::hex(0xffffff, 0.45)
        }
    }
    pub fn glass(&self, radius: f32) -> GlassStyle {
        if self.solid {
            return GlassStyle {
                radius,
                tint: if self.dark { [0.16, 0.16, 0.18, 0.96] } else { [0.95, 0.95, 0.97, 0.96] },
                rim: 0.08,
                refract: 0.0,
                alpha: 1.0,
            };
        }
        GlassStyle {
            radius,
            tint: if self.dark {
                [0.08, 0.08, 0.10, 0.30]
            } else {
                [1.0, 1.0, 1.0, 0.14]
            },
            rim: if self.dark { 0.30 } else { 0.55 },
            refract: 18.0,
            alpha: 1.0,
        }
    }
    /// More opaque glass for panels that float over windows.
    pub fn panel_glass(&self, radius: f32) -> GlassStyle {
        if self.solid {
            return self.glass(radius);
        }
        GlassStyle {
            tint: if self.dark {
                [0.12, 0.12, 0.14, 0.70]
            } else {
                [0.96, 0.96, 0.98, 0.62]
            },
            ..self.glass(radius)
        }
    }
}

pub fn hash_of(v: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

/// A cached CPU-drawn buffer, redrawn only when its key changes.
#[derive(Default)]
pub struct Layer {
    key: u64,
    buf: Option<MemoryRenderBuffer>,
    pub rect: Rectangle<i32, Logical>,
}

impl Layer {
    pub fn update(
        &mut self,
        key: u64,
        rect: Rectangle<i32, Logical>,
        draw: impl FnOnce(&mut Pixmap),
    ) {
        // HiDPI: draw at the next integer scale, the GPU scales fractional outputs
        let s = crate::render::render_scale().ceil().max(1.0) as u32;
        let key = hash_of((key, rect.size.w, rect.size.h, s));
        if self.buf.is_none() || self.key != key {
            if let Some(mut p) = Pixmap::new(rect.size.w.max(1) as u32 * s, rect.size.h.max(1) as u32 * s) {
                draw::with_draw_scale(s as f32, || draw(&mut p));
                // tiny-skia is premultiplied RGBA = DRM ABGR8888 on little endian
                self.buf = Some(MemoryRenderBuffer::from_slice(
                    p.data(),
                    Fourcc::Abgr8888,
                    (p.width() as i32, p.height() as i32),
                    s as i32,
                    Transform::Normal,
                    None,
                ));
                self.key = key;
            }
        }
        self.rect = rect;
    }

    pub fn element(&self, r: &mut GlesRenderer, alpha: f32) -> Option<WayhoeElement> {
        self.memory_element(r, alpha).map(WayhoeElement::from)
    }

    pub fn memory_element(
        &self,
        r: &mut GlesRenderer,
        alpha: f32,
    ) -> Option<MemoryRenderBufferRenderElement<GlesRenderer>> {
        let buf = self.buf.as_ref()?;
        MemoryRenderBufferRenderElement::from_buffer(
            r,
            self.rect.loc.to_f64().to_physical(crate::render::render_scale()),
            buf,
            Some(alpha),
            None,
            None,
            Kind::Unspecified,
        )
        .ok()
    }
}

/// What the shell asks the compositor to do.
#[derive(Debug, Clone)]
pub enum Action {
    Launch(String),
    Spawn(String),
    /// focus (and unminimize) the app's windows, or launch it
    ActivateApp(String),
    CloseFocused,
    QuitFocusedApp,
    QuitApp(String),
    HideFocusedApp,
    HideOthers,
    MinimizeFocused,
    ZoomFocused,
    FullscreenFocused,
    RaiseAll,
    SendKeys(Vec<u32>),
    SetDark(bool),
    Exit,
    ShowShortcuts,
    MissionControl,
    /// global menu item of the focused app
    AppMenu(i32),
    Zoom(i32),
    InvertColors,
    ToggleStageManager,
    EditWidgets,
    CycleAppWindows(bool),
    ShowDesktop,
    OpenFiles,
    AppExpose,
    ToggleRecording,
    /// tile the visible windows: 2 halves, 3 thirds or 4 quarters
    Arrange(usize),
    SetWidgets(Vec<String>),
    NextLayout,
    AskClaude(String),
    ClipboardHistory,
    PasteHistory(usize),
    Media(&'static str),
    Apps,
    Workspace(usize),
    WorkspaceRel(i32),
    MoveToWorkspace(usize),
    AuthSubmit(String),
    AuthCancel,
    Screenshot {
        region: bool,
        clipboard: bool,
    },
    OpenPath(std::path::PathBuf),
    Lock,
    /// lock, then suspend
    Sleep,
    /// volume/brightness: +n / -n percent, 0 toggles mute
    Volume(i32),
    Brightness(i32),
}

/// Window summary the shell needs.
#[derive(Clone, Debug, Hash)]
pub struct WinInfo {
    pub app_id: String,
    pub title: String,
    pub focused: bool,
    pub minimized: bool,
}

pub struct Resources {
    pub fonts: Fonts,
    pub icons: apps::IconTheme,
    pub apps: HashMap<String, apps::App>,
    icon_cache: std::cell::RefCell<HashMap<(String, u32), Option<std::rc::Rc<Pixmap>>>>,
}

impl Resources {
    pub fn new(icon_theme: &str) -> Self {
        let (fonts, (icons, apps)) = std::thread::scope(|s| {
            let icons = s.spawn(|| apps::IconTheme::new(icon_theme));
            let apps = s.spawn(apps::load_apps);
            (Fonts::load(), (icons.join().expect("icon index"), apps.join().expect("app list")))
        });
        crate::memlog("resources loaded");
        Resources {
            fonts,
            icons,
            apps,
            icon_cache: Default::default(),
        }
    }

    pub fn app_for(&self, app_id: &str) -> Option<&apps::App> {
        self.apps
            .get(app_id)
            .or_else(|| self.apps.values().find(|a| a.matches(app_id)))
    }

    /// Display name for a window's app_id.
    pub fn app_name(&self, app_id: &str) -> String {
        if app_id == "wayhoe-settings" {
            return "System Settings".into();
        }
        self.app_for(app_id)
            .map(|a| a.name.clone())
            .unwrap_or_else(|| {
                let base = app_id.rsplit('.').next().unwrap_or(app_id);
                let mut c = base.chars();
                c.next()
                    .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                    .unwrap_or_default()
            })
    }

    /// Forget cached icons and glyphs (they reload on demand).
    pub fn trim(&self) {
        self.icon_cache.borrow_mut().clear();
        self.fonts.trim();
    }

    /// Icon for a desktop id or app_id, cached per size.
    /// Icon names to try for an app id, best first.
    fn icon_names(&self, id: &str) -> Vec<String> {
        let app_icon = self.app_for(id).map(|a| a.icon.clone()).unwrap_or_else(|| if id == "wayhoe-settings" { "preferences-system".into() } else { String::new() });
        vec![app_icon, id.to_string(), id.to_lowercase(), "application-x-executable".into()]
    }

    /// Renders the icons of `ids` that aren't cached yet, in parallel.
    pub fn prewarm(&self, ids: &[String], size: u32) {
        let todo: Vec<(String, std::path::PathBuf)> = {
            let cache = self.icon_cache.borrow();
            ids.iter()
                .filter(|id| !cache.contains_key(&(id.to_string(), size)))
                .filter_map(|id| {
                    let path = self.icon_names(id).iter().filter(|n| !n.is_empty()).find_map(|n| self.icons.lookup(n))?;
                    Some((id.clone(), path))
                })
                .collect()
        };
        if todo.len() < 4 {
            return;
        }
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
        let chunk = todo.len().div_ceil(threads);
        let done: Vec<(String, Option<Pixmap>)> = std::thread::scope(|s| {
            let handles: Vec<_> = todo.chunks(chunk).map(|c| s.spawn(move || c.iter().map(|(id, p)| (id.clone(), apps::render_icon(p, size))).collect::<Vec<_>>())).collect();
            handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
        });
        let mut cache = self.icon_cache.borrow_mut();
        for (id, pix) in done {
            // a failed render falls back to the next name in icon()
            if let Some(p) = pix {
                let p = if self.is_app(&id) { apps::tiled(p) } else { p };
                cache.insert((id, size), Some(std::rc::Rc::new(p)));
            }
        }
    }

    /// App icons are put on tiles; others (the Trash, a notification's) not.
    fn is_app(&self, id: &str) -> bool {
        id == "wayhoe-settings" || self.app_for(id).is_some()
    }

    /// The first of `names` the theme has, cached; no generic fallback.
    pub fn named_icon(&self, names: &[&str], size: u32) -> Option<std::rc::Rc<Pixmap>> {
        let key = (names.join("\n"), size);
        if let Some(v) = self.icon_cache.borrow().get(&key) {
            return v.clone();
        }
        let pix = self.icons.load(names, size).map(std::rc::Rc::new);
        self.icon_cache.borrow_mut().insert(key, pix.clone());
        pix
    }

    pub fn icon(&self, id: &str, size: u32) -> Option<std::rc::Rc<Pixmap>> {
        let key = (id.to_string(), size);
        if let Some(v) = self.icon_cache.borrow().get(&key) {
            return v.clone();
        }
        let app_icon = self.app_for(id).map(|a| a.icon.clone()).unwrap_or_else(|| {
            if id == "wayhoe-settings" {
                "preferences-system".into()
            } else {
                String::new()
            }
        });
        let lower = id.to_lowercase();
        let pix = self
            .icons
            .load(&[&app_icon, id, &lower, "application-x-executable"], size)
            .map(|p| if self.is_app(id) { apps::tiled(p) } else { p })
            .map(std::rc::Rc::new);
        self.icon_cache.borrow_mut().insert(key, pix.clone());
        pix
    }
}

pub struct GlassCtx<'a> {
    pub shaders: &'a Shaders,
    pub blur: &'a TextureBuffer<GlesTexture>,
    pub blur_size: (u32, u32),
}

impl GlassCtx<'_> {
    pub fn panel(&self, area: Rectangle<i32, Logical>, style: &GlassStyle) -> WayhoeElement {
        self.shaders
            .glass(
                self.blur,
                wallpaper::BLUR_DIV as f64 / crate::render::render_scale(),
                self.blur_size,
                area,
                style,
            )
            .into()
    }
    pub fn shadow(
        &self,
        area: Rectangle<i32, Logical>,
        radius: f32,
        strength: f32,
    ) -> WayhoeElement {
        self.shaders
            .shadow(area, radius, 18.0, 6.0, [0.0, 0.0, 0.0, 0.28 * strength])
            .into()
    }
}

pub fn contains(r: Rectangle<i32, Logical>, p: Point<f64, Logical>) -> bool {
    r.to_f64().contains(p)
}

/// Simple ease-out used by all animations.
/// Critically-damped-ish spring (slight overshoot) after `secs`; ~1.0 by 0.45 s.
pub fn spring(secs: f32) -> f32 {
    let (zeta, omega) = (0.78f32, 14.0f32);
    let wd = omega * (1.0 - zeta * zeta).sqrt();
    let t = secs.max(0.0);
    1.0 - (-zeta * omega * t).exp() * ((wd * t).cos() + zeta * omega / wd * (wd * t).sin())
}

pub const SPRING_SECS: f32 = 0.5;

pub fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

#[cfg(test)]
mod spring_tests {
    #[test]
    fn spring_settles_with_small_overshoot() {
        assert!(super::spring(0.0).abs() < 1e-6);
        let peak = (0..100).map(|i| super::spring(i as f32 * 0.005)).fold(0.0f32, f32::max);
        assert!(peak > 1.0 && peak < 1.06, "peak {peak}");
        assert!((super::spring(super::SPRING_SECS) - 1.0).abs() < 0.01);
    }
}
