//! IPC command handling, live config reload, volume/brightness keys.
use crate::{
    config::{config_path, Config},
    shell::{
        notifications::Notification,
        osd::{Kind, Osd},
        Action,
    },
    state::{app_id, title},
    Wayhoe,
};
use smithay::input::keyboard::XkbConfig;
use std::time::Instant;

impl Wayhoe {
    pub fn handle_ipc(&mut self, line: &str) -> String {
        self.wake();
        let mut it = line.split_whitespace();
        let cmd = it.next().unwrap_or("");
        let args: Vec<&str> = it.collect();
        match cmd {
            "version" => format!("wayhoe {}", env!("CARGO_PKG_VERSION")),
            "reload" => {
                self.reload_config();
                "ok".into()
            }
            "theme" => {
                let dark = match args.first().copied() {
                    Some("dark") => true,
                    Some("light") => false,
                    Some("toggle") | None => !self.ui.theme.dark,
                    Some(o) => return format!("error: unknown theme {o}"),
                };
                self.do_action(Action::SetDark(dark));
                "ok".into()
            }
            "spotlight" => {
                self.ui.open_spotlight();
                "ok".into()
            }
            "volume" | "brightness" => {
                let kind = if cmd == "volume" {
                    Kind::Volume
                } else {
                    Kind::Brightness
                };
                let delta = match args.first().copied() {
                    Some("up") => 5,
                    Some("down") => -5,
                    Some("mute") => 0,
                    _ => return "error: expected up|down|mute".into(),
                };
                self.change_level(kind, delta);
                "ok".into()
            }
            "notify" => {
                let title = args.first().copied().unwrap_or("Wayhoe").to_string();
                let body = args.get(1..).map(|b| b.join(" ")).unwrap_or_default();
                self.ui.notifs.push(Notification {
                    id: 0x7000_0000 + (self.start_time.elapsed().as_millis() as u32 & 0xffff),
                    app_name: "Wayhoe".into(),
                    app_icon: "preferences-desktop".into(),
                    summary: title,
                    body,
                    has_default_action: false,
                    expire: Some(std::time::Duration::from_secs(5)),
                    created: Instant::now(),
                    wall: chrono::Local::now(),
                    actions: vec![],
                });
                "ok".into()
            }
            "windows" => self
                .space
                .elements()
                .chain(self.minimized.iter())
                .map(|w| format!("{}\t{}", app_id(w), title(w)))
                .collect::<Vec<_>>()
                .join("\\n"),
            "quit" => {
                self.do_action(Action::Exit);
                "ok".into()
            }
            "" | "help" => crate::ipc::HELP.replace('\n', " "),
            other => self
                .handle_ipc_more(other, &args)
                .unwrap_or_else(|| format!("error: unknown command {other}")),
        }
    }

    /// Volume/brightness change: run the tool, update the HUD optimistically.
    pub fn change_level(&mut self, kind: Kind, delta: i32) {
        let poller = self.ui.poller.clone();
        let mut st = poller.get();
        let (cur, muted) = match kind {
            Kind::Volume => (st.volume.unwrap_or(0.5), st.muted),
            Kind::Brightness => (st.brightness.unwrap_or(0.5), false),
        };
        let (value, muted) = if delta == 0 {
            (cur, !muted)
        } else {
            ((cur + delta as f32 / 100.0).clamp(0.0, 1.0), false)
        };
        let pct = format!("{}%", (value * 100.0).round() as i32);
        match kind {
            Kind::Volume => {
                if delta == 0 {
                    poller.exec(
                        ["wpctl", "set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"]
                            .map(String::from)
                            .to_vec(),
                    );
                } else {
                    poller.exec(vec![
                        "wpctl".into(),
                        "set-volume".into(),
                        "@DEFAULT_AUDIO_SINK@".into(),
                        pct,
                    ]);
                    if muted != st.muted {
                        poller.exec(
                            ["wpctl", "set-mute", "@DEFAULT_AUDIO_SINK@", "0"]
                                .map(String::from)
                                .to_vec(),
                        );
                    }
                }
                st.volume = Some(value);
                st.muted = muted;
            }
            Kind::Brightness => {
                poller.exec(vec!["brightnessctl".into(), "set".into(), pct]);
                st.brightness = Some(value);
            }
        }
        *poller.status.lock().unwrap() = st;
        match &mut self.ui.osd {
            Some(o) => o.update(kind, value, muted),
            None => self.ui.osd = Some(Osd::new(kind, value, muted)),
        }
    }

