//! Apps: full-screen glass grid of every installed application, with search
//! and pages.
use super::{
    contains,
    draw::{blit, fill_circle, fill_rrect, stroke_path, tiny_skia::PathBuilder, Rgba, Weight},
    hash_of, GlassCtx, Layer, Resources, Theme,
};
use crate::render::WayhoeElement;
use smithay::{
    backend::renderer::gles::GlesRenderer,
    input::keyboard::{keysyms as ks, Keysym},
    utils::{Logical, Point, Rectangle},
};
use std::time::Instant;

const COLS: usize = 7;
const ROWS: usize = 5;
const ICON: f32 = 88.0;

pub struct Launchpad {
    pub query: String,
    pub page: usize,
    apps: Vec<String>,
    cells: Vec<(usize, Rectangle<i32, Logical>)>,
    dots: Vec<Rectangle<i32, Logical>>,
    hover: Option<usize>,
    layer: Layer,
    opened: Instant,
    closing: Option<Instant>,
}

impl Launchpad {
    pub fn new(res: &Resources) -> Self {
        let mut lp = Launchpad {
            query: String::new(),
            page: 0,
            apps: vec![],
            cells: vec![],
            dots: vec![],
            hover: None,
            layer: Layer::default(),
            opened: Instant::now(),
            closing: None,
        };
        lp.filter(res);
        lp
    }

    fn filter(&mut self, res: &Resources) {
        let q = self.query.to_lowercase();
        let mut v: Vec<(&str, &str)> = res
            .apps
            .values()
            .filter(|a| {
                q.is_empty()
                    || a.name.to_lowercase().contains(&q)
                    || a.id.to_lowercase().contains(&q)
            })
            .map(|a| (a.name.as_str(), a.id.as_str()))
            .collect();
        v.sort_by_key(|(n, _)| n.to_lowercase());
        self.apps = v.into_iter().map(|(_, id)| id.to_string()).collect();
        self.page = 0;
    }

    fn pages(&self) -> usize {
        self.apps.len().div_ceil(COLS * ROWS).max(1)
    }

    pub fn close(&mut self) {
        self.closing.get_or_insert_with(Instant::now);
    }

    pub fn closed(&self) -> bool {
        self.closing
            .map(|t| t.elapsed().as_secs_f32() > 0.2)
            .unwrap_or(false)
    }

    pub fn animating(&self) -> bool {
        self.closing.is_some() || self.opened.elapsed().as_secs_f32() < 0.3
    }

    pub fn motion(&mut self, p: Point<f64, Logical>) {
        self.hover = self
            .cells
            .iter()
            .find(|(_, r)| contains(*r, p))
            .map(|(i, _)| *i);
    }

    pub fn scroll(&mut self, down: bool) {
        let n = self.pages();
        self.page = if down {
            (self.page + 1).min(n - 1)
        } else {
            self.page.saturating_sub(1)
        };
    }

    /// Returns the desktop id to launch.
    pub fn click(&mut self, p: Point<f64, Logical>) -> Option<String> {
        if let Some(i) = self.dots.iter().position(|d| contains(*d, p)) {
            self.page = i;
            return None;
        }
        let hit = self
            .cells
            .iter()
            .find(|(_, r)| contains(*r, p))
            .map(|(i, _)| self.apps[*i].clone());
        self.close();
        hit
    }

    pub fn key(&mut self, sym: Keysym, text: Option<String>, res: &Resources) -> Option<String> {
        match sym.raw() {
            ks::KEY_Escape => {
                if self.query.is_empty() {
                    self.close();
                } else {
                    self.query.clear();
                    self.filter(res);
                }
            }
            ks::KEY_Return | ks::KEY_KP_Enter => {
                let first = self.apps.get(self.page * COLS * ROWS).cloned();
                self.close();
                return first;
            }
            ks::KEY_Right | ks::KEY_Page_Down => self.scroll(true),
            ks::KEY_Left | ks::KEY_Page_Up => self.scroll(false),
            ks::KEY_BackSpace => {
                self.query.pop();
                self.filter(res);
            }
            _ => {
                if let Some(t) =
                    text.filter(|t| !t.is_empty() && t.chars().all(|c| !c.is_control()))
                {
                    self.query.push_str(&t);
                    self.filter(res);
                }
            }
        }
        None
    }

