//! Headless backend: renders offscreen on a GPU render node, no window and no
//! DRM master. Used for automated checks (`--headless` + `WAYHOE_SCRIPT`).
//!
//! Script lines: `move X Y`, `click X Y [right]`, `key super+space`,
//! `type TEXT`, `wait MS`, `shot PATH`, `exit`.
use std::{collections::VecDeque, time::Duration};

use smithay::{
    backend::{
        allocator::{gbm::GbmDevice, Fourcc},
        egl::{EGLContext, EGLDisplay},
        input::{ButtonState, KeyState},
        renderer::{
            damage::OutputDamageTracker,
            gles::{GlesRenderer, GlesTexture},
            Bind, ExportMem, ImportDma, ImportMemWl, Offscreen,
        },
    },
    input::keyboard::Keycode,
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::calloop::timer::{TimeoutAction, Timer},
    utils::{Rectangle, Size, Transform},
};

use crate::{
    backend::Backend,
    input::{BTN_LEFT, BTN_RIGHT},
    Wayhoe,
};

pub struct HeadlessData {
    pub renderer: GlesRenderer,
    damage: OutputDamageTracker,
    output: Output,
    tex: GlesTexture,
    size: Size<i32, smithay::utils::Physical>,
    script: VecDeque<String>,
    wait_until: std::time::Instant,
    shot: Option<String>,
}

pub fn init(state: &mut Wayhoe, w: i32, h: i32) -> Result<(), Box<dyn std::error::Error>> {
    let node = std::fs::read_dir("/dev/dri")?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().starts_with("renderD"))
                .unwrap_or(false)
        })
        .min()
        .ok_or("no render node")?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&node)?;
    let gbm = GbmDevice::new(file)?;
    let display = unsafe { EGLDisplay::new(gbm)? };
    let ctx = EGLContext::new(&display)?;
    let mut renderer = unsafe { GlesRenderer::new(ctx)? };
    let size = Size::from((w, h));
    let tex: GlesTexture = renderer.create_buffer(
        Fourcc::Abgr8888,
        smithay::utils::Size::<i32, smithay::utils::Buffer>::from((w, h)),
    )?;

    let mode = Mode {
        size,
        refresh: 60_000,
    };
    let output = Output::new(
        "headless".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Wayhoe".into(),
            model: "Headless".into(),
        },
    );
    let _global = output.create_global::<Wayhoe>(&state.display_handle);
    let scale = smithay::output::Scale::Fractional(state.config.output_scale("headless"));
    output.change_current_state(
        Some(mode),
        Some(Transform::Normal),
        Some(scale),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);
    state.space.map_output(&output, (0, 0));

    let formats = renderer.dmabuf_formats();
    state.dmabuf_global = Some(
        state
            .dmabuf_state
            .create_global::<Wayhoe>(&state.display_handle, formats),
    );
    state.shm_state.update_formats(renderer.shm_formats());

    let script = std::env::var("WAYHOE_SCRIPT")
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|s| {
            s.lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .collect()
        })
        .unwrap_or_default();
    let damage = OutputDamageTracker::from_output(&output);
    state.backend = Backend::Headless(HeadlessData {
        renderer,
        damage,
        output,
        tex,
        size,
        script,
        wait_until: std::time::Instant::now(),
        shot: None,
    });

    state
        .loop_handle
        .insert_source(Timer::immediate(), |_, _, state| {
            state.headless_step();
            TimeoutAction::ToDuration(Duration::from_millis(16))
        })?;
    Ok(())
}

impl Wayhoe {
    fn headless_step(&mut self) {
        let step_start = std::time::Instant::now();
        // run script lines until a wait
        loop {
            let Backend::Headless(h) = &mut self.backend else {
                return;
            };
            if std::time::Instant::now() < h.wait_until {
                break;
            }
            let Some(line) = h.script.pop_front() else {
                break;
            };
            tracing::debug!("script: {line}");
            // like real input: any scripted event asks for a frame
            self.wake();
            let mut it = line.split_whitespace();
            let cmd = it.next().unwrap_or("");
            let args: Vec<&str> = it.collect();
            let num = |i: usize| {
                args.get(i)
                    .and_then(|v| v.parse::<f64>().ok())
                    .unwrap_or(0.0)
            };
            let t = self.start_time.elapsed().as_millis() as u32;
            match cmd {
                "move" => self.test_motion((num(0), num(1)).into(), t),
                "click" => {
                    self.test_motion((num(0), num(1)).into(), t);
                    let b = if args.get(2) == Some(&"right") {
                        BTN_RIGHT
                    } else {
                        BTN_LEFT
                    };
                    self.test_button(b, ButtonState::Pressed, t);
                    self.test_button(b, ButtonState::Released, t + 1);
                }
                "drag" => {
                    // press at (x1,y1), glide to (x2,y2) in steps, release
                    let (x1, y1, x2, y2) = (num(0), num(1), num(2), num(3));
                    self.test_motion((x1, y1).into(), t);
                    self.test_button(BTN_LEFT, ButtonState::Pressed, t);
                    for i in 1..=20 {
                        let f = i as f64 / 20.0;
                        self.test_motion((x1 + (x2 - x1) * f, y1 + (y2 - y1) * f).into(), t + i);
                    }
                    if args.get(4) != Some(&"hold") {
                        self.test_button(BTN_LEFT, ButtonState::Released, t + 21);
                    }
                }
                "release" => self.test_button(BTN_LEFT, ButtonState::Released, t),
                "key" => self.test_key(args.first().copied().unwrap_or("")),
                "type" => {
                    for ch in line[5..].chars() {
                        self.test_key(&ch.to_string());
                    }
                }
                "wait" => {
                    if let Backend::Headless(h) = &mut self.backend {
                        h.wait_until =
                            std::time::Instant::now() + Duration::from_millis(num(0) as u64);
                    }
                }
                "shot" => {
                    if let Backend::Headless(h) = &mut self.backend {
                        h.shot = args.first().map(|s| s.to_string());
                    }
                    // capture now, before later lines change the scene
                    break;
                }
                "stats" => {
                    if let Some(f) = args.first() {
                        let _ = std::fs::write(f, self.frame_stats.json());
                    }
                }
                "fps" => self.frame_stats.hud = !self.frame_stats.hud,
                "exit" => self.loop_signal.stop(),
                other => tracing::warn!("script: unknown command {other}"),
            }
        }
        if std::env::var_os("WAYHOE_FRAMELOG").is_some() && step_start.elapsed().as_millis() > 8 {
            tracing::info!("script step took {} ms", step_start.elapsed().as_millis());
        }
        let needed = match &self.backend {
            Backend::Headless(h) => h.shot.is_some() || self.needs_render(&h.output),
            _ => false,
        };
        if needed {
            self.headless_render();
        }
    }

