//! Floating glass Dock with magnification, running indicators and launch bounce.
use super::{
    draw::{blit, fill_circle, fill_rrect, line, Rgba, Weight},
    hash_of, Action, GlassCtx, Layer, Resources, Theme, WinInfo,
};
use crate::render::WayhoeElement;
use smithay::{
    backend::renderer::gles::GlesRenderer,
    utils::{Logical, Point, Rectangle},
};
use std::{collections::HashMap, time::Instant};

pub const MARGIN: i32 = 6;
const PAD: f32 = 8.0;
const GAP: f32 = 6.0;
const TRASH: &str = "__trash__";
const APPS: &str = "__apps__";

#[derive(Clone, Debug, Hash)]
pub struct Item {
    pub id: String,
    pub running: bool,
}

pub struct Dock {
    layer: Layer,
    /// glass background
    pub rect: Rectangle<i32, Logical>,
    items: Vec<Item>,
    /// separator index: items before it are apps, after it the trash
    rects: Vec<Rectangle<i32, Logical>>,
    pointer: Option<Point<f64, Logical>>,
    mag: f32,
    last: Instant,
    bouncing: HashMap<String, Instant>,
    pub pressed: Option<usize>,
}

impl Default for Dock {
    fn default() -> Self {
        Dock {
            layer: Layer::default(),
            rect: Rectangle::default(),
            items: vec![],
            rects: vec![],
            pointer: None,
            mag: 0.0,
            last: Instant::now(),
            bouncing: HashMap::new(),
            pressed: None,
        }
    }
}

impl Dock {
    pub fn height(icon: f32) -> i32 {
        (icon + PAD * 2.0) as i32
    }

    /// Area reserved at the bottom of the screen (for zoom/snap).
    pub fn reserved(icon: f32) -> i32 {
        Self::height(icon) + MARGIN * 2
    }

    /// Hover zone: the background plus room above for magnified icons.
    pub fn hover_zone(&self, icon: f32, mag: f32) -> Rectangle<i32, Logical> {
        let extra = (icon * (mag - 1.0)) as i32 + 4;
        Rectangle::new(
            (
                self.rect.loc.x - 20,
                self.rect.loc.y - if self.pointer.is_some() { extra } else { 0 },
            )
                .into(),
            (self.rect.size.w + 40, self.rect.size.h + extra + MARGIN).into(),
        )
    }

    pub fn set_pointer(&mut self, p: Option<Point<f64, Logical>>) {
        self.pointer = p;
    }

    /// Center-top of an app's Dock icon.
    pub fn icon_center(&self, id: &str) -> Option<Point<i32, Logical>> {
        let i = self.items.iter().position(|it| it.id == id)?;
        let r = self.rects.get(i)?;
        Some((r.loc.x + r.size.w / 2, r.loc.y + r.size.h / 2).into())
    }

    pub fn bounce(&mut self, id: &str) {
        self.bouncing.insert(id.to_string(), Instant::now());
    }

    pub fn animating(&self) -> bool {
        !self.bouncing.is_empty()
            || (self.mag > 0.0 && self.mag < 1.0)
            || (self.pointer.is_some() && self.mag < 1.0)
    }

    pub fn item_at(&self, p: Point<f64, Logical>) -> Option<usize> {
        self.rects.iter().position(|r| {
            let r = r.to_f64();
            p.x >= r.loc.x - GAP as f64 / 2.0
                && p.x < r.loc.x + r.size.w + GAP as f64 / 2.0
                && p.y >= r.loc.y - 8.0
                && p.y <= self.rect.loc.y as f64 + self.rect.size.h as f64 + MARGIN as f64
        })
    }

