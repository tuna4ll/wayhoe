//! Lock screen: date, big clock, avatar, glass password field. Passwords are
//! checked with PAM on a worker thread; nothing else is drawn while locked.
use super::{
    apps::render_icon,
    draw::{fill_circle, fill_rrect, tiny_skia, Rgba, Weight},
    hash_of, GlassCtx, Layer, Resources, Theme,
};
use crate::render::WayhoeElement;
use smithay::{
    backend::renderer::gles::GlesRenderer,
    input::keyboard::{keysyms as ks, Keysym},
    utils::Rectangle,
};
use std::time::Instant;

#[derive(PartialEq, Debug, Clone)]
pub enum Phase {
    Typing,
    Checking,
    Failed(Instant),
    Error(String),
}

pub struct Lock {
    pub password: String,
    pub phase: Phase,
    pub opened: Instant,
    user: String,
    full_name: String,
    /// greeter: everyone who can log in (←/→ switches)
    users: Vec<String>,
    avatar: Option<tiny_skia::Pixmap>,
    clock: Layer,
    bottom: Layer,
}

fn passwd_entry(user: &str) -> Option<String> {
    let text = std::fs::read_to_string("/etc/passwd").ok()?;
    let line = text.lines().find(|l| l.split(':').next() == Some(user))?;
    let gecos = line
        .split(':')
        .nth(4)?
        .split(',')
        .next()?
        .trim()
        .to_string();
    (!gecos.is_empty()).then_some(gecos)
}

fn home_of(user: &str) -> Option<String> {
    let text = std::fs::read_to_string("/etc/passwd").ok()?;
    text.lines().find(|l| l.split(':').next() == Some(user))?.split(':').nth(5).map(String::from)
}

/// Accounts with uid >= 1000 and a real shell.
pub fn login_users() -> Vec<String> {
    let text = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            let uid: u32 = f.get(2)?.parse().ok()?;
            let shell = f.get(6)?;
            ((1000..60000).contains(&uid) && !shell.ends_with("nologin") && !shell.ends_with("false")).then(|| f[0].to_string())
        })
        .collect()
}

pub fn current_user() -> String {
    std::env::var("USER").unwrap_or_else(|_| "user".into())
}

/// PAM service: our own file if installed, else vlock's (a console locker), else login.
pub fn pam_service() -> &'static str {
    ["wayhoe", "vlock", "login"]
        .into_iter()
        .find(|s| std::path::Path::new(&format!("/etc/pam.d/{s}")).exists())
        .unwrap_or("login")
}

/// Blocking PAM check; call off the main thread.
pub fn authenticate(user: &str, password: &str) -> Result<bool, String> {
    let mut client =
        pam::Client::with_password(pam_service()).map_err(|e| format!("PAM: {e:?}"))?;
    client.conversation_mut().set_credentials(user, password);
    Ok(client.authenticate().is_ok())
}

impl Lock {
    pub fn new() -> Self {
        Self::for_user(current_user(), vec![])
    }

    /// Login screen: human accounts from /etc/passwd.
    pub fn greeter() -> Self {
        let users = login_users();
        let first = users.first().cloned().unwrap_or_else(current_user);
        Self::for_user(first, users)
    }

    fn for_user(user: String, users: Vec<String>) -> Self {
        let home = home_of(&user).unwrap_or_default();
        let avatar = [
            format!("{home}/.face"),
            format!("{home}/.face.icon"),
            format!("/var/lib/AccountsService/icons/{user}"),
        ]
        .iter()
        .find_map(|p| render_icon(std::path::Path::new(p), 160));
        Lock {
            password: String::new(),
            phase: Phase::Typing,
            opened: Instant::now(),
            full_name: passwd_entry(&user).unwrap_or_else(|| user.clone()),
            user,
            users,
            avatar,
            clock: Layer::default(),
            bottom: Layer::default(),
        }
    }

    pub fn user(&self) -> &str {
        &self.user
    }

