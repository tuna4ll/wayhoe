//! End-to-end checks: run the real compositor headless with a script and look
//! at what it drew. Skipped when there is no GPU render node.
use std::{path::{Path, PathBuf}, process::Command, time::Duration};

/// One compositor at a time: parallel runs fight over the GPU and skew timings.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn gpu() -> bool {
    std::fs::read_dir("/dev/dri").map(|d| d.flatten().any(|e| e.file_name().to_string_lossy().starts_with("renderD"))).unwrap_or(false)
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("wayhoe-test-{}-{name}", std::process::id()));
    std::fs::create_dir_all(d.join("cfg/wayhoe")).unwrap();
    std::fs::write(d.join("cfg/wayhoe/config.toml"), "theme = \"light\"\nwidgets = []\n").unwrap();
    d
}

/// Runs `script` (shots go to `dir`); returns the child's peak RSS in MB sampled while it ran.
fn run(dir: &Path, script: &str) -> f64 {
    run_client(dir, script, None)
}

/// Same, with a client command started inside the compositor. A compositor
/// that stops making progress fails the test after 30 s instead of hanging.
fn run_client(dir: &Path, script: &str, client: Option<&str>) -> f64 {
    let s = dir.join("script");
    std::fs::write(&s, script.replace("$D", dir.to_str().unwrap())).unwrap();
    let mut args = vec!["--headless".to_string(), "1280x720".to_string()];
    if let Some(c) = client {
        args.extend(["-c".to_string(), c.to_string()]);
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_wayhoe"))
        .args(&args)
        .env("WAYHOE_SCRIPT", &s)
        .env("WAYHOE_DRY_RUN", "1")
        .env("XDG_CONFIG_HOME", dir.join("cfg"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env_remove("WAYLAND_DISPLAY")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut peak = 0.0f64;
    for _ in 0..300 {
        if let Ok(Some(st)) = child.try_wait() {
            assert!(st.success(), "compositor exited with {st}");
            return peak;
        }
        if let Ok(s) = std::fs::read_to_string(format!("/proc/{}/status", child.id())) {
            if let Some(kb) = s.lines().find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok()) {
                peak = peak.max(kb / 1024.0);
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("compositor did not finish the script in 30 s (hung?)");
}

fn rgb(img: &image::RgbaImage, x: u32, y: u32) -> [u8; 3] {
    let p = img.get_pixel(x, y);
    [p[0], p[1], p[2]]
}

fn region_diff(a: &image::RgbaImage, b: &image::RgbaImage, x0: u32, y0: u32, w: u32, h: u32) -> f64 {
    let mut sum = 0u64;
    for y in y0..y0 + h {
        for x in x0..x0 + w {
            let (p, q) = (a.get_pixel(x, y), b.get_pixel(x, y));
            sum += (0..3).map(|i| (p[i] as i32 - q[i] as i32).unsigned_abs() as u64).sum::<u64>();
        }
    }
    sum as f64 / (w * h * 3) as f64
}

#[test]
fn desktop_spotlight_and_memory() {
    if !gpu() {
        eprintln!("no /dev/dri/renderD*: skipped");
        return;
    }
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let d = scratch("desk");
    let peak = run(&d, "wait 2500\nshot $D/a.png\nkey super+space\nwait 600\nshot $D/b.png\nkey escape\nwait 600\nshot $D/c.png\nexit\n");
    let a = image::open(d.join("a.png")).unwrap().to_rgba8();
    let b = image::open(d.join("b.png")).unwrap().to_rgba8();
    let c = image::open(d.join("c.png")).unwrap().to_rgba8();
    assert_eq!(a.dimensions(), (1280, 720));
    // the generated light wallpaper is blue-ish, not black
    let mid = rgb(&a, 640, 360);
    assert!(mid[2] > 120 && mid[2] > mid[0], "wallpaper pixel {mid:?}");
    // the Dock sits at the bottom center and differs from the plain wallpaper above it
    let dock = rgb(&a, 640, 690);
    let above = rgb(&a, 640, 600);
    assert_ne!(dock, above, "no Dock drawn");
    // Spotlight opens over the middle of the screen and closes again
    assert!(region_diff(&a, &b, 340, 150, 600, 80) > 8.0, "Spotlight did not appear");
    assert!(region_diff(&a, &c, 340, 150, 600, 80) < 2.0, "Spotlight did not close");
    // regression guard: fonts once cost ~1 GB; a desktop should stay well under 400 MB
    assert!(peak > 0.0 && peak < 400.0, "peak RSS {peak:.0} MB");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn invert_colors() {
    if !gpu() {
        eprintln!("no /dev/dri/renderD*: skipped");
        return;
    }
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let d = scratch("a11y");
    run(&d, "wait 2500\nmove 640 360\nshot $D/a.png\nkey ctrl+alt+super+8\nwait 400\nshot $D/b.png\nexit\n");
    let a = image::open(d.join("a.png")).unwrap().to_rgba8();
    let b = image::open(d.join("b.png")).unwrap().to_rgba8();
    let (p, q) = (rgb(&a, 640, 360), rgb(&b, 640, 360));
    for i in 0..3 {
        assert!((p[i] as i32 + q[i] as i32 - 255).abs() <= 6, "not inverted: {p:?} vs {q:?}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// Runs a script with Quick Look showing a solid red picture as the test window.
fn run_with_window(dir: &Path, script: &str) {
    let png = dir.join("red.png");
    image::RgbaImage::from_pixel(400, 300, image::Rgba([255, 0, 0, 255])).save(&png).unwrap();
    let ql = env!("CARGO_BIN_EXE_wayhoe-quicklook");
    run_client(dir, script, Some(&format!("{ql} {}", png.display())));
}

/// Bounding box (x0, y0, x1, y1) of pure-ish red pixels.
fn red_box(path: PathBuf) -> Option<(u32, u32, u32, u32)> {
    let img = image::open(path).unwrap().to_rgba8();
    let mut b: Option<(u32, u32, u32, u32)> = None;
    for (x, y, p) in img.enumerate_pixels() {
        if p[0] > 220 && p[1] < 40 && p[2] < 40 {
            b = Some(match b {
                None => (x, y, x, y),
                Some((a, c, d, e)) => (a.min(x), c.min(y), d.max(x), e.max(y)),
            });
        }
    }
    b
}

#[test]
fn window_drag_snap_minimize_and_mission_control() {
    if !gpu() {
        eprintln!("no /dev/dri/renderD*: skipped");
        return;
    }
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let d = scratch("win");
    // find the window first, then drive it
    run_with_window(&d, "wait 2500\nshot $D/a.png\nexit\n");
    let (x0, y0, x1, _) = red_box(d.join("a.png")).expect("test window not shown");
    assert_eq!((x1 - x0 + 1, red_box(d.join("a.png")).unwrap().3 - y0 + 1), (400, 300));
    // the title bar sits right above the content
    let (tx, ty) = ((x0 + x1) / 2, y0 - 14);
    run_with_window(
        &d,
        &format!(
            "wait 2500\ndrag {tx} {ty} 1 400\nwait 700\nshot $D/b.png\nkey super+m\nwait 700\nshot $D/c.png\nexit\n"
        ),
    );
    // snapped to the left half: the picture is centred in x 0..640
    let (bx0, _, bx1, _) = red_box(d.join("b.png")).expect("window vanished after the drag");
    let cx = (bx0 + bx1) / 2;
    assert!((cx as i32 - 320).abs() < 30, "not tiled left, picture centre at x={cx}");
    assert!(red_box(d.join("c.png")).is_none(), "still visible after minimize");

    run_with_window(&d, "wait 2500\nkey ctrl+super+up\nwait 900\nshot $D/m.png\nkey escape\nwait 700\nshot $D/n.png\nexit\n");
    let (mx0, my0, mx1, my1) = red_box(d.join("m.png")).expect("no window in Mission Control");
    let area = (mx1 - mx0) * (my1 - my0);
    assert!(area < 400 * 300 && area > 400 * 300 / 20, "Mission Control thumbnail area {area}");
    assert_eq!(red_box(d.join("n.png")).map(|b| (b.2 - b.0 + 1, b.3 - b.1 + 1)), Some((400, 300)), "window not back after Escape");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn animations_keep_frame_rate() {
    if !gpu() {
        eprintln!("no /dev/dri/renderD*: skipped");
        return;
    }
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let d = scratch("perf");
    // one untimed pass first: the first run after a build reads every icon
    // from a cold disk cache, which is the machine's time, not the compositor's;
    // measured (dropped frames): the second pass
    let pass = "key super+a\nwait 900\nkey escape\nwait 600\nkey ctrl+super+up\nwait 900\nkey escape\nwait 600\nkey super+space\nwait 500\nkey escape\nwait 500\n";
    run(&d, &format!("wait 2500\n{pass}stats $D/s0.json\n{pass}stats $D/s1.json\nexit\n"));
    let read = |f: &str| -> serde_json::Value { serde_json::from_str(&std::fs::read_to_string(d.join(f)).unwrap()).unwrap() };
    let (a, b) = (read("s0.json"), read("s1.json"));
    let dropped = b["dropped"].as_u64().unwrap() - a["dropped"].as_u64().unwrap();
    let p50 = b["p50_ms"].as_f64().unwrap();
    eprintln!("frames {} dropped {dropped} p50 {p50:.2} ms p99 {:.2} ms", b["frames"], b["p99_ms"]);
    assert!(p50 < 8.0, "median frame {p50:.1} ms");
    // the Apps grid decodes a page of icons each time it opens (its icon cache
    // is trimmed on close, to give the memory back): that frame or two misses
    assert!(dropped <= 2, "{dropped} frames dropped during animations");
    let _ = std::fs::remove_dir_all(&d);
}