    /// Tells the user what of config.toml was left out, which they would
    /// otherwise only see as settings that do not take.
    pub fn report_config(&mut self, problems: Vec<String>) {
        const ID: u32 = 0x7001_0000;
        if problems.is_empty() {
            // fixed: the earlier notice goes
            self.ui.notifs.close(ID);
            return;
        }
        self.ui.notifs.push(Notification {
            id: ID,
            app_name: "Wayhoe".into(),
            app_icon: "preferences-desktop".into(),
            summary: "Some settings were left out".into(),
            body: problems.join("\n"),
            has_default_action: false,
            expire: None,
            created: Instant::now(),
            wall: chrono::Local::now(),
            actions: vec![],
        });
    }

    pub fn reload_config(&mut self) {
        let (new, problems) = Config::load_checked();
        self.report_config(problems);
        let old = std::mem::replace(&mut self.config, new.clone());
        if old.keyboard_layout != new.keyboard_layout
            || old.keyboard_variant != new.keyboard_variant
            || old.keyboard_options != new.keyboard_options
        {
            let kb = self.seat.get_keyboard().unwrap();
            let xkb = XkbConfig {
                layout: &new.keyboard_layout,
                variant: &new.keyboard_variant,
                options: (!new.keyboard_options.is_empty()).then(|| new.keyboard_options.clone()),
                ..Default::default()
            };
            if let Err(err) = kb.set_xkb_config(self, xkb) {
                tracing::warn!("keyboard layout {}: {err:?}", new.keyboard_layout);
            }
        }
        if old.theme != new.theme {
            self.set_dark(new.dark());
        }
        self.ui.theme.solid = new.reduce_transparency;
        if old.wallpaper != new.wallpaper {
            self.ui.invalidate_wallpaper();
        }
        if old.icon_theme != new.icon_theme {
            self.ui.res = crate::shell::Resources::new(&new.icon_theme);
        }
        if old.cursor_theme != new.cursor_theme || old.cursor_size != new.cursor_size {
            self.cursor = crate::cursor::Cursor::new(&new.cursor_theme, new.cursor_size);
        }
        if old.outputs != new.outputs {
            if let crate::backend::Backend::Udev(_) = self.backend {
                self.apply_output_config();
            }
        }
        if old.corner_radius != new.corner_radius || old.dock_icon_size != new.dock_icon_size {
            self.on_output_resized();
        }
        tracing::info!("config reloaded");
    }

    /// Called every second: reload when config.toml changed on disk.
    pub fn watch_config(&mut self) {
        let mtime = std::fs::metadata(config_path())
            .and_then(|m| m.modified())
            .ok();
        match self.config_mtime {
            None => self.config_mtime = Some(mtime), // baseline at startup
            Some(prev) if prev != mtime => {
                self.config_mtime = Some(mtime);
                self.reload_config();
            }
            _ => {}
        }
    }

