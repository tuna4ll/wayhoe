use std::{
    cell::{RefCell, RefMut},
    ffi::OsString,
    sync::Arc,
    time::Instant,
};

use smithay::{
    desktop::{layer_map_for_output, PopupManager, Space, Window, WindowSurfaceType},
    input::{keyboard::XkbConfig, pointer::CursorImageStatus, Seat, SeatState},
    output::Output,
    reexports::{
        calloop::{generic::Generic, Interest, LoopHandle, LoopSignal, Mode, PostAction},
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecoMode,
            shell::server::xdg_toplevel,
        },
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::wl_surface::WlSurface,
            Display, DisplayHandle,
        },
    },
    utils::{Clock, Logical, Monotonic, Point, Rectangle, Serial, Size, SERIAL_COUNTER},
    wayland::{
        compositor::{CompositorClientState, CompositorState},
        cursor_shape::CursorShapeManagerState,
        dmabuf::{DmabufGlobal, DmabufState},
        fractional_scale::FractionalScaleManagerState,
        keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState,
        output::OutputManagerState,
        pointer_constraints::PointerConstraintsState,
        pointer_gestures::PointerGesturesState,
        presentation::PresentationState,
        relative_pointer::RelativePointerManagerState,
        selection::{
            data_device::DataDeviceState, primary_selection::PrimarySelectionState,
            wlr_data_control::DataControlState,
        },
        shell::{
            wlr_layer::WlrLayerShellState,
            xdg::{decoration::XdgDecorationState, XdgShellState},
        },
        shm::ShmState,
        single_pixel_buffer::SinglePixelBufferState,
        socket::ListeningSocketSource,
        tablet_manager::TabletManagerState,
        viewporter::ViewporterState,
        xdg_activation::XdgActivationState,
    },
};

use crate::{
    backend::Backend,
    config::Config,
    cursor::Cursor,
    shell::{deco::TITLEBAR_H, dock::Dock, Ui, WinInfo, MENUBAR_H},
};

/// Per-window compositor state, stored in the window's user data.
#[derive(Default)]
pub struct WinData {
    /// geometry before zoom / snap / fullscreen, restored on toggle
    pub restore: Option<Rectangle<i32, Logical>>,
    pub zoomed: bool,
    pub snapped: bool,
    pub fullscreen: bool,
    pub anim: Option<WinAnim>,
    /// where the window was when it was minimized
    pub min_loc: Option<Point<i32, Logical>>,
    /// Stage Manager: shown in the strip, since when it changed, its slot
    pub in_strip: bool,
    pub strip_since: Option<Instant>,
    pub last_slot: Option<Rectangle<i32, Logical>>,
    /// the client's latest frame (same texture the renderer holds) and where it
    /// sits relative to the window location: the close animation of apps that
    /// quit on their own
    pub last_frame: Option<(smithay::backend::renderer::gles::GlesTexture, Rectangle<i32, Logical>)>,
    pub hover_buttons: bool,
    pub deco: crate::shell::Layer,
    /// cached so the damage tracker sees a stable element
    pub shadow: Option<(
        u64,
        smithay::backend::renderer::gles::element::PixelShaderElement,
    )>,
    pub border: Option<(
        u64,
        smithay::backend::renderer::gles::element::PixelShaderElement,
    )>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum AnimKind {
    Open,
    Minimize,
    Restore,
}

#[derive(Clone, Copy, Debug)]
pub struct WinAnim {
    pub kind: AnimKind,
    pub start: Instant,
    /// where minimize goes to / restore comes from (the Dock icon)
    pub target: Point<i32, Logical>,
}

impl WinAnim {
    pub fn new(kind: AnimKind, target: Point<i32, Logical>) -> Self {
        WinAnim { kind, start: Instant::now(), target }
    }

    pub fn duration(&self) -> f32 {
        if self.kind == AnimKind::Open { 0.22 } else { 0.34 }
    }

    pub fn done(&self) -> bool {
        self.start.elapsed().as_secs_f32() >= self.duration()
    }

    /// (scale, center offset toward the target 0..1, alpha) at this moment.
    pub fn sample(&self) -> (f64, f64, f32) {
        let t = (self.start.elapsed().as_secs_f32() / self.duration()).clamp(0.0, 1.0);
        let e = crate::shell::ease_out(t) as f64;
        match self.kind {
            AnimKind::Open => (0.94 + 0.06 * e, 0.0, e as f32),
            // ease-in toward the Dock, shrinking to a sliver
            AnimKind::Minimize => {
                let k = (t * t) as f64;
                (1.0 - 0.9 * k, k, 1.0 - (k as f32 * 0.7))
            }
            AnimKind::Restore => (0.1 + 0.9 * e, 1.0 - e, 0.3 + 0.7 * e as f32),
        }
    }
}

impl WinData {
    pub fn animating(&self) -> bool {
        self.anim.is_some()
    }
}

pub fn win_data(w: &Window) -> RefMut<'_, WinData> {
    w.user_data()
        .insert_if_missing(|| RefCell::new(WinData::default()));
    w.user_data()
        .get::<RefCell<WinData>>()
        .unwrap()
        .borrow_mut()
}

