use std::time::Instant;

use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent,
        KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
    },
    input::{
        keyboard::{keysyms as ks, FilterResult, Keycode},
        pointer::{
            AxisFrame, ButtonEvent, CursorIcon, CursorImageStatus, GrabStartData, MotionEvent,
            RelativeMotionEvent,
        },
    },
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::{
        compositor::with_states,
        pointer_constraints::{with_pointer_constraint, PointerConstraint},
        shell::wlr_layer::{KeyboardInteractivity, Layer, LayerSurfaceCachedState},
    },
};

use crate::{
    backend::Backend,
    grabs::move_grab::snap_target,
    shell::{deco, switcher::Switcher, Action},
    state::{win_data, Under, Wayhoe},
};

pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;

enum KeyAction {
    Do(Action),
    Spotlight,
    SwitcherStep(bool),
    SwitcherCommit,
    SwitcherCancel,
    Vt(i32),
    Snap(i32),
    Terminal,
    Ui(smithay::input::keyboard::Keysym, Option<String>),
    LockKey(smithay::input::keyboard::Keysym, Option<String>),
    /// swallow the key
    Nothing,
}

impl Wayhoe {
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        // a bug in one event handler must not end the session
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.process_input_inner(event))).is_err() {
            tracing::error!("input event dropped after a panic (see crash.log)");
        }
    }

    fn process_input_inner<I: InputBackend>(&mut self, event: InputEvent<I>) {
        self.wake();
        if !matches!(
            event,
            InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. }
        ) {
            self.last_input = Instant::now();
            self.idle_notifier.notify_activity(&self.seat);
            if self.ui.blanked {
                self.ui.blanked = false;
            }
        }
        match event {
            InputEvent::Keyboard { event, .. } => {
                self.key_event(event.key_code(), event.state(), event.time_msec())
            }
            InputEvent::PointerMotion { event, .. } => {
                self.on_relative_motion(event.delta(), event.delta_unaccel(), Event::time(&event))
            }
            InputEvent::PointerMotionAbsolute { event, .. } => {
                let geo = self.output_geo();
                let pos = event.position_transformed(geo.size) + geo.loc.to_f64();
                self.on_motion(pos, event.time_msec());
            }
            InputEvent::PointerButton { event, .. } => {
                self.on_button(event.button_code(), event.state(), event.time_msec())
            }
            InputEvent::PointerAxis { event, .. } => self.on_axis::<I>(&event),
            InputEvent::GestureSwipeBegin { event, .. } => {
                use smithay::backend::input::GestureBeginEvent;
                self.swipe = Some((event.fingers(), 0.0, 0.0));
            }
            InputEvent::GestureSwipeUpdate { event, .. } => {
                use smithay::backend::input::GestureSwipeUpdateEvent;
                if let Some(s) = &mut self.swipe {
                    s.1 += event.delta_x();
                    s.2 += event.delta_y();
                }
            }
            InputEvent::GestureSwipeEnd { event, .. } => {
                use smithay::backend::input::GestureEndEvent;
                if let Some((fingers, dx, dy)) = self.swipe.take() {
                    if fingers >= 3 && !event.cancelled() && !self.locked() {
                        self.on_swipe(dx, dy);
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn key_event(&mut self, keycode: Keycode, state: KeyState, time: u32) {
        let serial = SERIAL_COUNTER.next_serial();
        let keyboard = self.seat.get_keyboard().unwrap();
        let code = keycode.raw();
        let action = keyboard.input::<KeyAction, _>(
            self,
            keycode,
            state,
            serial,
            time,
            |st, mods, handle| {
                let sym = handle.modified_sym();
                let latin = handle.raw_latin_sym_or_raw_current_sym().unwrap_or(sym);
                let raw = latin.raw();
                st.super_down = mods.logo;
                st.alt_down = mods.alt;
                if state == KeyState::Released {
                    // the switcher commits when the key that opened it (Super or Alt) goes up
                    if matches!(sym.raw(), ks::KEY_Super_L | ks::KEY_Super_R | ks::KEY_Alt_L | ks::KEY_Alt_R | ks::KEY_Meta_L | ks::KEY_Meta_R)
                        && st.ui.switcher.is_some()
                    {
                        st.suppressed.remove(&code);
                        return FilterResult::Intercept(KeyAction::SwitcherCommit);
                    }
                    if st.suppressed.remove(&code) {
                        return FilterResult::Intercept(KeyAction::Nothing);
                    }
                    return FilterResult::Forward;
                }
                let media = match sym.raw() {
                    ks::KEY_XF86AudioRaiseVolume => Some(Action::Volume(5)),
                    ks::KEY_XF86AudioLowerVolume => Some(Action::Volume(-5)),
                    ks::KEY_XF86AudioMute => Some(Action::Volume(0)),
                    ks::KEY_XF86MonBrightnessUp => Some(Action::Brightness(5)),
                    ks::KEY_XF86MonBrightnessDown => Some(Action::Brightness(-5)),
                    ks::KEY_XF86LaunchA => Some(Action::MissionControl),
                    ks::KEY_XF86LaunchB => Some(Action::Apps),
                    ks::KEY_XF86AudioPlay | ks::KEY_XF86AudioPause => {
                        Some(Action::Media("PlayPause"))
                    }
                    ks::KEY_XF86AudioNext => Some(Action::Media("Next")),
                    ks::KEY_XF86AudioPrev => Some(Action::Media("Previous")),
                    _ => None,
                };
                let act = if let Some(a) = media {
                    Some(KeyAction::Do(a))
                } else if (ks::KEY_XF86Switch_VT_1..=ks::KEY_XF86Switch_VT_12).contains(&sym.raw())
                {
                    Some(KeyAction::Vt(
                        (sym.raw() - ks::KEY_XF86Switch_VT_1 + 1) as i32,
                    ))
                } else if st.ui.lock.is_some() {
                    // nothing reaches clients while locked
                    Some(KeyAction::LockKey(sym, sym.key_char().map(String::from)))
                } else if st.ui.shot_select.is_some() {
                    if sym.raw() == ks::KEY_Escape {
                        if let Some(crate::screenshot::Select {
                            dest: crate::screenshot::Dest::Portal(r),
                            ..
                        }) = st.ui.shot_select.take()
                        {
                            let _ = r.send(None);
                        }
                    }
                    Some(KeyAction::Nothing)
                } else if mods.logo && mods.shift && code == 15 {
                    // Shift+Super+6 starts/stops a screen recording
                    Some(KeyAction::Do(Action::ToggleRecording))
                } else if mods.logo && mods.shift && (12..=14).contains(&code) {
                    // Shift+Super+3/4/5 (evdev 4..6), Ctrl copies instead of saving
                    Some(KeyAction::Do(Action::Screenshot {
                        region: code != 12,
                        clipboard: mods.ctrl,
                    }))
                } else if st.mission.is_some() {
                    if sym.raw() == ks::KEY_Escape || (mods.logo && mods.ctrl && raw == ks::KEY_Up)
                    {
                        Some(KeyAction::Do(Action::MissionControl))
                    } else {
                        Some(KeyAction::Nothing)
                    }
                } else if mods.logo && mods.alt && matches!(raw, ks::KEY_equal | ks::KEY_plus | ks::KEY_asterisk | ks::KEY_KP_Add | ks::KEY_minus | ks::KEY_KP_Subtract) {
                // macOS: Option+Command+= / - zoom (TR-Q: * or + zooms in)
                Some(KeyAction::Do(Action::Zoom(if matches!(raw, ks::KEY_minus | ks::KEY_KP_Subtract) { -1 } else { 1 })))
            } else if mods.logo && mods.alt && mods.ctrl && code == 17 {
                // Control+Option+Command+8 inverts colors
                Some(KeyAction::Do(Action::InvertColors))
            } else if (mods.alt || mods.logo) && !mods.ctrl && code == 49 && st.ui.switcher.is_none() {
                // Super+` / Alt+` (the key left of 1): next window of the same app
                Some(KeyAction::Do(Action::CycleAppWindows(mods.shift)))
            } else if mods.alt && !mods.logo && !mods.ctrl && matches!(raw, ks::KEY_Tab | ks::KEY_ISO_Left_Tab) && st.ui.switcher.is_none() {
                // Alt+Tab works like Super+Tab
                Some(KeyAction::SwitcherStep(mods.shift || raw == ks::KEY_ISO_Left_Tab))
            } else if mods.alt && !mods.logo && raw == ks::KEY_F4 {
                Some(KeyAction::Do(Action::CloseFocused))
            } else if sym.raw() == ks::KEY_Print {
                Some(KeyAction::Do(Action::Screenshot { region: mods.shift, clipboard: mods.ctrl }))
            } else if mods.logo && mods.ctrl && raw == ks::KEY_Down {
                // App Exposé: the focused app's windows
                Some(KeyAction::Do(Action::AppExpose))
            } else if mods.logo && (10..=18).contains(&code) {
                    // Super+1..9 switches desktops, Super+Alt+1..9 moves the window there
                    let n = (code - 10) as usize;
                    Some(KeyAction::Do(if mods.alt {
                        Action::MoveToWorkspace(n)
                    } else {
                        Action::Workspace(n)
                    }))
                } else if mods.logo
                    && mods.ctrl
                    && matches!(raw, ks::KEY_Left | ks::KEY_Right | ks::KEY_Up)
                {
                    Some(KeyAction::Do(match raw {
                        ks::KEY_Left => Action::WorkspaceRel(-1),
                        ks::KEY_Right => Action::WorkspaceRel(1),
                        _ => Action::MissionControl,
                    }))
                } else if st.ui.wants_keyboard() {
                    Some(KeyAction::Ui(sym, sym.key_char().map(String::from)))
                } else if st.ui.switcher.is_some() {
                    Some(match raw {
                        ks::KEY_Tab | ks::KEY_ISO_Left_Tab | ks::KEY_Right => {
                            KeyAction::SwitcherStep(mods.shift || raw == ks::KEY_ISO_Left_Tab)
                        }
                        ks::KEY_Left => KeyAction::SwitcherStep(true),
                        ks::KEY_Escape => KeyAction::SwitcherCancel,
                        _ => KeyAction::Nothing,
                    })
                } else if mods.logo {
                    match raw {
                        ks::KEY_q | ks::KEY_Q if mods.shift => Some(KeyAction::Do(Action::Exit)),
                        ks::KEY_q | ks::KEY_Q if mods.ctrl => Some(KeyAction::Do(Action::Lock)),
                        ks::KEY_q | ks::KEY_Q => Some(KeyAction::Do(Action::QuitFocusedApp)),
                        ks::KEY_w | ks::KEY_W => Some(KeyAction::Do(Action::CloseFocused)),
                        ks::KEY_m | ks::KEY_M => Some(KeyAction::Do(Action::MinimizeFocused)),
                        ks::KEY_h | ks::KEY_H if mods.alt => {
                            Some(KeyAction::Do(Action::HideOthers))
                        }
                        ks::KEY_h | ks::KEY_H => Some(KeyAction::Do(Action::HideFocusedApp)),
                        ks::KEY_f | ks::KEY_F if mods.ctrl => {
                            Some(KeyAction::Do(Action::FullscreenFocused))
                        }
                        ks::KEY_Tab | ks::KEY_ISO_Left_Tab => {
                            Some(KeyAction::SwitcherStep(mods.shift))
                        }
                        ks::KEY_space => Some(KeyAction::Spotlight),
                        ks::KEY_a | ks::KEY_A => Some(KeyAction::Do(Action::Apps)),
                        ks::KEY_d | ks::KEY_D => Some(KeyAction::Do(Action::ShowDesktop)),
                        ks::KEY_l | ks::KEY_L => Some(KeyAction::Do(Action::Lock)),
                        ks::KEY_e | ks::KEY_E => Some(KeyAction::Do(Action::OpenFiles)),
                        ks::KEY_v | ks::KEY_V if mods.shift => {
                            Some(KeyAction::Do(Action::ClipboardHistory))
                        }
                        ks::KEY_Return => Some(KeyAction::Terminal),
                        ks::KEY_Left => Some(KeyAction::Snap(0)),
                        ks::KEY_Right => Some(KeyAction::Snap(1)),
                        ks::KEY_Up => Some(KeyAction::Do(Action::ZoomFocused)),
                        ks::KEY_Down => Some(KeyAction::Snap(2)),
                        _ => None,
                    }
                } else if mods.ctrl && mods.alt && !mods.logo && raw == ks::KEY_space {
                // macOS: Ctrl+Option+Space selects the next input source
                Some(KeyAction::Do(Action::NextLayout))
            } else if mods.ctrl && mods.alt && raw == ks::KEY_BackSpace {
                    Some(KeyAction::Do(Action::Exit))
                } else {
                    None
                };
                match act {
                    Some(a) => {
                        st.suppressed.insert(code);
                        FilterResult::Intercept(a)
                    }
                    None => FilterResult::Forward,
                }
            },
        );
        let Some(action) = action else { return };
        match action {
            KeyAction::Do(a) => self.do_action(a),
            KeyAction::Spotlight => self.ui.open_spotlight(),
            KeyAction::Terminal => crate::shell::apps::spawn(&self.config.terminal.clone()),
            KeyAction::Vt(n) => {
                if let Backend::Udev(u) = &mut self.backend {
                    u.change_vt(n);
                }
            }
            KeyAction::SwitcherStep(back) => match &mut self.ui.switcher {
                Some(s) => s.step(back),
                None if !self.super_down && !self.alt_down => {}
                None => {
                    let mut apps: Vec<String> = vec![];
                    for id in self
                        .mru
                        .iter()
                        .cloned()
                        .chain(self.win_infos().into_iter().map(|w| w.app_id))
                    {
                        if !id.is_empty()
                            && !apps.contains(&id)
                            && self.win_infos().iter().any(|w| w.app_id == id)
                        {
                            apps.push(id);
                        }
                    }
                    if !apps.is_empty() {
                        let mut s = Switcher::new(apps);
                        if back {
                            s.step(true);
                            s.step(true);
                        }
                        self.ui.switcher = Some(s);
                    }
                }
            },
            KeyAction::SwitcherCommit => {
                if let Some(id) = self.ui.switcher.take().and_then(|s| s.current().cloned()) {
                    self.do_action(Action::ActivateApp(id));
                }
            }
            KeyAction::SwitcherCancel => self.ui.switcher = None,
            KeyAction::Snap(side) => self.snap_focused(side),
            KeyAction::Nothing => {}
            KeyAction::LockKey(sym, text) => {
                let pw = self.ui.lock.as_mut().and_then(|l| l.key(sym, text));
                if let Some(pw) = pw {
                    self.submit_password(pw);
                }
            }
            KeyAction::Ui(sym, text) => {
                if let Some(a) = self.ui.key(sym, text) {
                    self.do_action(a);
                }
            }
        }
    }

    /// Rapid left-right shaking makes the pointer big for a moment.
    fn track_shake(&mut self, dx: f64) {
        if !self.config.shake_to_find || dx.abs() < 8.0 {
            return;
        }
        let now = Instant::now();
        self.shake.push_back((now, dx));
        while self.shake.front().map(|(t, _)| now.duration_since(*t).as_millis() > 500).unwrap_or(false) {
            self.shake.pop_front();
        }
        let reversals = self.shake.iter().zip(self.shake.iter().skip(1)).filter(|(a, b)| a.1.signum() != b.1.signum()).count();
        let travel: f64 = self.shake.iter().map(|(_, d)| d.abs()).sum();
        if reversals >= 4 && travel > 900.0 {
            self.big_cursor_until = Some(now + std::time::Duration::from_millis(1200));
            self.shake.clear();
        }
    }

    /// Hot corners: rest in a screen corner for 250 ms to run its action.
    fn check_hot_corner(&mut self, pos: Point<f64, Logical>) {
        let g = self.output_geo().to_f64();
        let (l, r) = (pos.x <= g.loc.x + 1.0, pos.x >= g.loc.x + g.size.w - 2.0);
        let (t, b) = (pos.y <= g.loc.y + 1.0, pos.y >= g.loc.y + g.size.h - 2.0);
        let corner = match (l, r, t, b) {
            (true, _, true, _) => Some(0u8),
            (_, true, true, _) => Some(1),
            (true, _, _, true) => Some(2),
            (_, true, _, true) => Some(3),
            _ => None,
        };
        match (corner, self.hot_corner) {
            (None, _) => self.hot_corner = None,
            (Some(c), Some((prev, _))) if c == prev => {}
            (Some(c), _) => {
                self.hot_corner = Some((c, false));
                let _ = self.loop_handle.insert_source(smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_millis(250)), move |_, _, state| {
                    if state.hot_corner == Some((c, false)) && !state.locked() && !state.pointer_grabbed() {
                        state.hot_corner = Some((c, true));
                        let hc = &state.config.hot_corners;
                        let cmd = [&hc.top_left, &hc.top_right, &hc.bottom_left, &hc.bottom_right][c as usize].clone();
                        if !cmd.trim().is_empty() {
                            state.handle_ipc(&cmd);
                        }
                    }
                    smithay::reexports::calloop::timer::TimeoutAction::Drop
                });
            }
        }
    }

    fn pointer_grabbed(&self) -> bool {
        self.seat.get_pointer().map(|p| p.is_grabbed()).unwrap_or(false)
    }

    /// Three/four-finger swipes: sideways switch desktops, up/down Mission Control.
    fn on_swipe(&mut self, dx: f64, dy: f64) {
        if dx.abs() > dy.abs() && dx.abs() > 120.0 {
            // natural direction: swipe left to go to the desktop on the right
            self.do_action(Action::WorkspaceRel(if dx < 0.0 { 1 } else { -1 }));
        } else if (dy < -90.0 && self.mission.is_none()) || (dy > 90.0 && self.mission.is_some()) {
            self.toggle_mission();
        }
    }

    fn snap_focused(&mut self, side: i32) {
        let Some(w) = self.focused_window() else {
            return;
        };
        let geo = self.output_geo();
        let area = self.usable_area();
        if side == 2 {
            if win_data(&w).zoomed || win_data(&w).snapped {
                let r = win_data(&w).restore;
                {
                    let mut d = win_data(&w);
                    d.zoomed = false;
                    d.snapped = false;
                }
                if let Some(r) = r {
                    self.set_frame(&w, r);
                }
            } else {
                self.minimize(&w);
            }
            return;
        }
        let y = area.loc.y as f64 + area.size.h as f64 / 2.0;
        let x = if side == 0 {
            geo.loc.x as f64
        } else {
            (geo.loc.x + geo.size.w) as f64 - 1.0
        };
        if let Some(rect) = snap_target((x, y).into(), geo, area) {
            let frame = self.frame_of(&w);
            {
                let mut d = win_data(&w);
                if !d.zoomed && !d.snapped {
                    d.restore = frame;
                }
                d.snapped = true;
                d.zoomed = false;
            }
            self.set_frame(&w, rect);
        }
    }

    fn clamp_to_outputs(&self, pos: Point<f64, Logical>) -> Point<f64, Logical> {
        let mut best = pos;
        let mut best_d = f64::MAX;
        for o in self.space.outputs() {
            let Some(g) = self.space.output_geometry(o) else {
                continue;
            };
            let g = g.to_f64();
            let c = Point::from((
                pos.x.clamp(g.loc.x, g.loc.x + g.size.w - 1.0),
                pos.y.clamp(g.loc.y, g.loc.y + g.size.h - 1.0),
            ));
            let d = (c.x - pos.x).abs() + (c.y - pos.y).abs();
            if d < best_d {
                best_d = d;
                best = c;
            }
        }
        best
    }

    /// The client surface at `pos`, without touching shell hover state.
    fn surface_at(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        self.layer_under(pos, &[Layer::Overlay, Layer::Top])
            .or_else(|| match self.window_under(pos) {
                Some(Under::Surface(s, l)) => Some((s, l)),
                _ => None,
            })
            .or_else(|| self.layer_under(pos, &[Layer::Bottom, Layer::Background]))
    }

    fn set_cursor(&mut self, icon: CursorIcon) {
        self.cursor_status = CursorImageStatus::Named(icon);
    }

    /// Pointer focus for `pos`; updates shell hover state and cursors.
    fn pointer_target(
        &mut self,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        if self.mission.is_some() {
            self.mission_motion(pos);
            self.set_cursor(CursorIcon::Default);
            return None;
        }
        if let Some(sel) = &mut self.ui.shot_select {
            sel.cur = pos;
            self.set_cursor(CursorIcon::Crosshair);
            return None;
        }
        if self.locked() {
            self.set_cursor(CursorIcon::Default);
            return None;
        }
        for w in self.space.elements() {
            let mut d = win_data(w);
            if d.hover_buttons {
                d.hover_buttons = false;
            }
        }
        if let Some(s) = self.layer_under(pos, &[Layer::Overlay]) {
            return Some(s);
        }
        let wins = self.win_infos();
        if self.ui.motion(pos, &wins, &self.config) {
            self.set_cursor(CursorIcon::Default);
            return None;
        }
        if !self.ui.fullscreen {
            if let Some(s) = self.layer_under(pos, &[Layer::Top]) {
                return Some(s);
            }
        }
        match self.window_under(pos) {
            Some(Under::Surface(s, l)) => return Some((s, l)),
            Some(Under::Titlebar(w, local)) => {
                win_data(&w).hover_buttons = deco::over_buttons(local.x, local.y);
                self.set_cursor(CursorIcon::Default);
                return None;
            }
            Some(Under::Edge(_, edge)) => {
                self.set_cursor(match edge {
                    ResizeEdge::Top | ResizeEdge::Bottom => CursorIcon::NsResize,
                    ResizeEdge::Left | ResizeEdge::Right => CursorIcon::EwResize,
                    ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorIcon::NwseResize,
                    _ => CursorIcon::NeswResize,
                });
                return None;
            }
            None => {}
        }
        let s = self.layer_under(pos, &[Layer::Bottom, Layer::Background]);
        if s.is_none() {
            self.set_cursor(CursorIcon::Default);
        }
        s
    }

    pub(crate) fn test_motion(&mut self, pos: Point<f64, Logical>, time: u32) {
        self.on_motion(pos, time);
    }

    pub(crate) fn test_button(&mut self, button: u32, state: ButtonState, time: u32) {
        self.on_button(button, state, time);
    }

    fn on_motion(&mut self, pos: Point<f64, Logical>, time: u32) {
        let pos = self.clamp_to_outputs(pos);
        let prev = self.pointer_pos;
        self.pointer_pos = pos;
        self.track_shake(pos.x - prev.x);
        self.check_hot_corner(pos);
        let pointer = self.seat.get_pointer().unwrap();
        let serial = SERIAL_COUNTER.next_serial();
        let under = if pointer.is_grabbed() {
            self.surface_at(pos)
        } else {
            self.pointer_target(pos)
        };
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location: pos,
                serial,
                time,
            },
        );
        pointer.frame(self);
    }

    fn on_relative_motion(
        &mut self,
        delta: Point<f64, Logical>,
        delta_unaccel: Point<f64, Logical>,
        utime: u64,
    ) {
        let pointer = self.seat.get_pointer().unwrap();
        let pos = pointer.current_location();
        let under = self.surface_at(pos);
        let mut locked = false;
        let mut confined = false;
        if let Some((surface, _)) = &under {
            with_pointer_constraint(surface, &pointer, |c| {
                if let Some(c) = c.filter(|c| c.is_active()) {
                    match &*c {
                        PointerConstraint::Locked(_) => locked = true,
                        PointerConstraint::Confined(_) => confined = true,
                    }
                }
            });
        }
        pointer.relative_motion(
            self,
            under.clone(),
            &RelativeMotionEvent {
                delta,
                delta_unaccel,
                utime,
            },
        );
        if locked {
            pointer.frame(self);
            return;
        }
        let mut new = pos + delta;
        if confined {
            // shortcut: confine to the focused window instead of the exact confine region
            if let Some(w) = under.as_ref().and_then(|(s, _)| self.window_for_surface(s)) {
                if let Some(loc) = self.space.element_location(&w) {
                    let g = w.geometry();
                    new.x = new.x.clamp(loc.x as f64, (loc.x + g.size.w) as f64 - 1.0);
                    new.y = new.y.clamp(loc.y as f64, (loc.y + g.size.h) as f64 - 1.0);
                }
            }
        }
        self.on_motion(new, (utime / 1000) as u32);
    }

    fn on_button(&mut self, button: u32, state: ButtonState, time: u32) {
        let pointer = self.seat.get_pointer().unwrap();
        let serial = SERIAL_COUNTER.next_serial();
        let pos = pointer.current_location();
        if state == ButtonState::Released {
            self.ui.release();
        }
        if self.locked() {
            return;
        }
        if self.mission.is_some() {
            if state == ButtonState::Pressed {
                self.mission_press(pos);
            }
            return;
        }
        if let Some(sel) = &mut self.ui.shot_select {
            match state {
                ButtonState::Pressed => {
                    sel.start = Some(pos);
                    sel.cur = pos;
                }
                ButtonState::Released => {
                    let sel = self.ui.shot_select.take().unwrap();
                    // a click without a drag cancels
                    match sel.rect().filter(|r| r.size.w > 3 && r.size.h > 3) {
                        Some(rect) => {
                            self.pending_shot = Some(crate::screenshot::Request {
                                region: Some(rect),
                                dest: sel.dest,
                            })
                        }
                        None => {
                            if let crate::screenshot::Dest::Portal(r) = sel.dest {
                                let _ = r.send(None);
                            }
                        }
                    }
                }
            }
            return;
        }
        if state == ButtonState::Pressed && !pointer.is_grabbed() {
            let wins = self.win_infos();
            let press = self.ui.press(pos, button == BTN_RIGHT, &wins, &self.config);
            if press.consumed {
                if let Some(c) = press.closed {
                    self.notification_closed(c);
                }
                if let Some(a) = press.action {
                    self.do_action(a);
                }
                return;
            }
            if button == BTN_LEFT && self.stage_press(pos) {
                return;
            }
            // the bare desktop: drag widgets, right-click for the desktop menu
            if self.window_under(pos).is_none() && self.layer_under(pos, &[Layer::Overlay, Layer::Top]).is_none() && !self.ui.fullscreen {
                if button == BTN_LEFT && !self.config.widgets.is_empty() && self.ui.widgets.press(pos) {
                    return;
                }
                if button == BTN_RIGHT {
                    self.ui.desktop_menu(pos);
                    self.wake();
                    return;
                }
            }
            match self.window_under(pos) {
                Some(Under::Titlebar(w, local)) => {
                    self.focus_window(Some(w.clone()), serial);
                    if button == BTN_LEFT {
                        match deco::button_at(local.x, local.y) {
                            Some(deco::Button::Close) => self.close(&w),
                            Some(deco::Button::Minimize) => self.minimize(&w),
                            Some(deco::Button::Zoom) => self.toggle_zoom(&w),
                            None => {
                                let double = self
                                    .last_click
                                    .as_ref()
                                    .map(|(t, p)| {
                                        t.elapsed().as_millis() < 400
                                            && (p.x - pos.x).abs() < 4.0
                                            && (p.y - pos.y).abs() < 4.0
                                    })
                                    .unwrap_or(false);
                                self.last_click = Some((Instant::now(), pos));
                                if double {
                                    self.last_click = None;
                                    self.toggle_zoom(&w);
                                } else {
                                    self.start_move(
                                        w,
                                        GrabStartData {
                                            focus: None,
                                            button,
                                            location: pos,
                                        },
                                        serial,
                                    );
                                }
                            }
                        }
                    }
                }
                Some(Under::Edge(w, edge)) => {
                    self.focus_window(Some(w.clone()), serial);
                    if button == BTN_LEFT {
                        self.start_resize(
                            w,
                            GrabStartData {
                                focus: None,
                                button,
                                location: pos,
                            },
                            edge,
                            serial,
                        );
                    }
                }
                Some(Under::Surface(s, _)) => {
                    let mut root = s.clone();
                    while let Some(p) = smithay::wayland::compositor::get_parent(&root) {
                        root = p;
                    }
                    if let Some(w) = self.window_for_surface(&root) {
                        let is_focused = self.focused_window().as_ref() == Some(&w);
                        if self.super_down && button == BTN_LEFT {
                            self.focus_window(Some(w.clone()), serial);
                            self.start_move(
                                w,
                                GrabStartData {
                                    focus: None,
                                    button,
                                    location: pos,
                                },
                                serial,
                            );
                        } else if !is_focused {
                            self.focus_window(Some(w), serial);
                        }
                    } else {
                        self.focus_layer(&root, serial);
                    }
                }
                None => {
                    if let Some((s, _)) = self.layer_under(
                        pos,
                        &[Layer::Overlay, Layer::Top, Layer::Bottom, Layer::Background],
                    ) {
                        self.focus_layer(&s, serial);
                    }
                }
            }
        }
        pointer.button(
            self,
            &ButtonEvent {
                button,
                state,
                serial,
                time,
            },
        );
        pointer.frame(self);
    }

    fn focus_layer(&mut self, s: &WlSurface, serial: smithay::utils::Serial) {
        let wants = with_states(s, |st| {
            st.cached_state
                .get::<LayerSurfaceCachedState>()
                .current()
                .keyboard_interactivity
                != KeyboardInteractivity::None
        });
        if wants {
            let keyboard = self.seat.get_keyboard().unwrap();
            keyboard.set_focus(self, Some(s.clone()), serial);
        }
    }

    fn on_axis<I: InputBackend>(&mut self, event: &I::PointerAxisEvent) {
        let source = event.source();
        let h = event
            .amount(Axis::Horizontal)
            .unwrap_or_else(|| event.amount_v120(Axis::Horizontal).unwrap_or(0.0) * 15.0 / 120.);
        let v = event
            .amount(Axis::Vertical)
            .unwrap_or_else(|| event.amount_v120(Axis::Vertical).unwrap_or(0.0) * 15.0 / 120.);
        let mut frame = AxisFrame::new(event.time_msec()).source(source);
        if h != 0.0 {
            frame = frame.value(Axis::Horizontal, h);
            if let Some(d) = event.amount_v120(Axis::Horizontal) {
                frame = frame.v120(Axis::Horizontal, d as i32);
            }
        }
        if v != 0.0 {
            frame = frame.value(Axis::Vertical, v);
            if let Some(d) = event.amount_v120(Axis::Vertical) {
                frame = frame.v120(Axis::Vertical, d as i32);
            }
        }
        if source == AxisSource::Finger {
            if event.amount(Axis::Horizontal) == Some(0.0) {
                frame = frame.stop(Axis::Horizontal);
            }
            if event.amount(Axis::Vertical) == Some(0.0) {
                frame = frame.stop(Axis::Vertical);
            }
        }
        if self.locked() || self.ui.axis(v) {
            return;
        }
        let pointer = self.seat.get_pointer().unwrap();
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    /// Press and release evdev keys on the focused client (menu bar Edit items).
    pub fn send_keys(&mut self, codes: &[u32]) {
        let keyboard = self.seat.get_keyboard().unwrap();
        let time = self.start_time.elapsed().as_millis() as u32;
        for (st, list) in [
            (KeyState::Pressed, codes.to_vec()),
            (KeyState::Released, codes.iter().rev().copied().collect()),
        ] {
            for c in list {
                keyboard.input::<(), _>(
                    self,
                    Keycode::new(c + 8),
                    st,
                    SERIAL_COUNTER.next_serial(),
                    time,
                    |_, _, _| FilterResult::Forward,
                );
            }
        }
    }
}