    /// Commands added by later features (lock, screenshot, workspaces, ...).
    fn handle_ipc_more(&mut self, cmd: &str, args: &[&str]) -> Option<String> {
        let _ = args;
        match cmd {
            "screenshot" => {
                let region = args.contains(&"region");
                let dest = if args.contains(&"clip") {
                    crate::screenshot::Dest::Clipboard
                } else {
                    crate::screenshot::Dest::Desktop
                };
                self.screenshot(region, dest);
                Some("ok".into())
            }
            "outputs" => Some(match &self.backend {
                crate::backend::Backend::Udev(_) => self.describe_outputs(),
                _ => self
                    .space
                    .outputs()
                    .map(|o| {
                        let m = o.current_mode().unwrap_or(smithay::output::Mode {
                            size: (0, 0).into(),
                            refresh: 0,
                        });
                        format!(
                            "{} {}x{}@{}",
                            o.name(),
                            m.size.w,
                            m.size.h,
                            (m.refresh as f32 / 1000.0).round()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\\n"),
            }),
            "polkit-test" => {
                // UI check: a dialog whose answer goes nowhere
                let (tx, _rx) = std::sync::mpsc::channel();
                self.ui.auth = Some(crate::shell::auth_dialog::AuthDialog::new(
                    "Authentication is required to install software.".into(),
                    crate::shell::lock::current_user(),
                    "test-cookie".into(),
                    tx,
                ));
                Some("ok".into())
            }
            "clipboard" => {
                self.do_action(crate::shell::Action::ClipboardHistory);
                Some("ok".into())
            }
            "apps" => {
                self.ui.toggle_launchpad();
                Some("ok".into())
            }
            "fps" => {
                self.frame_stats.hud = !self.frame_stats.hud;
                self.wake();
                Some(format!("fps hud {}", if self.frame_stats.hud { "on" } else { "off" }))
            }
            "frame-stats" => Some(self.frame_stats.json()),
            "stage-manager" => {
                self.toggle_stage_manager();
                Some(format!("stage manager {}", if self.stage_manager { "on" } else { "off" }))
            }
            "mission-control" => {
                self.toggle_mission();
                Some("ok".into())
            }
            "workspace" | "move-to-workspace" => {
                let n = args
                    .first()
                    .and_then(|a| a.parse::<usize>().ok())
                    .filter(|n| (1..=crate::workspaces::MAX_DESKTOPS).contains(n));
                let Some(n) = n else {
                    return Some("error: expected 1..9".into());
                };
                if cmd == "workspace" {
                    self.switch_workspace(n - 1)
                } else {
                    self.move_focused_to_workspace(n - 1)
                }
                Some("ok".into())
            }
            "debug-panic" => {
                self.debug_panic = true;
                Some("ok".into())
            }
            "zoom" => {
                let d = match args.first().copied() {
                    Some("in") => 1,
                    Some("out") => -1,
                    _ => 0,
                };
                self.do_action(crate::shell::Action::Zoom(d));
                Some(format!("zoom {:.1}", self.zoom))
            }
            "invert" => {
                self.do_action(crate::shell::Action::InvertColors);
                Some("ok".into())
            }
            "record" => {
                self.toggle_recording();
                Some(if self.recorder.is_some() { "recording" } else { "stopped" }.into())
            }
            "show-desktop" => {
                self.do_action(crate::shell::Action::ShowDesktop);
                Some("ok".into())
            }
            "arrange" => {
                let n = match args.first().copied() {
                    Some("thirds") => 3,
                    Some("quarters") => 4,
                    _ => 2,
                };
                self.do_action(crate::shell::Action::Arrange(n));
                Some("ok".into())
            }
            "lock" => {
                self.lock();
                Some("ok".into())
            }
            _ => None,
        }
    }

    /// Switch appearance for the shell and tell apps through the portal.
    pub fn set_dark(&mut self, dark: bool) {
        self.ui.set_dark(dark);
        self.dark_flag.store(dark, std::sync::atomic::Ordering::Relaxed);
        crate::shell::apps::DARK_APPS.store(dark, std::sync::atomic::Ordering::Relaxed);
        if let Some(c) = &self.portal {
            crate::portal::emit_color_scheme(c, dark);
        }
    }

    pub fn locked(&self) -> bool {
        self.ui.lock.is_some()
    }

    pub fn lock(&mut self) {
        if self.locked() {
            return;
        }
        tracing::info!("locking");
        self.focus_before_lock = self.focused_surface();
        let kb = self.seat.get_keyboard().unwrap();
        kb.set_focus(self, None, smithay::utils::SERIAL_COUNTER.next_serial());
        self.ui.menu = None;
        self.ui.cc = None;
        self.ui.spotlight = None;
        self.ui.switcher = None;
        self.ui.notifs.center_open = None;
        self.ui.lock = Some(crate::shell::lock::Lock::new());
    }

    /// Return pressed on the lock screen: check the password off-thread.
    pub fn submit_password(&mut self, password: String) {
        let Some(tx) = self.auth_tx.clone() else {
            return;
        };
        let greeter = self.greeter;
        let user = if greeter {
            self.ui.lock.as_ref().map(|l| l.user().to_string()).unwrap_or_default()
        } else {
            crate::shell::lock::current_user()
        };
        std::thread::spawn(move || {
            let res = if greeter { crate::greetd::login(&user, &password) } else { crate::shell::lock::authenticate(&user, &password) };
            drop(password);
            let _ = tx.send(res);
        });
    }

    pub fn auth_result(&mut self, res: Result<bool, String>) {
        let ok = self
            .ui
            .lock
            .as_mut()
            .map(|l| l.result(res))
            .unwrap_or(false);
        if ok && self.greeter {
            // greetd starts the session once we're gone
            tracing::info!("login accepted");
            self.loop_signal.stop();
            return;
        }
        if ok {
            tracing::info!("unlocked");
            self.ui.lock = None;
            let f = self
                .focus_before_lock
                .take()
                .filter(smithay::utils::IsAlive::alive);
            let kb = self.seat.get_keyboard().unwrap();
            kb.set_focus(self, f, smithay::utils::SERIAL_COUNTER.next_serial());
        }
    }

    /// Every 2 s: lock and blank after `idle_minutes` without input, unless a
    /// visible client inhibits idle (video players, games).
    pub fn check_idle(&mut self) {
        let mins = self.config.idle_minutes;
        if mins == 0 {
            return;
        }
        self.idle_inhibitors
            .retain(smithay::utils::IsAlive::alive);
        let inhibited = self.idle_inhibitors.iter().any(|s| {
            let mut root = s.clone();
            while let Some(p) = smithay::wayland::compositor::get_parent(&root) {
                root = p;
            }
            self.window_for_surface(&root)
                .map(|w| self.space.element_location(&w).is_some())
                .unwrap_or(false)
        });
        self.idle_notifier.set_is_inhibited(inhibited);
        if inhibited {
            self.last_input = Instant::now();
            return;
        }
        if self.last_input.elapsed().as_secs() >= mins as u64 * 60 && !self.ui.blanked {
            self.lock();
            self.ui.blanked = true;
        }
    }
}