    pub fn render(
        &mut self,
        r: &mut GlesRenderer,
        res: &Resources,
        theme: Theme,
        size: (i32, i32),
        glass: &GlassCtx,
        out: &mut Vec<WayhoeElement>,
    ) {
        let (w, h) = size;
        let t = match self.closing {
            Some(c) => 1.0 - super::ease_out(c.elapsed().as_secs_f32() / 0.2),
            None => super::ease_out(self.opened.elapsed().as_secs_f32() / 0.25),
        };
        let cell_w = (w as f32 * 0.78 / COLS as f32).min(170.0);
        let cell_h = ICON + 44.0;
        let grid_w = cell_w * COLS as f32;
        let x0 = (w as f32 - grid_w) / 2.0;
        let y0 = 150.0;
        let per = COLS * ROWS;
        let page = self.page.min(self.pages() - 1);
        // draw this page's icons on all cores before the first frame needs them
        let visible: Vec<String> = self.apps.iter().skip(page * per).take(per).cloned().collect();
        res.prewarm(&visible, ICON as u32);
        self.cells = self
            .apps
            .iter()
            .enumerate()
            .skip(page * per)
            .take(per)
            .map(|(i, _)| {
                let k = i - page * per;
                let (c, rw) = (k % COLS, k / COLS);
                (
                    i,
                    Rectangle::new(
                        (
                            (x0 + c as f32 * cell_w) as i32,
                            (y0 + rw as f32 * cell_h) as i32,
                        )
                            .into(),
                        (cell_w as i32, cell_h as i32).into(),
                    ),
                )
            })
            .collect();
        let pages = self.pages();
        let dots_y = (y0 + ROWS as f32 * cell_h + 30.0) as i32;
        self.dots = (0..pages)
            .map(|i| {
                Rectangle::new(
                    (w / 2 - pages as i32 * 10 + i as i32 * 20, dots_y).into(),
                    (20, 20).into(),
                )
            })
            .collect();
        // zoom-in: the grid grows from 1.08 to 1.0
        let full = Rectangle::new((0, 0).into(), (w, h).into());
        let cells = self.cells.clone();
        let apps = &self.apps;
        let (hover, query) = (self.hover, self.query.clone());
        let blink = (self.opened.elapsed().as_millis() / 530).is_multiple_of(2);
        self.layer.update(
            hash_of((theme.dark, &query, page, hover, apps.len(), blink, w)),
            full,
            |p| {
                let f = &res.fonts;
                // search field
                let (sw, sx, sy) = (260.0, (w as f32 - 260.0) / 2.0, 60.0);
                fill_rrect(p, sx, sy, sw, 32.0, 16.0, Rgba::hex(0xffffff, 0.22));
                let mut pb = PathBuilder::new();
                pb.push_circle(sx + 18.0, sy + 15.0, 5.5);
                pb.move_to(sx + 22.0, sy + 19.0);
                pb.line_to(sx + 26.0, sy + 23.0);
                if let Some(path) = pb.finish() {
                    stroke_path(p, &path, 1.6, Rgba::hex(0xffffff, 0.75));
                }
                let tx = f.draw(
                    p,
                    if query.is_empty() { "Search" } else { &query },
                    sx + 34.0,
                    sy + 21.0,
                    14.0,
                    Weight::Regular,
                    Rgba::hex(0xffffff, if query.is_empty() { 0.6 } else { 1.0 }),
                );
                if blink && !query.is_empty() {
                    fill_rrect(
                        p,
                        sx + 35.0 + tx,
                        sy + 8.0,
                        1.5,
                        17.0,
                        0.75,
                        Rgba::hex(0xffffff, 0.9),
                    );
                }
                for (i, rc) in &cells {
                    let (x, y) = (rc.loc.x as f32, rc.loc.y as f32);
                    if hover == Some(*i) {
                        fill_rrect(
                            p,
                            x + 8.0,
                            y - 6.0,
                            rc.size.w as f32 - 16.0,
                            rc.size.h as f32 + 4.0,
                            18.0,
                            Rgba::hex(0xffffff, 0.14),
                        );
                    }
                    let id = &apps[*i];
                    if let Some(icon) = res.icon(id, ICON as u32) {
                        blit(
                            p,
                            &icon,
                            x + (rc.size.w as f32 - ICON) / 2.0,
                            y,
                            ICON,
                            ICON,
                            1.0,
                        );
                    }
                    let name = f.ellipsize(
                        &res.app_name(id),
                        12.0,
                        Weight::Medium,
                        rc.size.w as f32 - 12.0,
                    );
                    let nw = f.width(&name, 12.0, Weight::Medium);
                    f.draw(
                        p,
                        &name,
                        x + (rc.size.w as f32 - nw) / 2.0 + 0.5,
                        y + ICON + 21.0,
                        12.0,
                        Weight::Medium,
                        Rgba::hex(0x000000, 0.35),
                    );
                    f.draw(
                        p,
                        &name,
                        x + (rc.size.w as f32 - nw) / 2.0,
                        y + ICON + 20.0,
                        12.0,
                        Weight::Medium,
                        Rgba::hex(0xffffff, 0.98),
                    );
                }
                if pages > 1 {
                    for i in 0..pages {
                        let cx = w as f32 / 2.0 - pages as f32 * 10.0 + i as f32 * 20.0 + 10.0;
                        fill_circle(
                            p,
                            cx,
                            dots_y as f32 + 10.0,
                            3.6,
                            Rgba::hex(0xffffff, if i == page { 0.95 } else { 0.4 }),
                        );
                    }
                }
            },
        );
        if let Some(e) = self.layer.element(r, t) {
            out.push(e);
        }
        let mut style = theme.glass(0.0);
        style.tint = if theme.dark {
            [0.05, 0.05, 0.08, 0.45]
        } else {
            [0.15, 0.18, 0.25, 0.25]
        };
        style.rim = 0.0;
        style.refract = 0.0;
        style.alpha = t;
        out.push(glass.panel(full, &style));
    }
}