    /// Returns the password to check when Return is pressed.
    pub fn key(&mut self, sym: Keysym, text: Option<String>) -> Option<String> {
        if self.phase == Phase::Checking {
            return None;
        }
        if matches!(self.phase, Phase::Failed(_) | Phase::Error(_)) {
            self.phase = Phase::Typing;
        }
        match sym.raw() {
            ks::KEY_Return | ks::KEY_KP_Enter if !self.password.is_empty() => {
                self.phase = Phase::Checking;
                return Some(self.password.clone());
            }
            ks::KEY_BackSpace => {
                self.password.pop();
            }
            ks::KEY_Escape => self.password.clear(),
            ks::KEY_Left | ks::KEY_Right if self.password.is_empty() && self.users.len() > 1 => {
                let i = self.users.iter().position(|u| *u == self.user).unwrap_or(0);
                let n = self.users.len();
                let j = if sym.raw() == ks::KEY_Right { (i + 1) % n } else { (i + n - 1) % n };
                let users = std::mem::take(&mut self.users);
                *self = Self::for_user(users[j].clone(), users);
            }
            _ => {
                if let Some(t) =
                    text.filter(|t| !t.is_empty() && t.chars().all(|c| !c.is_control()))
                {
                    if self.password.chars().count() < 256 {
                        self.password.push_str(&t);
                    }
                }
            }
        }
        None
    }

    pub fn result(&mut self, ok: Result<bool, String>) -> bool {
        // never keep the secret around longer than needed
        self.password.clear();
        match ok {
            Ok(true) => true,
            Ok(false) => {
                self.phase = Phase::Failed(Instant::now());
                false
            }
            Err(e) => {
                self.phase = Phase::Error(e);
                false
            }
        }
    }

    pub fn animating(&self) -> bool {
        matches!(self.phase, Phase::Failed(t) if t.elapsed().as_secs_f32() < 0.5)
            || self.phase == Phase::Checking
            || self.opened.elapsed().as_secs_f32() < 0.4
    }