    fn test_key(&mut self, combo: &str) {
        // evdev codes for the few keys scripts need
        let code = |k: &str| -> Option<u32> {
            Some(match k {
                "super" => 125,
                "shift" => 42,
                "ctrl" => 29,
                "alt" => 56,
                "space" | " " => 57,
                "tab" => 15,
                "return" | "enter" => 28,
                "escape" => 1,
                "backspace" => 14,
                "minus" => 12,
                "grave" => 41,
                "print" => 99,
                "delete" => 111,
                "f11" => 87,
                "f12" => 88,
                k if k.len() >= 2 && k.starts_with('f') && k[1..].parse::<u32>().map(|n| (1..=10).contains(&n)).unwrap_or(false) => 58 + k[1..].parse::<u32>().unwrap(),
                "equal" => 13,
                "up" => 103,
                "down" => 108,
                "left" => 105,
                "right" => 106,
                k if k.len() == 1 && k.as_bytes()[0].is_ascii_digit() => {
                    let d = k.as_bytes()[0] - b'0';
                    if d == 0 {
                        11
                    } else {
                        d as u32 + 1
                    }
                }
                k if k.len() == 1 => {
                    let c = k.chars().next()?.to_ascii_lowercase();
                    "qwertyuiop"
                        .find(c)
                        .map(|i| 16 + i as u32)
                        .or_else(|| "asdfghjkl".find(c).map(|i| 30 + i as u32))
                        .or_else(|| "zxcvbnm".find(c).map(|i| 44 + i as u32))?
                }
                _ => return None,
            })
        };
        let keys: Vec<u32> = combo.split('+').filter_map(code).collect();
        let t = self.start_time.elapsed().as_millis() as u32;
        for k in &keys {
            self.test_key_event(*k, KeyState::Pressed, t);
        }
        for k in keys.iter().rev() {
            self.test_key_event(*k, KeyState::Released, t);
        }
    }

    fn test_key_event(&mut self, code: u32, st: KeyState, t: u32) {
        self.key_event(Keycode::new(code + 8), st, t);
    }

    fn headless_render(&mut self) {
        let Backend::Headless(mut h) = std::mem::replace(&mut self.backend, Backend::None) else {
            return;
        };
        let output = h.output.clone();
        let res = (|| -> Result<(), Box<dyn std::error::Error>> {
            let elements = self.scene(&mut h.renderer, &output);
            self.take_pending_screenshot(&mut h.renderer, &elements, h.size);
            let elements = self.postprocess(&mut h.renderer, elements, &output);
            let mut fb = h.renderer.bind(&mut h.tex)?;
            let damaged = h
                .damage
                .render_output(&mut h.renderer, &mut fb, 0, &elements, [0.05, 0.05, 0.08, 1.0])?
                .damage
                .map(|d| !d.is_empty())
                .unwrap_or(false);
            if let Some(path) = h.shot.take() {
                let region = Rectangle::from_size((h.size.w, h.size.h).into());
                let map = h.renderer.copy_framebuffer(&fb, region, Fourcc::Abgr8888)?;
                let data = h.renderer.map_texture(&map)?.to_vec();
                image::save_buffer(
                    &path,
                    &data,
                    h.size.w as u32,
                    h.size.h as u32,
                    image::ColorType::Rgba8,
                )?;
                tracing::info!("screenshot saved to {path}");
            }
            drop(fb);
            self.fulfil_screencopy(&mut h.renderer, &elements, &output, damaged);
            Ok(())
        })();
        if let Err(err) = res {
            tracing::warn!("headless render failed: {err}");
        }
        self.backend = Backend::Headless(h);
        self.post_render(&output);
    }
}