    pub fn click(
        &mut self,
        p: Point<f64, Logical>,
        right: bool,
        res: &Resources,
    ) -> Option<Action> {
        let it = self.items.get(self.item_at(p)?)?.clone();
        if it.id == APPS {
            return Some(Action::Apps);
        }
        if it.id == TRASH {
            let cmd = if res.apps.contains_key("org.kde.dolphin") {
                "dolphin trash:/"
            } else {
                "xdg-open trash:///"
            };
            return Some(Action::Spawn(cmd.into()));
        }
        if right {
            return it.running.then(|| Action::QuitApp(it.id.clone()));
        }
        if !it.running {
            self.bounce(&it.id);
        }
        Some(Action::ActivateApp(it.id))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        r: &mut GlesRenderer,
        res: &Resources,
        theme: Theme,
        out_size: (i32, i32),
        pinned: &[String],
        windows: &[WinInfo],
        icon: f32,
        max_mag: f32,
        glass: &GlassCtx,
        out: &mut Vec<WayhoeElement>,
    ) {
        // items: pinned apps, then running unpinned ones, then the trash
        let mut items: Vec<Item> = std::iter::once(Item {
            id: APPS.into(),
            running: false,
        })
        .chain(
            pinned
                .iter()
                .filter(|id| {
                    res.apps.contains_key(id.as_str())
                        || id.as_str() == "wayhoe-settings"
                        || res.icon(id, 32).is_some()
                })
                .map(|id| Item {
                    id: id.clone(),
                    running: windows.iter().any(|w| {
                        res.app_for(&w.app_id)
                            .map(|a| &a.id == id)
                            .unwrap_or(&w.app_id == id)
                    }),
                }),
        )
        .collect();
        for w in windows {
            let id = res
                .app_for(&w.app_id)
                .map(|a| a.id.clone())
                .unwrap_or_else(|| w.app_id.clone());
            if !id.is_empty() && !items.iter().any(|i| i.id == id) {
                items.push(Item { id, running: true });
            }
        }
        let sep = items.len();
        items.push(Item {
            id: TRASH.into(),
            running: false,
        });
        // finished bounces: the app showed a window, or 2.4 s passed
        self.bouncing.retain(|id, t| {
            t.elapsed().as_secs_f32() < 2.4 && !items.iter().any(|i| &i.id == id && i.running)
        });

        // magnification eases in/out
        let dt = self.last.elapsed().as_secs_f32().min(0.05);
        self.last = Instant::now();
        let target = if self.pointer.is_some() { 1.0 } else { 0.0 };
        self.mag += (target - self.mag) * (dt * 14.0).min(1.0);
        if (self.mag - target).abs() < 0.01 {
            self.mag = target;
        }

        let n = items.len();
        let base_w = n as f32 * icon + (n - 1) as f32 * GAP + PAD * 2.0 + GAP * 2.0;
        let base_x = (out_size.0 as f32 - base_w) / 2.0;
        // base centers, used for the magnification falloff
        let mut centers = vec![];
        let mut x = base_x + PAD;
        for i in 0..n {
            if i == sep {
                x += GAP * 2.0;
            }
            centers.push(x + icon / 2.0);
            x += icon + GAP;
        }
        let px = self.pointer.map(|p| p.x as f32);
        let radius = icon * 2.6;
        let sizes: Vec<f32> = centers
            .iter()
            .map(|c| {
                let s = px.map(|px| {
                    let d = ((px - c) / radius).abs();
                    if d < 1.0 {
                        (d * std::f32::consts::FRAC_PI_2).cos().powi(2)
                    } else {
                        0.0
                    }
                });
                icon * (1.0 + (max_mag - 1.0) * s.unwrap_or(0.0) * self.mag)
            })
            .collect();
        let total: f32 = sizes.iter().sum::<f32>() + (n - 1) as f32 * GAP + PAD * 2.0 + GAP * 2.0;
        // keep the hovered icon under the pointer: grow around the base center
        let grow = total - base_w;
        let bg_x = base_x - grow / 2.0;
        let h = Self::height(icon);
        let bg_y = out_size.1 - MARGIN - h;
        self.rect = Rectangle::new(
            (bg_x.round() as i32, bg_y).into(),
            (total.round() as i32, h).into(),
        );

        self.rects.clear();
        let mut x = bg_x + PAD;
        for (i, s) in sizes.iter().enumerate() {
            if i == sep {
                x += GAP * 2.0;
            }
            let bottom = (bg_y + h) as f32 - PAD;
            self.rects.push(Rectangle::new(
                (x.round() as i32, (bottom - s).round() as i32).into(),
                (s.round() as i32, s.round() as i32).into(),
            ));
            x += s + GAP;
        }
        let hover = self.pointer.and_then(|p| self.item_at(p));

        // canvas covers magnified icons and the tooltip
        let top = (bg_y as f32 - icon * (max_mag - 1.0) - 44.0) as i32;
        let canvas = Rectangle::new(
            (self.rect.loc.x - 60, top).into(),
            (self.rect.size.w + 120, out_size.1 - top).into(),
        );
        let bounce: Vec<f32> = items
            .iter()
            .map(|it| {
                self.bouncing
                    .get(&it.id)
                    .map(|t| {
                        (t.elapsed().as_secs_f32() * std::f32::consts::PI * 2.4)
                            .sin()
                            .abs()
                            * icon
                            * 0.35
                    })
                    .unwrap_or(0.0)
            })
            .collect();
        let key = hash_of((
            theme.dark,
            &items,
            self.rects
                .iter()
                .map(|r| (r.loc.x, r.loc.y, r.size.w))
                .collect::<Vec<_>>(),
            hover,
            bounce.iter().map(|b| *b as i32).collect::<Vec<_>>(),
            self.pressed,
        ));
        let rects = self.rects.clone();
        let items_c = items.clone();
        let pressed = self.pressed;
        let rect = self.rect;
        self.layer.update(key, canvas, |p| {
            let ox = canvas.loc.x as f32;
            let oy = canvas.loc.y as f32;
            let px_size = (icon * max_mag).ceil() as u32;
            for (i, (it, rc)) in items_c.iter().zip(&rects).enumerate() {
                let (x, y, s) = (
                    rc.loc.x as f32 - ox,
                    rc.loc.y as f32 - oy - bounce[i],
                    rc.size.w as f32,
                );
                let pix = if it.id == APPS {
                    super::apps::apps_icon(px_size).map(std::rc::Rc::new)
                } else if it.id == TRASH {
                    res.named_icon(&["user-trash-full", "user-trash"], px_size)
                } else {
                    res.icon(&it.id, px_size)
                };
                let dim = if pressed == Some(i) { 0.7 } else { 1.0 };
                if let Some(pix) = pix {
                    blit(p, &pix, x, y, s, s, dim);
                } else {
                    fill_rrect(p, x, y, s, s, s * 0.22, theme.tile());
                }
                if it.running {
                    let c = if theme.dark {
                        Rgba::hex(0xffffff, 0.8)
                    } else {
                        Rgba::hex(0x000000, 0.55)
                    };
                    fill_circle(
                        p,
                        x + s / 2.0,
                        (rect.loc.y + rect.size.h) as f32 - oy - 3.5,
                        2.0,
                        c,
                    );
                }
            }
            // separator before the trash
            if let Some(rc) = rects.get(sep) {
                let sx = rc.loc.x as f32 - ox - GAP * 1.5;
                let y0 = rect.loc.y as f32 - oy + 12.0;
                line(
                    p,
                    sx,
                    y0,
                    sx,
                    y0 + rect.size.h as f32 - 24.0,
                    1.0,
                    theme.separator(),
                );
            }
            // tooltip
            if let Some(i) = hover {
                let name = match items_c[i].id.as_str() {
                    TRASH => "Trash".to_string(),
                    APPS => "Apps".to_string(),
                    id => res.app_name(id),
                };
                let f = &res.fonts;
                let tw = f.width(&name, 13.0, Weight::Regular);
                let rc = rects[i];
                let cx = rc.loc.x as f32 - ox + rc.size.w as f32 / 2.0;
                let (bw, bh) = (tw + 20.0, 24.0);
                let by = rc.loc.y as f32 - oy - bh - 10.0 - bounce[i];
                let bx = (cx - bw / 2.0).max(2.0);
                let bg = if theme.dark {
                    Rgba::hex(0x2c2c2e, 0.94)
                } else {
                    Rgba::hex(0xf2f2f4, 0.94)
                };
                fill_rrect(p, bx, by, bw, bh, 8.0, theme.separator());
                fill_rrect(p, bx + 0.5, by + 0.5, bw - 1.0, bh - 1.0, 7.5, bg);
                f.draw(
                    p,
                    &name,
                    bx + 10.0,
                    by + 16.5,
                    13.0,
                    Weight::Regular,
                    theme.label(),
                );
            }
        });
        self.items = items;
        if let Some(e) = self.layer.element(r, 1.0) {
            out.push(e);
        }
        let radius = (h as f32 * 0.38).min(26.0);
        out.push(glass.panel(self.rect, &theme.glass(radius)));
        out.push(glass.shadow(self.rect, radius, 0.6));
    }
}
