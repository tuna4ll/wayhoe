// Drawing and rendering code passes many coordinates and nested buffers around.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]
mod actions;
mod appmenu;
mod backend;
mod blur;
mod claude;
mod config;
mod control;
mod cursor;
mod dbus;
mod grabs;
mod greetd;
mod handlers;
mod input;
mod memory;
mod ipc;
mod polkit;
mod framestats;
mod ghost;
mod gtkmenu;
mod portal;
mod recorder;
mod postprocess;
mod render;
mod scene;
mod screencopy;
mod stage;
mod screenshot;
mod shell;
mod state;
mod workspaces;
mod xwayland;

pub use state::Wayhoe;

use smithay::reexports::{
    calloop::{channel, EventLoop},
    wayland_server::Display,
};
use std::time::Duration;

const HELP: &str = "Wayhoe - a Wayland compositor with a macOS Tahoe-style desktop

USAGE: wayhoe [--winit | --tty] [-c COMMAND]

  --winit       run nested in a window (default inside another Wayland/X11 session)
  --tty         run on the DRM/KMS backend (default from a text console)
  --greeter     login screen for greetd (starts wayhoe-session)
  --headless WxH  render offscreen (testing; script with WAYHOE_SCRIPT=file)
  -c COMMAND    run COMMAND once started
  msg CMD...    control a running Wayhoe (try: wayhoe msg help)
  -h, --help    show this help

Config: ~/.config/wayhoe/config.toml (see config.example.toml)";

/// Panics go to ~/.local/state/wayhoe/crash.log with a backtrace.
fn install_crash_log() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let dir = std::env::var_os("XDG_STATE_HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state"))
            .join("wayhoe");
        let _ = std::fs::create_dir_all(&dir);
        let bt = std::backtrace::Backtrace::force_capture();
        let entry = format!("--- {} ---\n{info}\n{bt}\n", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("crash.log")) {
            let _ = f.write_all(entry.as_bytes());
        }
        default(info);
    }));
}

/// Resident memory in MB (for `WAYHOE_MEMLOG` stage logging).
pub fn rss_mb() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok()))
        .unwrap_or(0.0)
        / 1024.0
}

/// Hand freed heap pages back to the kernel. glibc keeps them after big
/// transient buffers (wallpapers, screenshots, full-screen overlays).
pub fn trim_heap() {
    // SAFETY: malloc_trim only releases free memory; no pointers are invalidated
    unsafe {
        libc::malloc_trim(0);
    }
}