/// The window's main surface (xdg toplevel or X11).
pub fn surface_of(w: &Window) -> Option<WlSurface> {
    use smithay::wayland::seat::WaylandFocus;
    w.wl_surface().map(|s| s.into_owned())
}

/// Sends a new size to the client (xdg configure or X11 configure).
pub fn configure_size(w: &Window, loc: Point<i32, Logical>, size: Size<i32, Logical>) {
    if let Some(t) = w.toplevel() {
        t.with_pending_state(|s| s.size = Some(size));
        t.send_pending_configure();
    } else if let Some(x) = w.x11_surface() {
        let _ = x.configure(Rectangle::new(loc, size));
    }
}

pub fn is_ssd(w: &Window) -> bool {
    if let Some(x) = w.x11_surface() {
        // X11 windows without their own decorations get our title bar
        return !x.is_decorated() && !x.is_override_redirect();
    }
    w.toplevel()
        .map(|t| t.with_pending_state(|s| s.decoration_mode) == Some(DecoMode::ServerSide))
        .unwrap_or(false)
}

/// Extra height drawn above the client geometry.
pub fn deco_h(w: &Window) -> i32 {
    if is_ssd(w) && !win_data(w).fullscreen {
        TITLEBAR_H
    } else {
        0
    }
}

/// app_id, or the title for clients that never set one (e.g. vkcube).
pub fn app_id(w: &Window) -> String {
    let id = raw_app_id(w);
    if id.is_empty() {
        title(w)
    } else {
        id
    }
}

fn raw_app_id(w: &Window) -> String {
    if let Some(x) = w.x11_surface() {
        return x.class();
    }
    w.toplevel()
        .and_then(|t| {
            smithay::wayland::compositor::with_states(t.wl_surface(), |s| {
                s.data_map
                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                    .and_then(|d| d.lock().unwrap().app_id.clone())
            })
        })
        .unwrap_or_default()
}

pub fn title(w: &Window) -> String {
    if let Some(x) = w.x11_surface() {
        return x.title();
    }
    w.toplevel()
        .and_then(|t| {
            smithay::wayland::compositor::with_states(t.wl_surface(), |s| {
                s.data_map
                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                    .and_then(|d| d.lock().unwrap().title.clone())
            })
        })
        .unwrap_or_default()
}

/// What is under the pointer.
pub enum Under {
    Surface(WlSurface, Point<f64, Logical>),
    Titlebar(Window, Point<f64, Logical>),
    Edge(Window, xdg_toplevel::ResizeEdge),
}

pub struct Wayhoe {
    pub start_time: Instant,
    pub clock: Clock<Monotonic>,
    pub socket_name: OsString,
    pub display_handle: DisplayHandle,
    pub loop_handle: LoopHandle<'static, Wayhoe>,
    pub loop_signal: LoopSignal,

    pub space: Space<Window>,
    pub popups: PopupManager,
    /// toplevels that have not committed a buffer yet
    pub pending: Vec<Window>,
    pub minimized: Vec<Window>,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub xdg_decoration_state: XdgDecorationState,
    pub layer_shell_state: WlrLayerShellState,
    pub shm_state: ShmState,
    pub dmabuf_state: DmabufState,
    pub dmabuf_global: Option<DmabufGlobal>,
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<Wayhoe>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub data_control_state: DataControlState,
    pub xdg_activation_state: XdgActivationState,
    pub keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState,
    pub presentation_state: PresentationState,
    pub syncobj_state: Option<smithay::wayland::drm_syncobj::DrmSyncobjState>,
    _keep: (
        FractionalScaleManagerState,
        ViewporterState,
        CursorShapeManagerState,
        RelativePointerManagerState,
        PointerConstraintsState,
        PointerGesturesState,
        SinglePixelBufferState,
        TabletManagerState,
    ),

