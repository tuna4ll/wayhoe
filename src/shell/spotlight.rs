//! Super+Space Spotlight-style app launcher.
use super::{
    draw::{blit, fill_rrect, stroke_path, tiny_skia::PathBuilder, Weight},
    hash_of, GlassCtx, Layer, Resources, Theme,
};
use crate::render::WayhoeElement;
use smithay::{backend::renderer::gles::GlesRenderer, utils::Rectangle};

const WIDTH: i32 = 640;
const BAR_H: i32 = 54;
const ROW_H: i32 = 40;
const MAX_ROWS: usize = 11;
const MAX_APPS: usize = 5;
/// result ids starting with this are files
pub const FILE: &str = "file:";

pub struct Spotlight {
    pub query: String,
    pub selected: usize,
    pub results: Vec<String>,
    layer: Layer,
    pub rect: Rectangle<i32, smithay::utils::Logical>,
    opened: std::time::Instant,
    pub answer: Option<String>,
    apps: Vec<String>,
    files: Vec<std::path::PathBuf>,
    file_search: super::filesearch::Pending,
}

pub const CLAUDE: &str = "__ask_claude__";

/// Fuzzy-ish score: prefix > word prefix > substring > subsequence.
fn score(name: &str, q: &str) -> Option<i32> {
    let n = name.to_lowercase();
    let q = q.to_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    if n.starts_with(&q) {
        return Some(1000 - n.len() as i32);
    }
    if n.split(|c: char| !c.is_alphanumeric())
        .any(|w| w.starts_with(&q))
    {
        return Some(800 - n.len() as i32);
    }
    if n.contains(&q) {
        return Some(600 - n.len() as i32);
    }
    let mut it = n.chars();
    q.chars()
        .all(|c| it.any(|x| x == c))
        .then(|| 200 - n.len() as i32)
}

impl Spotlight {
    pub fn new() -> Self {
        Spotlight {
            query: String::new(),
            selected: 0,
            results: vec![],
            layer: Layer::default(),
            answer: None,
            rect: Rectangle::default(),
            opened: std::time::Instant::now(),
            apps: vec![],
            files: vec![],
            file_search: Default::default(),
        }
    }

    /// apps, then files, then the Ask Claude row
    fn rebuild(&mut self) {
        self.results = if self.query.is_empty() {
            vec![]
        } else {
            self.apps
                .iter()
                .cloned()
                .chain(self.files.iter().map(|p| format!("{FILE}{}", p.display())))
                .take(MAX_ROWS - 1)
                .chain(std::iter::once(CLAUDE.to_string()))
                .collect()
        };
        self.selected = self.selected.min(self.results.len().saturating_sub(1));
    }

    /// Picks up file results that arrived for the current query.
    pub fn poll_files(&mut self) {
        if let Some(f) = self.file_search.take_for(&self.query) {
            self.files = f;
            self.rebuild();
        }
    }

    pub fn update(&mut self, res: &Resources) {
        let mut v: Vec<(i32, &str, &str)> = res
            .apps
            .values()
            .filter_map(|a| {
                Some((
                    score(&a.name, &self.query)
                        .or_else(|| score(&a.id, &self.query).map(|s| s - 300))?,
                    a.name.as_str(),
                    a.id.as_str(),
                ))
            })
            .collect();
        v.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
        self.apps = v.into_iter().take(MAX_APPS).map(|x| x.2.to_string()).collect();
        // files arrive from a background search
        self.files.clear();
        if self.query.trim().chars().count() >= 2 {
            self.file_search.start(self.query.clone());
        }
        self.answer = None;
        self.rebuild();
    }

    /// None = not asked, Some("") = waiting, Some(text) = answer.
    pub fn answer_text(&self) -> Option<&str> {
        self.answer.as_deref()
    }

    pub fn current(&self) -> Option<&String> {
        self.results.get(self.selected)
    }