pub fn memlog(stage: &str) {
    if std::env::var_os("WAYHOE_MEMLOG").is_some() {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let t = START.get_or_init(std::time::Instant::now).elapsed().as_millis();
        tracing::info!("mem {stage}: {:.1} MB at {t} ms", rss_mb());
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // short-lived worker threads (icons, wallpaper, D-Bus) would each keep a
    // malloc arena of their own; two are plenty for a compositor
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }
    if let Ok(filter) = tracing_subscriber::EnvFilter::try_from_default_env() {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    } else {
        tracing_subscriber::fmt()
            .with_env_filter("info,smithay=warn")
            .init();
    }

    let all: Vec<String> = std::env::args().skip(1).collect();
    if all.first().map(|a| a == "msg").unwrap_or(false) {
        return ipc::client(&all[1..]);
    }
    let mut args = all.into_iter();
    let (mut force_winit, mut force_tty, mut command, mut headless) = (false, false, None, None);
    let mut greeter = false;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--winit" => force_winit = true,
            "--tty" => force_tty = true,
            "--greeter" => greeter = true,
            "--headless" => {
                let s = args.next().unwrap_or_else(|| "1920x1080".into());
                let (w, h) = s.split_once('x').ok_or("--headless expects WxH")?;
                headless = Some((w.parse::<i32>()?, h.parse::<i32>()?));
            }
            "-c" | "--command" => command = args.next(),
            "-h" | "--help" => {
                println!("{HELP}");
                return Ok(());
            }
            other => return Err(format!("unknown argument {other}\n\n{HELP}").into()),
        }
    }
    let in_session =
        std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some();
    let nested = headless.is_some() || force_winit || (!force_tty && in_session);

    install_crash_log();
    memlog("start");
    let mut event_loop: EventLoop<'static, Wayhoe> = EventLoop::try_new()?;
    let display: Display<Wayhoe> = Display::new()?;
    let handle = event_loop.handle();
    let mut state = Wayhoe::new(handle.clone(), event_loop.get_signal(), display, nested);
    state.report_config(config::Config::load_checked().1);
    state.dark_flag.store(state.config.dark(), std::sync::atomic::Ordering::Relaxed);
    shell::apps::DARK_APPS.store(state.config.dark(), std::sync::atomic::Ordering::Relaxed);
    if greeter {
        state.greeter = true;
        state.config.widgets.clear();
        state.config.idle_minutes = 0;
        state.ui.lock = Some(shell::lock::Lock::greeter());
    }

    memlog("state (fonts, icons, apps)");
    if let Some((w, h)) = headless {
        backend::headless::init(&mut state, w, h)?;
    } else if nested {
        backend::winit::init(&handle, &mut state)?;
    } else {
        backend::udev::init(&mut state)?;
    }

    // environment for everything we spawn
    std::env::set_var("WAYLAND_DISPLAY", &state.socket_name);
    std::env::set_var("XDG_SESSION_TYPE", "wayland");
    std::env::set_var("XDG_CURRENT_DESKTOP", "Wayhoe");
    std::env::remove_var("DISPLAY");
    tracing::info!("listening on {:?}", state.socket_name);
    let sock = ipc::socket_path(&state.socket_name.to_string_lossy());
    match ipc::start(sock.clone()) {
        Ok(rx) => {
            std::env::set_var("WAYHOE_SOCKET", &sock);
            handle.insert_source(rx, |ev, _, state| {
        state.wake();
                if let channel::Event::Msg(req) = ev {
                    let answer = state.handle_ipc(&req.line);
                    let _ = req.reply.send(answer);
                }
            })?;
        }
        Err(err) => tracing::warn!("control socket {}: {err}", sock.display()),
    }
    handle.insert_source(
        smithay::reexports::calloop::timer::Timer::immediate(),
        |_, _, state| {
            state.watch_config();
            // menu bar clock, widgets, status icons
            state.wake();
            state.tick += 1;
            if state.tick % 5 == 0 && state.screencopy.is_empty() {
                screenshot::release_target(5);
            }
            // scheduled Do Not Disturb
            let (from, to) = (state.config.dnd_from, state.config.dnd_to);
            state.ui.notifs.dnd_scheduled = from >= 0 && {
                use chrono::Timelike;
                let h = chrono::Local::now().hour() as i32;
                if from <= to { (from..to).contains(&h) } else { h >= from || h < to }
            };
            if state.tick % 30 == 0 {
                shell::filesearch::release_idle();
                trim_heap();
            }
            // theme = "auto": follow the time of day
            if state.tick % 60 == 0 && state.config.theme.eq_ignore_ascii_case("auto") {
                let dark = state.config.dark();
                if dark != state.ui.theme.dark {
                    state.set_dark(dark);
                }
            }
            smithay::reexports::calloop::timer::TimeoutAction::ToDuration(Duration::from_secs(1))
        },
    )?;

    memlog("backend");
    // first frame
    state.wake();
    xwayland::start(&mut state);

    // Nested, the host desktop already owns notifications: never compete with it
    // (WAYHOE_NOTIFICATIONS=1 forces it, e.g. on a private test bus).
    if !nested || std::env::var_os("WAYHOE_NOTIFICATIONS").is_some() {
        state.registrar = appmenu::start_registrar();
        let (tx, rx) = channel::channel();
        handle.insert_source(rx, |ev, _, state| {
        state.wake();
            if let channel::Event::Msg(msg) = ev {
                match msg {
                    dbus::Msg::Notify(n) => {
                        if state.config.notification_sound && !state.ui.notifs.dnd && !state.ui.notifs.dnd_scheduled && std::env::var_os("WAYHOE_DRY_RUN").is_none() {
                            let _ = std::process::Command::new("canberra-gtk-play").args(["-i", "message-new-instant", "-d", "Wayhoe"]).spawn();
                        }
                        state.ui.notifs.push(n)
                    }
                    dbus::Msg::Close(id) => {
                        if state.ui.notifs.close(id) {
                            if let Some(c) = &state.dbus {
                                let _ = c.emit_signal(
                                    None::<&str>,
                                    "/org/freedesktop/Notifications",
                                    "org.freedesktop.Notifications",
                                    "NotificationClosed",
                                    &(id, 3u32),
                                );
                            }
                        }
                    }
                }
            }
        })?;
        state.dbus = dbus::start(tx);

        let (ptx, prx) = channel::channel();
        handle.insert_source(prx, |ev, _, state| {
        state.wake();
            if let channel::Event::Msg(portal::Msg::Screenshot { interactive, reply }) = ev {
                state.screenshot(interactive, screenshot::Dest::Portal(reply));
            }
        })?;
        state.portal = portal::start(ptx, state.dark_flag.clone());
    }
    let (claude_tx, claude_rx) = channel::channel::<String>();
    state.claude_tx = Some(claude_tx);
    handle.insert_source(claude_rx, |ev, _, state| {
        state.wake();
        if let (channel::Event::Msg(text), Some(s)) = (ev, &mut state.ui.spotlight) {
            s.answer = Some(text);
        }
    })?;
    let (clip_tx, clip_rx) = channel::channel::<String>();
    state.clip_tx = Some(clip_tx);
    handle.insert_source(clip_rx, |ev, _, state| {
        if let channel::Event::Msg(text) = ev {
            shell::clipboard::remember(&mut state.ui.clip_history, text);
        }
    })?;
    let (pk_tx, pk_rx) = channel::channel::<bool>();
    state.polkit_tx = Some(pk_tx);
    handle.insert_source(pk_rx, |ev, _, state| {
        state.wake();
        if let channel::Event::Msg(ok) = ev {
            if ok {
                if let Some(mut a) = state.ui.auth.take() {
                    a.finish(true);
                }
            } else if let Some(a) = &mut state.ui.auth {
                a.failed();
            }
        }
    })?;
    if !nested || std::env::var_os("WAYHOE_POLKIT").is_some() {
        let (tx, rx) = channel::channel();
        handle.insert_source(rx, |ev, _, state| { state.wake(); match ev {
            channel::Event::Msg(polkit::Msg::Begin {
                message,
                user,
                cookie,
                reply,
            }) => {
                // a newer request replaces an open one (which reports cancel)
                state.ui.auth = Some(shell::auth_dialog::AuthDialog::new(
                    message, user, cookie, reply,
                ));
            }
            channel::Event::Msg(polkit::Msg::Cancel { cookie })
                if state
                    .ui
                    .auth
                    .as_ref()
                    .map(|a| a.cookie == cookie)
                    .unwrap_or(false)
                => {
                    state.ui.auth = None;
                }
            _ => {}
        }})?;
        state.polkit = polkit::start(tx);
    }
    if !nested {
        // let D-Bus activated services (portals, polkit agents, ...) find this session;
        // a later KDE login re-imports its own values
        let _ = std::process::Command::new("dbus-update-activation-environment")
            .args([
                "--systemd",
                "WAYLAND_DISPLAY",
                "DISPLAY",
                "XDG_CURRENT_DESKTOP",
                "XDG_SESSION_TYPE",
                "WAYHOE_SOCKET",
            ])
            .spawn();
    }

    let (auth_tx, auth_rx) = channel::channel();
    state.auth_tx = Some(auth_tx);
    handle.insert_source(auth_rx, |ev, _, state| {
        state.wake();
        if let channel::Event::Msg(res) = ev {
            state.auth_result(res);
        }
    })?;
    handle.insert_source(
        smithay::reexports::calloop::timer::Timer::immediate(),
        |_, _, state| {
            state.check_idle();
            smithay::reexports::calloop::timer::TimeoutAction::ToDuration(Duration::from_secs(2))
        },
    )?;

    if std::env::var_os("WAYHOE_RESTARTED").is_some() {
        state.handle_ipc("notify Wayhoe recovered from a crash. Details are in ~/.local/state/wayhoe/crash.log");
    }

    // started once Xwayland is up (or after 3 s), so X11 apps get DISPLAY
    state.deferred_spawn = state.config.autostart.clone();
    state.deferred_spawn.extend(command);
    if state.xwm_starting {
        let _ = state.loop_handle.insert_source(smithay::reexports::calloop::timer::Timer::from_duration(Duration::from_secs(3)), |_, _, state| {
            state.flush_deferred_spawn();
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        });
    } else {
        state.flush_deferred_spawn();
    }

    let _ = appmenu::SIGNAL.set(state.loop_signal.clone());
    event_loop.run(None, &mut state, |state| {
        if appmenu::FRESH.swap(false, std::sync::atomic::Ordering::Relaxed) {
            state.wake();
        }
        for c in std::mem::take(&mut state.ui.expired) {
            state.notification_closed(c);
        }
        let _ = state.display_handle.flush_clients();
    })?;
    tracing::info!("bye");
    Ok(())
}