    pub seat: Seat<Self>,
    pub cursor_status: CursorImageStatus,
    pub cursor: Cursor,
    pub config: Config,
    pub ui: Ui,
    pub backend: Backend,
    pub nested: bool,
    pub super_down: bool,
    pub alt_down: bool,
    /// windows hidden by Show Desktop, restored by the next one
    pub desktop_shown: Vec<Window>,
    /// Mission Control limited to one app (App Exposé)
    pub mission_app: Option<String>,
    /// app ids by recency of focus
    pub mru: Vec<String>,
    pub dbus: Option<zbus::blocking::Connection>,
    pub xdisplay: Option<u32>,
    /// keycodes whose press we intercepted; their release is swallowed too
    pub suppressed: std::collections::HashSet<u32>,
    pub last_click: Option<(Instant, Point<f64, Logical>)>,
    pub config_mtime: Option<Option<std::time::SystemTime>>,
    pub last_input: Instant,
    pub idle_inhibitors: std::collections::HashSet<WlSurface>,
    pub idle_notifier: smithay::wayland::idle_notify::IdleNotifierState<Wayhoe>,
    pub auth_tx: Option<smithay::reexports::calloop::channel::Sender<Result<bool, String>>>,
    pub focus_before_lock: Option<WlSurface>,
    pub pending_shot: Option<crate::screenshot::Request>,
    pub portal: Option<zbus::blocking::Connection>,
    pub polkit: Option<zbus::blocking::Connection>,
    pub polkit_tx: Option<smithay::reexports::calloop::channel::Sender<bool>>,
    pub ws_current: usize,
    /// parked windows per desktop (the current one's slot is empty)
    pub ws_stash: Vec<Vec<(Window, Point<i32, Logical>)>>,
    /// (start, windows leaving, direction) of a desktop switch
    pub ws_anim: Option<(Instant, Vec<(Window, Point<i32, Logical>)>, i32)>,
    pub mission: Option<crate::workspaces::Mission>,
    pub swipe: Option<(u32, f64, f64)>,
    pub clip_tx: Option<smithay::reexports::calloop::channel::Sender<String>>,
    pub window_memory: crate::memory::WindowMemory,
    pub claude_tx: Option<smithay::reexports::calloop::channel::Sender<String>>,
    /// login-screen mode: the lock UI talks to greetd instead of PAM
    pub greeter: bool,
    /// outputs that must be redrawn (by name)
    pub dirty: std::collections::HashSet<String>,
    /// `wayhoe msg debug-panic`: panic in the next frame (tests crash isolation)
    pub debug_panic: bool,
    pub screencopy: Vec<crate::screencopy::Pending>,
    /// shared with the Settings portal
    pub dark_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// seconds since start (1 s tick)
    pub tick: u64,
    pub first_frame_logged: bool,
    /// corner the pointer rests in (0 tl, 1 tr, 2 bl, 3 br) and whether it fired
    pub hot_corner: Option<(u8, bool)>,
    /// recent horizontal pointer moves, for shake-to-find
    pub shake: std::collections::VecDeque<(Instant, f64)>,
    pub big_cursor_until: Option<Instant>,
    /// accessibility zoom factor (1 = off) and inverted colors
    pub zoom: f64,
    pub invert: bool,
    pub post: crate::postprocess::Post,
    /// close animation: windows to snapshot, their pictures, running ghosts
    pub close_requests: std::cell::RefCell<Vec<Window>>,
    pub snapshots: Vec<crate::ghost::Snapshot>,
    pub ghosts: Vec<crate::ghost::Ghost>,
    pub appmenus: crate::appmenu::AppMenus,
    pub registrar: Option<zbus::blocking::Connection>,
    pub stage_manager: bool,
    pub stage_manager_anim: Option<Instant>,
    pub frame_stats: crate::framestats::FrameStats,
    pub recorder: Option<crate::recorder::Recorder>,
    /// the renderer's context, to look up client textures outside rendering
    pub gl_context: Option<smithay::backend::renderer::ContextId<smithay::backend::renderer::gles::GlesTexture>>,
    /// X11 window manager, the xwayland_shell global and override-redirect windows
    pub xwm: Option<smithay::xwayland::X11Wm>,
    pub xwayland_shell: smithay::wayland::xwayland_shell::XWaylandShellState,
    pub x11_or: Vec<smithay::xwayland::X11Surface>,
    /// Xwayland launched but not ready yet; commands waiting for it
    pub xwm_starting: bool,
    pub deferred_spawn: Vec<String>,
    /// last pointer position (see active_output)
    pub pointer_pos: Point<f64, Logical>,
}