    pub fn render(
        &mut self,
        r: &mut GlesRenderer,
        res: &Resources,
        theme: Theme,
        out_size: (i32, i32),
        glass: &GlassCtx,
        out: &mut Vec<WayhoeElement>,
    ) {
        self.poll_files();
        let rows = self.results.len() as i32;
        let answer_lines: Vec<String> = match &self.answer {
            Some(a) if a.is_empty() => vec!["Thinking…".into()],
            Some(a) => a.lines().flat_map(|l| super::draw::wrap(&res.fonts, l, 14.0, Weight::Regular, (WIDTH - 40) as f32, 20)).take(16).collect(),
            None => vec![],
        };
        let answer_h = if answer_lines.is_empty() { 0 } else { answer_lines.len() as i32 * 20 + 24 };
        let h = BAR_H + if rows > 0 { rows * ROW_H + 12 } else { 0 } + answer_h;
        let rect = Rectangle::new(
            ((out_size.0 - WIDTH) / 2, out_size.1 / 4).into(),
            (WIDTH, h).into(),
        );
        self.rect = rect;
        let (q, results, sel) = (self.query.clone(), self.results.clone(), self.selected);
        let blink = (self.opened.elapsed().as_millis() / 530).is_multiple_of(2);
        self.layer
            .update(hash_of((theme.dark, &q, &results, sel, blink, &answer_lines)), rect, |p| {
                let f = &res.fonts;
                // magnifier
                let mut pb = PathBuilder::new();
                pb.push_circle(26.0, 25.0, 8.0);
                pb.move_to(31.8, 30.8);
                pb.line_to(37.0, 36.0);
                if let Some(path) = pb.finish() {
                    stroke_path(p, &path, 2.2, theme.secondary());
                }
                let tx = 50.0;
                let w = if q.is_empty() {
                    f.draw(
                        p,
                        "Spotlight Search",
                        tx,
                        34.0,
                        22.0,
                        Weight::Regular,
                        theme.secondary().alpha(0.7),
                    );
                    0.0
                } else {
                    f.draw(p, &q, tx, 34.0, 22.0, Weight::Regular, theme.label())
                };
                if blink {
                    fill_rrect(p, tx + w + 1.0, 14.0, 2.0, 26.0, 1.0, theme.accent());
                }
                for (i, id) in results.iter().enumerate() {
                    let y = (BAR_H + 4 + i as i32 * ROW_H) as f32;
                    if i == sel {
                        fill_rrect(
                            p,
                            8.0,
                            y,
                            WIDTH as f32 - 16.0,
                            ROW_H as f32,
                            10.0,
                            theme.accent(),
                        );
                    }
                    let c = if i == sel {
                        super::draw::Rgba::hex(0xffffff, 1.0)
                    } else {
                        theme.label()
                    };
                    if id == CLAUDE {
                        // sparkle mark
                        let (cx, cy) = (34.0, y + 20.0);
                        let col = super::draw::Rgba::hex(0xd97757, 1.0);
                        for k in 0..4 {
                            let a = k as f32 * std::f32::consts::FRAC_PI_4;
                            super::draw::line(p, cx - 9.0 * a.cos(), cy - 9.0 * a.sin(), cx + 9.0 * a.cos(), cy + 9.0 * a.sin(), 2.4, col);
                        }
                        let label = format!("Ask Claude “{}”", f.ellipsize(&q, 15.0, Weight::Regular, (WIDTH - 200) as f32));
                        f.draw(p, &label, 60.0, y + 26.0, 15.0, Weight::Regular, c);
                        continue;
                    }
                    if let Some(path) = id.strip_prefix(FILE) {
                        let path = std::path::Path::new(path);
                        let names = super::apps::file_icon_names(path);
                        if let Some(pix) = res.icons.load(&names, 64) {
                            blit(p, &pix, 18.0, y + 4.0, 32.0, 32.0, 1.0);
                        }
                        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        let nw = f.draw(p, &f.ellipsize(&name, 15.0, Weight::Regular, 300.0), 60.0, y + 26.0, 15.0, Weight::Regular, c);
                        // where it lives, home shortened to ~
                        let home = std::env::var("HOME").unwrap_or_default();
                        let dir = path.parent().map(|d| d.display().to_string()).unwrap_or_default();
                        let dir = dir.strip_prefix(&home).map(|r| format!("~{r}")).unwrap_or(dir);
                        let sub = if i == sel { super::draw::Rgba::hex(0xffffff, 0.75) } else { theme.secondary() };
                        let room = WIDTH as f32 - 60.0 - nw - 40.0;
                        if room > 40.0 {
                            f.draw(p, &f.ellipsize(&dir, 12.0, Weight::Regular, room), 60.0 + nw + 12.0, y + 25.0, 12.0, Weight::Regular, sub);
                        }
                        continue;
                    }
                    if let Some(pix) = res.icon(id, 64) {
                        blit(p, &pix, 18.0, y + 4.0, 32.0, 32.0, 1.0);
                    }
                    f.draw(
                        p,
                        &res.app_name(id),
                        60.0,
                        y + 26.0,
                        15.0,
                        Weight::Regular,
                        c,
                    );
                }
                let ay = (BAR_H + if results.is_empty() { 0 } else { results.len() as i32 * ROW_H + 12 }) as f32;
                for (k, l) in answer_lines.iter().enumerate() {
                    f.draw(p, l, 20.0, ay + 20.0 + k as f32 * 20.0, 14.0, Weight::Regular, theme.label());
                }
            });
        if let Some(e) = self.layer.element(r, 1.0) {
            out.push(e);
        }
        out.push(glass.panel(rect, &theme.panel_glass(26.0)));
        out.push(glass.shadow(rect, 26.0, 1.0));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn scoring_order() {
        let s = |n| super::score(n, "fire").unwrap_or(i32::MIN);
        assert!(s("Firefox") > s("Wildfire"));
        assert!(s("Wildfire") > s("Fluffy Ice Run Engine"));
        assert!(super::score("Konsole", "fire").is_none());
    }
}