    pub fn render(
        &mut self,
        r: &mut GlesRenderer,
        res: &Resources,
        theme: Theme,
        size: (i32, i32),
        clock_24h: bool,
        glass: &GlassCtx,
        out: &mut Vec<WayhoeElement>,
    ) {
        let (w, h) = size;
        let now = chrono::Local::now();
        let date = now.format("%A, %-d %B").to_string();
        let time = if clock_24h {
            now.format("%H:%M").to_string()
        } else {
            now.format("%-I:%M").to_string()
        };
        let f = &res.fonts;
        let white = Rgba::hex(0xffffff, 0.96);
        let shade = Rgba::hex(0x000000, 0.18);

        let top = Rectangle::new((0, 60).into(), (w, 200).into());
        self.clock.update(hash_of((&date, &time, w)), top, |p| {
            let dw = f.width(&date, 24.0, Weight::Semibold);
            f.draw(
                p,
                &date,
                (w as f32 - dw) / 2.0,
                41.0,
                24.0,
                Weight::Semibold,
                shade,
            );
            f.draw(
                p,
                &date,
                (w as f32 - dw) / 2.0,
                40.0,
                24.0,
                Weight::Semibold,
                white,
            );
            let tw = f.width(&time, 120.0, Weight::Bold);
            f.draw(
                p,
                &time,
                (w as f32 - tw) / 2.0,
                172.0,
                120.0,
                Weight::Bold,
                shade,
            );
            f.draw(
                p,
                &time,
                (w as f32 - tw) / 2.0,
                170.0,
                120.0,
                Weight::Bold,
                white,
            );
        });

        // shake on a wrong password
        let shake = match self.phase {
            Phase::Failed(t) => {
                let s = t.elapsed().as_secs_f32();
                if s < 0.45 {
                    ((s * 40.0).sin() * 14.0 * (1.0 - s / 0.45)) as i32
                } else {
                    0
                }
            }
            _ => 0,
        };
        let field = Rectangle::new(((w - 240) / 2 + shake, h - 150).into(), (240, 36).into());
        let bottom = Rectangle::new(((w - 400) / 2, h - 300).into(), (400, 200).into());
        let (pw_len, phase, name) = (
            self.password.chars().count(),
            self.phase.clone(),
            self.full_name.clone(),
        );
        let avatar = &self.avatar;
        let fx = field.loc.x - bottom.loc.x;
        let initial = name
            .chars()
            .next()
            .unwrap_or('?')
            .to_uppercase()
            .to_string();
        let blink = (self.opened.elapsed().as_millis() / 530).is_multiple_of(2);
        self.bottom.update(
            hash_of((pw_len, format!("{phase:?}"), shake, blink)),
            bottom,
            |p| {
                let cx = 200.0;
                // avatar
                fill_circle(p, cx, 44.0, 42.0, Rgba::hex(0xffffff, 0.35));
                if let Some(a) = avatar {
                    if let Some(path) = tiny_skia::PathBuilder::from_circle(cx, 44.0, 40.0) {
                        let s = 80.0 / a.width() as f32;
                        let paint = tiny_skia::Paint {
                            shader: tiny_skia::Pattern::new(
                                a.as_ref(),
                                tiny_skia::SpreadMode::Pad,
                                tiny_skia::FilterQuality::Bicubic,
                                1.0,
                                tiny_skia::Transform::from_row(s, 0.0, 0.0, s, cx - 40.0, 4.0),
                            ),
                            anti_alias: true,
                            ..Default::default()
                        };
                        p.fill_path(
                            &path,
                            &paint,
                            tiny_skia::FillRule::Winding,
                            super::draw::xf(),
                            None,
                        );
                    }
                } else {
                    fill_circle(p, cx, 44.0, 40.0, Rgba::hex(0x8e8e93, 1.0));
                    let iw = f.width(&initial, 34.0, Weight::Semibold);
                    f.draw(
                        p,
                        &initial,
                        cx - iw / 2.0,
                        56.0,
                        34.0,
                        Weight::Semibold,
                        white,
                    );
                }
                let nw = f.width(&name, 16.0, Weight::Semibold);
                f.draw(
                    p,
                    &name,
                    cx - nw / 2.0,
                    114.0,
                    16.0,
                    Weight::Semibold,
                    white,
                );
                // field contents (the glass itself is a separate element)
                let fy = 150.0;
                let fxf = fx as f32;
                match &phase {
                    Phase::Checking => {
                        let t = "Checking…";
                        let tw = f.width(t, 13.0, Weight::Regular);
                        f.draw(
                            p,
                            t,
                            fxf + (240.0 - tw) / 2.0,
                            fy + 23.0,
                            13.0,
                            Weight::Regular,
                            white.alpha(0.8),
                        );
                    }
                    Phase::Error(e) => {
                        let t = f.ellipsize(e, 12.0, Weight::Regular, 380.0);
                        let tw = f.width(&t, 12.0, Weight::Regular);
                        f.draw(
                            p,
                            &t,
                            cx - tw / 2.0,
                            fy + 23.0,
                            12.0,
                            Weight::Regular,
                            white,
                        );
                    }
                    _ if pw_len == 0 => {
                        let t = "Enter Password";
                        let tw = f.width(t, 13.0, Weight::Regular);
                        f.draw(
                            p,
                            t,
                            fxf + (240.0 - tw) / 2.0,
                            fy + 23.0,
                            13.0,
                            Weight::Regular,
                            white.alpha(0.6),
                        );
                    }
                    _ => {
                        let n = pw_len.min(20) as f32;
                        let x0 = fxf + 120.0 - n * 6.0;
                        for i in 0..pw_len.min(20) {
                            fill_circle(p, x0 + 6.0 + i as f32 * 12.0, fy + 18.0, 3.6, white);
                        }
                        if blink {
                            fill_rrect(p, x0 + n * 12.0 + 4.0, fy + 9.0, 1.5, 18.0, 0.75, white);
                        }
                    }
                }
            },
        );
        let alpha = super::ease_out(self.opened.elapsed().as_secs_f32() / 0.35);
        if let Some(e) = self.clock.element(r, alpha) {
            out.push(e);
        }
        if let Some(e) = self.bottom.element(r, alpha) {
            out.push(e);
        }
        let mut style = theme.glass(18.0);
        style.tint = [1.0, 1.0, 1.0, 0.18];
        style.alpha = alpha;
        out.push(glass.panel(field, &style));
    }
}