impl Wayhoe {
    pub fn new(
        loop_handle: LoopHandle<'static, Wayhoe>,
        loop_signal: LoopSignal,
        display: Display<Self>,
        nested: bool,
    ) -> Self {
        let dh = display.handle();
        let xwayland_shell = smithay::wayland::xwayland_shell::XWaylandShellState::new::<Self>(&dh);
        let clock = Clock::new();
        let config = Config::load();

        let compositor_state = CompositorState::new::<Self>(&dh);
        let xdg_shell_state = XdgShellState::new::<Self>(&dh);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&dh);
        let layer_shell_state = WlrLayerShellState::new::<Self>(&dh);
        let shm_state = ShmState::new::<Self>(&dh, vec![]);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&dh);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&dh);
        let data_control_state =
            DataControlState::new::<Self, _>(&dh, Some(&primary_selection_state), |_| true);
        let xdg_activation_state = XdgActivationState::new::<Self>(&dh);
        let keyboard_shortcuts_inhibit_state = KeyboardShortcutsInhibitState::new::<Self>(&dh);
        let presentation_state = PresentationState::new::<Self>(&dh, clock.id() as u32);
        let keep = (
            FractionalScaleManagerState::new::<Self>(&dh),
            ViewporterState::new::<Self>(&dh),
            CursorShapeManagerState::new::<Self>(&dh),
            RelativePointerManagerState::new::<Self>(&dh),
            PointerConstraintsState::new::<Self>(&dh),
            PointerGesturesState::new::<Self>(&dh),
            SinglePixelBufferState::new::<Self>(&dh),
            TabletManagerState::new::<Self>(&dh),
        );

        let mut seat: Seat<Self> = seat_state.new_wl_seat(&dh, "seat0");
        let xkb = XkbConfig {
            layout: &config.keyboard_layout,
            variant: &config.keyboard_variant,
            options: (!config.keyboard_options.is_empty()).then(|| config.keyboard_options.clone()),
            ..Default::default()
        };
        if seat.add_keyboard(xkb, 300, 30).is_err() {
            tracing::error!(
                "keyboard layout {:?} failed, falling back to us",
                config.keyboard_layout
            );
            seat.add_keyboard(XkbConfig::default(), 300, 30)
                .expect("default keymap");
        }
        seat.add_pointer();

        smithay::wayland::idle_inhibit::IdleInhibitManagerState::new::<Self>(&dh);
        let idle_notifier =
            smithay::wayland::idle_notify::IdleNotifierState::new(&dh, loop_handle.clone());
        crate::screencopy::init(&dh);
        crate::appmenu::init(&dh);
        crate::gtkmenu::init(&dh);
        let socket_name = Self::init_wayland_listener(display, &loop_handle);
        let cursor = Cursor::new(&config.cursor_theme, config.cursor_size);
        let ui = Ui::new(&config);

        Self {
            start_time: Instant::now(),
            clock,
            socket_name,
            display_handle: dh,
            loop_handle,
            loop_signal,
            space: Space::default(),
            popups: PopupManager::default(),
            pending: vec![],
            minimized: vec![],
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            layer_shell_state,
            shm_state,
            dmabuf_state: DmabufState::new(),
            dmabuf_global: None,
            output_manager_state,
            seat_state,
            data_device_state,
            primary_selection_state,
            data_control_state,
            xdg_activation_state,
            keyboard_shortcuts_inhibit_state,
            presentation_state,
            syncobj_state: None,
            _keep: keep,
            seat,
            cursor_status: CursorImageStatus::default_named(),
            cursor,
            config,
            ui,
            backend: Backend::None,
            nested,
            super_down: false,
            alt_down: false,
            desktop_shown: vec![],
            mission_app: None,
            mru: vec![],
            dbus: None,
            xdisplay: None,
            suppressed: Default::default(),
            last_click: None,
            config_mtime: None,
            last_input: Instant::now(),
            idle_inhibitors: Default::default(),
            idle_notifier,
            auth_tx: None,
            focus_before_lock: None,
            pending_shot: None,
            portal: None,
            polkit: None,
            polkit_tx: None,
            ws_current: 0,
            ws_stash: vec![vec![]],
            ws_anim: None,
            mission: None,
            swipe: None,
            clip_tx: None,
            window_memory: crate::memory::WindowMemory::load(),
            claude_tx: None,
            greeter: false,
            dirty: Default::default(),
            debug_panic: false,
            screencopy: vec![],
            dark_flag: Default::default(),
            tick: 0,
            first_frame_logged: false,
            hot_corner: None,
            shake: Default::default(),
            big_cursor_until: None,
            zoom: 1.0,
            invert: false,
            post: Default::default(),
            close_requests: Default::default(),
            snapshots: vec![],
            ghosts: vec![],
            appmenus: Default::default(),
            registrar: None,
            stage_manager: false,
            stage_manager_anim: None,
            frame_stats: Default::default(),
            recorder: None,
            gl_context: None,
            xwm: None,
            xwayland_shell,
            x11_or: vec![],
            xwm_starting: false,
            deferred_spawn: vec![],
            pointer_pos: Point::from((0.0, 0.0)),
        }
    }

    fn init_wayland_listener(
        display: Display<Wayhoe>,
        handle: &LoopHandle<'static, Wayhoe>,
    ) -> OsString {
        let listening_socket =
            ListeningSocketSource::new_auto().expect("failed to create wayland socket");
        let socket_name = listening_socket.socket_name().to_os_string();
        handle
            .insert_source(listening_socket, move |client_stream, _, state| {
                if let Err(err) = state
                    .display_handle
                    .insert_client(client_stream, Arc::new(ClientState::default()))
                {
                    tracing::warn!("error adding client: {err}");
                }
            })
            .expect("failed to init the wayland event source");
        handle
            .insert_source(
                Generic::new(display, Interest::READ, Mode::Level),
                |_, display, state| {
                    // Safety: we don't drop the display
                    unsafe {
                        if let Err(e) = display.get_mut().dispatch_clients(state) {
                            tracing::error!("dispatching clients failed: {e}");
                        }
                    }
                    Ok(PostAction::Continue)
                },
            )
            .unwrap();
        socket_name
    }

    /// "TR", "US", ... for the menu bar when more than one layout is configured.
    pub fn layout_label(&mut self) -> Option<String> {
        let codes: Vec<String> = self.config.keyboard_layout.split(',').map(|s| s.trim().to_string()).collect();
        if codes.len() < 2 {
            return None;
        }
        let kb = self.seat.get_keyboard()?;
        let idx = kb.with_xkb_state(self, |ctx| ctx.xkb().lock().map(|x| x.active_layout().0 as usize).unwrap_or(0));
        let code = codes.get(idx).cloned().unwrap_or_default();
        Some(code.split('(').next().unwrap_or("").to_uppercase())
    }

    /// Something visible changed: redraw every output soon.
    pub fn wake(&mut self) {
        for o in self.space.outputs() {
            self.dirty.insert(o.name());
        }
        self.wake_backend();
    }

    fn wake_backend(&mut self) {
        if let crate::backend::Backend::Udev(_) = self.backend {
            self.wake_udev();
        }
    }

    /// Does `output` need a new frame (damage or a running animation)?
    pub fn needs_render(&self, output: &Output) -> bool {
        self.dirty.contains(&output.name())
            || self.ui.animating()
            || self.ui.lock.as_ref().map(|_| true).unwrap_or(false) && self.ui.blanked
            || self.mission.as_ref().map(|m| m.animating()).unwrap_or(false)
            || self.ws_anim.is_some()
            || self.pending_shot.is_some()
            || !self.ghosts.is_empty()
            || self.stage_animating()
            || self.frame_stats.hud
            || self.recorder.is_some()
            || !self.close_requests.borrow().is_empty()
            || self.start_time.elapsed().as_secs_f32() < 1.0
            || self.big_cursor_until.map(|t| t.elapsed().as_secs_f32() < 0.4).unwrap_or(false)
            || self.big_cursor_until.map(|t| Instant::now() < t).unwrap_or(false)
            || self.space.elements().any(|w| win_data(w).animating())
    }

    pub fn output(&self) -> Option<Output> {
        self.space.outputs().next().cloned()
    }

    /// The output under the pointer (falls back to the primary one).
    /// Uses our own copy of the pointer position: grabs call this while
    /// smithay holds the pointer lock, so asking the pointer would deadlock.
    pub fn active_output(&self) -> Option<Output> {
        let p = self.pointer_pos;
        self.space
            .outputs()
            .find(|o| self.space.output_geometry(o).map(|g| g.to_f64().contains(p)).unwrap_or(false))
            .cloned()
            .or_else(|| self.output())
    }

    /// Geometry of the active output.
    pub fn output_geo(&self) -> Rectangle<i32, Logical> {
        self.active_output()
            .and_then(|o| self.space.output_geometry(&o))
            .unwrap_or_else(|| Rectangle::from_size((1920, 1080).into()))
    }

    /// Area windows may zoom or snap into: below the menu bar, above the Dock,
    /// minus layer-shell exclusive zones.
    pub fn usable_area(&self) -> Rectangle<i32, Logical> {
        let geo = self.output_geo();
        let primary = self.output();
        // only the primary output carries the menu bar and the Dock
        if let Some(o) = self.active_output().filter(|o| primary.as_ref() != Some(o)) {
            let zone = layer_map_for_output(&o).non_exclusive_zone();
            return Rectangle::new(zone.loc + geo.loc, zone.size);
        }
        let mut r = Rectangle::new(
            (geo.loc.x, geo.loc.y + MENUBAR_H).into(),
            (
                geo.size.w,
                geo.size.h - MENUBAR_H - Dock::reserved(self.config.dock_icon_size),
            )
                .into(),
        );
        if let Some(o) = self.output() {
            let zone = layer_map_for_output(&o).non_exclusive_zone();
            let zone = Rectangle::new(zone.loc + geo.loc, zone.size);
            r = r.intersection(zone).unwrap_or(r);
        }
        r
    }

    pub fn focused_surface(&self) -> Option<WlSurface> {
        self.seat.get_keyboard()?.current_focus()
    }

    /// The focused window's global menu: its address and top-level entries.
    pub fn focused_app_menu(&self) -> Option<(crate::appmenu::Address, Vec<crate::appmenu::Node>)> {
        use smithay::reexports::wayland_server::Resource;
        let s = self.focused_surface()?;
        let addr = self.appmenus.by_surface.get(&s.id())?;
        let nodes = self.appmenus.layouts.lock().unwrap().get(addr)?.clone();
        Some((addr.clone(), nodes))
    }

    pub fn focused_window(&self) -> Option<Window> {
        let f = self.focused_surface()?;
        self.space
            .elements()
            .find(|w| surface_of(w).as_ref() == Some(&f))
            .cloned()
    }

    pub fn window_for_surface(&self, s: &WlSurface) -> Option<Window> {
        self.space
            .elements()
            .chain(self.pending.iter())
            .chain(self.minimized.iter())
            .chain(self.ws_stash.iter().flatten().map(|(w, _)| w))
            .find(|w| surface_of(w).as_ref() == Some(s))
            .cloned()
    }

    pub fn focus_window(&mut self, w: Option<Window>, serial: Serial) {
        let keyboard = self.seat.get_keyboard().unwrap();
        if let Some(w) = &w {
            self.space.raise_element(w, true);
            let id = app_id(w);
            self.mru.retain(|a| a != &id);
            self.mru.insert(0, id);
        }
        for e in self.space.elements() {
            let active = Some(e) == w.as_ref();
            e.set_activated(active);
            if let Some(t) = e.toplevel() {
                t.send_pending_configure();
            }
        }
        if let (Some(wm), Some(x)) = (self.xwm.as_mut(), w.as_ref().and_then(|w| w.x11_surface())) {
            let _ = wm.raise_window(x);
        }
        keyboard.set_focus(self, w.as_ref().and_then(surface_of), serial);
    }

    /// Focus the topmost remaining window after the focused one went away.
    pub fn focus_top(&mut self) {
        let top = self.space.elements().rev().find(|w| !Self::minimizing(w)).cloned();
        self.focus_window(top, SERIAL_COUNTER.next_serial());
    }

    /// Hit test windows (topmost first), including server-side decorations
    /// and an invisible resize border.
    pub fn window_under(&self, pos: Point<f64, Logical>) -> Option<Under> {
        const BORDER: f64 = 6.0;
        if let Some((s, l)) = self.x11_popup_under(pos) {
            return Some(Under::Surface(s, l));
        }
        for w in self.space.elements().rev() {
            if Self::minimizing(w) || self.in_strip(w) {
                continue;
            }

            let Some(loc) = self.space.element_location(w) else {
                continue;
            };
            let geo = Rectangle::new(loc, w.geometry().size).to_f64();
            let dh = deco_h(w) as f64;
            let frame = Rectangle::new(
                (geo.loc.x, geo.loc.y - dh).into(),
                (geo.size.w, geo.size.h + dh).into(),
            );
            // popups and the surface itself, in surface-local coords
            let render_loc = (loc - w.geometry().loc).to_f64();
            if let Some((s, p)) = w.surface_under(pos - render_loc, WindowSurfaceType::ALL) {
                return Some(Under::Surface(s, p.to_f64() + render_loc));
            }
            if dh > 0.0
                && pos.x >= frame.loc.x
                && pos.x < frame.loc.x + frame.size.w
                && pos.y >= frame.loc.y
                && pos.y < geo.loc.y
            {
                return Some(Under::Titlebar(w.clone(), pos - frame.loc));
            }
            let d = win_data(w);
            if d.fullscreen || d.zoomed {
                continue;
            }
            drop(d);
            let outer = Rectangle::new(
                (frame.loc.x - BORDER, frame.loc.y - BORDER).into(),
                (frame.size.w + 2.0 * BORDER, frame.size.h + 2.0 * BORDER).into(),
            );
            if outer.contains(pos) && !frame.contains(pos) {
                use xdg_toplevel::ResizeEdge as E;
                let left = pos.x < frame.loc.x + 10.0;
                let right = pos.x > frame.loc.x + frame.size.w - 10.0;
                let top = pos.y < frame.loc.y + 10.0;
                let bottom = pos.y > frame.loc.y + frame.size.h - 10.0;
                let edge = match (top, bottom, left, right) {
                    (true, _, true, _) => E::TopLeft,
                    (true, _, _, true) => E::TopRight,
                    (_, true, true, _) => E::BottomLeft,
                    (_, true, _, true) => E::BottomRight,
                    (true, ..) => E::Top,
                    (_, true, ..) => E::Bottom,
                    (_, _, true, _) => E::Left,
                    _ => E::Right,
                };
                return Some(Under::Edge(w.clone(), edge));
            }
            if frame.contains(pos) {
                // inside the frame but outside the input region: block clicks-through
                return None;
            }
        }
        None
    }

    /// Layer-shell surfaces under the pointer for the given layers.
    pub fn layer_under(
        &self,
        pos: Point<f64, Logical>,
        layers: &[smithay::wayland::shell::wlr_layer::Layer],
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let o = self.output()?;
        let geo = self.space.output_geometry(&o)?;
        let map = layer_map_for_output(&o);
        for l in layers {
            for layer in map.layers_on(*l).rev() {
                let lg = map.layer_geometry(layer)?;
                let loc = (lg.loc + geo.loc).to_f64();
                if let Some((s, p)) = layer.surface_under(pos - loc, WindowSurfaceType::ALL) {
                    return Some((s, p.to_f64() + loc));
                }
            }
        }
        None
    }

    pub fn win_infos(&self) -> Vec<WinInfo> {
        let focused = self.focused_window();
        self.space
            .elements()
            .map(|w| (w, false))
            .chain(self.ws_stash.iter().flatten().map(|(w, _)| (w, false)))
            .chain(self.minimized.iter().map(|w| (w, true)))
            .map(|(w, minimized)| WinInfo {
                app_id: app_id(w),
                title: title(w),
                focused: Some(w) == focused.as_ref(),
                minimized,
            })
            .collect()
    }

    /// Place a freshly mapped window: centered in the usable area, cascaded
    /// if another window already sits there.
    pub fn place_new_window(&mut self, w: &Window) {
        let area = self.usable_area();
        // first window of an app goes back where it was last time
        let id = app_id(w);
        let others = self.space.elements().any(|o| app_id(o) == id);
        if let Some(f) = self.window_memory.get(&id).filter(|_| !others) {
            let dh = deco_h(w);
            let size = w.geometry().size;
            let x = f.loc.x.clamp(area.loc.x - size.w / 2, area.loc.x + area.size.w - size.w / 2);
            let y = (f.loc.y + dh).clamp(area.loc.y + dh, area.loc.y + area.size.h - 40);
            self.space.map_element(w.clone(), (x, y), true);
            return;
        }
        let size = w.geometry().size;
        let dh = deco_h(w);
        let mut loc = Point::from((
            area.loc.x + (area.size.w - size.w).max(0) / 2,
            area.loc.y + dh + (area.size.h - size.h - dh).max(0) / 2,
        ));
        // cascade away from windows whose center is (almost) the same
        let center = |l: Point<i32, Logical>, s: Size<i32, Logical>| (l.x + s.w / 2, l.y + s.h / 2);
        for _ in 0..20 {
            let (cx, cy) = center(loc, size);
            let taken = self.space.elements().any(|o| {
                self.space
                    .element_location(o)
                    .map(|ol| {
                        let (ox, oy) = center(ol, o.geometry().size);
                        (ox - cx).abs() < 30 && (oy - cy).abs() < 30
                    })
                    .unwrap_or(false)
            });
            if !taken {
                break;
            }
            loc += Point::from((28, 28));
        }
        self.space.map_element(w.clone(), loc, true);
    }

    /// Configure a window to fill `rect` (frame including the title bar).
    pub fn set_frame(&mut self, w: &Window, rect: Rectangle<i32, Logical>) {
        let dh = deco_h(w);
        let geo = Rectangle::new(
            (rect.loc.x, rect.loc.y + dh).into(),
            Size::from((rect.size.w, rect.size.h - dh)),
        );
        configure_size(w, geo.loc, geo.size);
        self.space.map_element(w.clone(), geo.loc, false);
    }

    pub fn frame_of(&self, w: &Window) -> Option<Rectangle<i32, Logical>> {
        let loc = self.space.element_location(w)?;
        let dh = deco_h(w);
        let s = w.geometry().size;
        Some(Rectangle::new(
            (loc.x, loc.y - dh).into(),
            (s.w, s.h + dh).into(),
        ))
    }

    pub fn toggle_zoom(&mut self, w: &Window) {
        let (zoomed, restore) = {
            let d = win_data(w);
            (d.zoomed, d.restore)
        };
        if let Some(t) = w.toplevel() {
            t.with_pending_state(|s| {
                if zoomed {
                    s.states.unset(xdg_toplevel::State::Maximized)
                } else {
                    s.states.set(xdg_toplevel::State::Maximized)
                }
            });
        } else if let Some(x) = w.x11_surface() {
            let _ = x.set_maximized(!zoomed);
        }
        if zoomed {
            win_data(w).zoomed = false;
            if let Some(r) = restore {
                self.set_frame(w, r);
            }
        } else {
            let frame = self.frame_of(w);
            {
                let mut d = win_data(w);
                if !d.snapped {
                    d.restore = frame;
                }
                d.zoomed = true;
                d.snapped = false;
            }
            let area = self.usable_area();
            self.set_frame(w, area);
        }
    }

    pub fn toggle_fullscreen(&mut self, w: &Window) {
        let fs = win_data(w).fullscreen;
        if let Some(x) = w.x11_surface() {
            let _ = x.set_fullscreen(!fs);
            if fs {
                let r = win_data(w).restore;
                win_data(w).fullscreen = false;
                if let Some(r) = r {
                    self.set_frame(w, r);
                }
            } else {
                let frame = self.frame_of(w);
                {
                    let mut d = win_data(w);
                    if !d.zoomed && !d.snapped {
                        d.restore = frame;
                    }
                    d.fullscreen = true;
                }
                let geo = self.output_geo();
                configure_size(w, geo.loc, geo.size);
                self.space.map_element(w.clone(), geo.loc, true);
            }
            return;
        }
        let Some(t) = w.toplevel() else { return };
        if fs {
            t.with_pending_state(|s| {
                s.states.unset(xdg_toplevel::State::Fullscreen);
                s.fullscreen_output = None;
            });
            let r = win_data(w).restore;
            win_data(w).fullscreen = false;
            if let Some(r) = r {
                self.set_frame(w, r);
            } else {
                t.send_pending_configure();
            }
        } else {
            let frame = self.frame_of(w);
            {
                let mut d = win_data(w);
                if !d.zoomed && !d.snapped {
                    d.restore = frame;
                }
                d.fullscreen = true;
            }
            let geo = self.output_geo();
            t.with_pending_state(|s| {
                s.states.set(xdg_toplevel::State::Fullscreen);
                s.size = Some(geo.size);
            });
            t.send_pending_configure();
            self.space.map_element(w.clone(), geo.loc, true);
        }
    }

    /// Starts the minimize animation; the window leaves the space when it ends.
    pub fn minimize(&mut self, w: &Window) {
        let Some(loc) = self.space.element_location(w) else { return };
        let target = self.dock_target(w);
        {
            let mut d = win_data(w);
            d.min_loc = Some(loc);
            d.anim = Some(WinAnim::new(AnimKind::Minimize, target));
        }
        self.focus_top();
    }

    /// Where a window's app sits in the Dock (minimize/restore animations).
    pub fn dock_target(&self, w: &Window) -> Point<i32, Logical> {
        let id = app_id(w);
        let id = self.ui.res.app_for(&id).map(|a| a.id.clone()).unwrap_or(id);
        self.ui.dock.icon_center(&id).unwrap_or_else(|| {
            let g = self.output_geo();
            (g.loc.x + g.size.w / 2, g.loc.y + g.size.h - 30).into()
        })
    }

    /// Ends finished window animations (minimize really hides the window).
    pub fn finish_window_anims(&mut self) {
        let done: Vec<(Window, AnimKind)> = self
            .space
            .elements()
            .filter_map(|w| {
                let a = win_data(w).anim?;
                a.done().then(|| (w.clone(), a.kind))
            })
            .collect();
        for (w, kind) in done {
            win_data(&w).anim = None;
            if kind == AnimKind::Minimize {
                self.space.unmap_elem(&w);
                self.minimized.retain(|m| m != &w);
                self.minimized.push(w);
            }
        }
    }

    pub fn minimizing(w: &Window) -> bool {
        win_data(w).anim.map(|a| a.kind == AnimKind::Minimize).unwrap_or(false)
    }

    pub fn unminimize(&mut self, w: &Window) {
        if let Some(i) = self.minimized.iter().position(|m| m == w) {
            let w = self.minimized.remove(i);
            let saved = win_data(&w).min_loc.take();
            let loc = saved
                .or_else(|| win_data(&w).restore.map(|r| r.loc + Point::from((0, deco_h(&w)))))
                .unwrap_or_else(|| self.usable_area().loc);
            self.space.map_element(w.clone(), loc, true);
            let target = self.dock_target(&w);
            win_data(&w).anim = Some(WinAnim::new(AnimKind::Restore, target));
        }
    }

    /// Sequoia-style arrangement: the `n` topmost windows side by side
    /// (2 halves, 3 columns) or in a 2x2 grid (4).
    pub fn arrange(&mut self, n: usize) {
        let wins: Vec<Window> = self.space.elements().rev().filter(|w| !Self::minimizing(w) && !self.in_strip(w)).take(n).cloned().collect();
        let area = self.usable_area();
        let gap = 8;
        let cells = arrange_cells(area, wins.len(), n, gap);
        for (w, cell) in wins.iter().zip(cells) {
            let frame = self.frame_of(w);
            {
                let mut d = win_data(w);
                if !d.zoomed && !d.snapped {
                    d.restore = frame;
                }
                d.snapped = true;
                d.zoomed = false;
            }
            self.set_frame(w, cell);
        }
    }

    /// Windows (mapped first, then minimized) belonging to a Dock/desktop id.
    pub fn windows_of_app(&self, id: &str) -> Vec<Window> {
        let app = self.ui.res.apps.get(id).cloned();
        self.space
            .elements()
            .rev()
            .chain(self.ws_stash.iter().flatten().map(|(w, _)| w))
            .chain(self.minimized.iter())
            .filter(|w| {
                let a = app_id(w);
                a == id
                    || app.as_ref().map(|x| x.matches(&a)).unwrap_or(false)
                    || self.ui.res.app_for(&a).map(|x| x.id == id).unwrap_or(false)
            })
            .cloned()
            .collect()
    }

    pub fn has_fullscreen(&self) -> bool {
        self.space
            .elements()
            .last()
            .map(|w| win_data(w).fullscreen)
            .unwrap_or(false)
    }
}

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

/// Frames for `count` windows arranged as `layout` (2, 3 or 4) inside `area`.
pub fn arrange_cells(area: Rectangle<i32, Logical>, count: usize, layout: usize, gap: i32) -> Vec<Rectangle<i32, Logical>> {
    let (cols, rows) = if layout == 4 { (2, 2) } else { (layout.max(1) as i32, 1) };
    let w = (area.size.w - gap * (cols + 1)) / cols;
    let h = (area.size.h - gap * (rows + 1)) / rows;
    (0..count.min((cols * rows) as usize) as i32)
        .map(|i| Rectangle::new((area.loc.x + gap + (i % cols) * (w + gap), area.loc.y + gap + (i / cols) * (h + gap)).into(), (w, h).into()))
        .collect()
}

#[cfg(test)]
mod arrange_tests {
    #[test]
    fn grid_cells() {
        let a = smithay::utils::Rectangle::new((0, 30).into(), (1000, 600).into());
        let q = super::arrange_cells(a, 4, 4, 10);
        assert_eq!(q.len(), 4);
        assert_eq!((q[0].loc.x, q[0].loc.y, q[0].size.w, q[0].size.h), (10, 40, 485, 285));
        assert_eq!((q[3].loc.x, q[3].loc.y), (505, 335));
        assert_eq!(super::arrange_cells(a, 5, 2, 10).len(), 2);
        assert_eq!(super::arrange_cells(a, 3, 3, 10)[2].loc.x, 10 + 2 * (320 + 10));
    }
}
