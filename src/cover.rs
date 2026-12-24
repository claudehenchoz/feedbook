//! Cover design: five typographic layouts, chosen per publication.
//!
//! A cover is drawn from scratch on every rebuild (its headlines change each
//! time), so it has to be cheap: the canvas is one palette index per pixel,
//! filled with flat rectangles, one icon copy and cached glyph bitmaps.
//! Lengths are in layout units (the page is 632 × 840); `SCALE` maps them to
//! pixels.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use ab_glyph::{Font, FontRef, GlyphId, PxScale, point};
use chrono::{DateTime, Datelike, Timelike, Utc};
use crate::error::AppError;
use crate::model::CoverIcon;

/// Latin only, and only for large type.
static SERIF_DISPLAY: &[u8] = include_bytes!("../assets/cover-serif-display.ttf");
static SANS_DISPLAY: &[u8] = include_bytes!("../assets/cover-sans-display.ttf");
static SANS_TEXT: &[u8] = include_bytes!("../assets/cover-sans-text.ttf");

/// 1264 × 1680, the native size of current 7" Kobos.
const SCALE: f32 = 2.0;
const W: f32 = 632.0;
const H: f32 = 840.0;
const MARGIN: f32 = 48.0;
const CONTENT_W: f32 = W - 2.0 * MARGIN;
/// Baseline of the last line on the page ("+ 12 more").
const FOOT: f32 = H - MARGIN;
/// Headline lists end here, leaving room for the footer line.
const LIST_END: f32 = FOOT - 38.0;

type Rgb = [u8; 3];

/// A printing ink on its ground: a run of `LEVELS` palette entries from ground
/// to full ink. 16 levels are what e-ink panels show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ink {
    Black,
    Muted,
    Accent,
    /// White on an accent-coloured ground.
    Reversed,
}

const LEVELS: u8 = 16;
const INKS: u8 = 4;
/// Palette entries from here on belong to the icon.
const ICON_COLORS: u8 = INKS * LEVELS;

impl Ink {
    fn index(self, level: u8) -> u8 {
        self as u8 * LEVELS + level
    }

    fn solid(self) -> u8 {
        self.index(LEVELS - 1)
    }

    /// (ground, full ink)
    fn colors(self, accent: Rgb) -> (Rgb, Rgb) {
        match self {
            Ink::Black => (WHITE, [17, 17, 17]),
            Ink::Muted => (WHITE, [92, 92, 92]),
            Ink::Accent => (WHITE, accent),
            Ink::Reversed => (accent, WHITE),
        }
    }
}

const WHITE: Rgb = [255, 255, 255];

/// Accents for publications whose icon has no colour of its own.
const PALETTE: [Rgb; 8] = [
    [158, 42, 43],  // brick
    [29, 78, 116],  // harbour
    [38, 92, 66],   // pine
    [122, 62, 18],  // tobacco
    [84, 52, 120],  // plum
    [20, 92, 100],  // teal
    [134, 36, 84],  // mulberry
    [54, 64, 88],   // slate
];

/// Everything printed on a cover.
pub struct CoverContent<'a> {
    /// Decides the design; must stay the same between issues (the feed URL).
    pub identity: &'a str,
    pub name:     &'a str,
    /// Printed instead of `name` if the fonts lack its script.
    pub fallback_name: &'a str,
    pub date:     Option<DateTime<Utc>>,
    /// Article titles in reading order.
    pub titles:   &'a [&'a str],
    pub icon:     Option<&'a CoverIcon>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Design {
    Swiss,
    Block,
    Lead,
    Column,
    Poster,
}

const DESIGNS: [Design; 5] = [Design::Swiss, Design::Block, Design::Lead, Design::Column, Design::Poster];

/// Renders a cover as PNG.
pub fn render_cover(content: &CoverContent<'_>) -> Result<Vec<u8>, AppError> {
    let seed = stable_hash(content.identity);
    render_design(content, DESIGNS[(seed % 5) as usize], seed / 5)
}

fn render_design(content: &CoverContent<'_>, design: Design, seed: u64) -> Result<Vec<u8>, AppError> {
    let sans = Face::load(SANS_DISPLAY)?;
    let text = Face::load(SANS_TEXT)?;
    let serif = Face::load(SERIF_DISPLAY)?;

    let name = [content.name, content.fallback_name].iter()
        .find_map(|n| sans.printable(n))
        .unwrap_or_default();
    let serif_name = matches!(design, Design::Column | Design::Poster) && serif.covers(&name);
    let titles: Vec<String> = content.titles.iter()
        .filter_map(|t| text.printable(t))
        .map(|t| without_site_suffix(&t, &name).to_string())
        .collect();
    let icon = content.icon.filter(|i| i.side > 0);
    let accent = icon.and_then(icon_accent).unwrap_or(PALETTE[(seed % 8) as usize]);

    let mut page = Page {
        canvas: Canvas::new((W * SCALE) as usize, (H * SCALE) as usize, legible_on_white(accent)),
        title_tracking: if serif_name { 0.0 } else { -0.03 },
        name_face: if serif_name { serif.clone() } else { sans.clone() },
        sans, serif, text, name, titles, icon,
        total: content.titles.len(),
        date: content.date,
    };
    match design {
        Design::Swiss => page.swiss(),
        Design::Block => page.block(),
        Design::Lead => page.lead(),
        Design::Column => page.column(),
        Design::Poster => page.poster(),
    }
    page.canvas.encode_png()
}

/// FNV-1a with a final mix. Hand-written because it must never change: a
/// different value gives every publication a different look.
fn stable_hash(s: &str) -> u64 {
    let mut h = s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^ (h >> 33)
}

// ── Layouts ──────────────────────────────────────────────────────────────────

struct Page<'a> {
    canvas:  Canvas,
    sans:    Face,
    serif:   Face,
    text:    Face,
    /// What the name is set in: `sans` or `serif`.
    name_face: Face,
    name:    String,
    titles:  Vec<String>,
    /// Article count, including titles the fonts can't print.
    total:   usize,
    icon:    Option<&'a CoverIcon>,
    date:    Option<DateTime<Utc>>,
    title_tracking: f32,
}

impl Page<'_> {
    /// International style: big flush-left name, accent bar, numbered list.
    fn swiss(&mut self) {
        let (day, time) = self.dateline();
        let side = self.icon_side().unwrap_or(0.0);
        self.icon(W - MARGIN - side, MARGIN, false);
        self.label(&day, MARGIN, MARGIN + 11.0, CONTENT_W, Align::Left, Ink::Black);
        self.label(&time, MARGIN, MARGIN + 29.0, CONTENT_W, Align::Left, Ink::Muted);
        let mut y = MARGIN + 72.0 + 32.0;
        y = self.masthead(MARGIN - 3.0, y, CONTENT_W + 3.0, &[(104.0, 80.0, 2), (80.0, 40.0, 3)], Align::Left, Ink::Black) + 32.0;
        self.rule(MARGIN, y, 88.0, 10.0, Ink::Accent);
        self.headlines(0, &List { top: y + 42.0, numbers: true, ..List::DEFAULT });
    }

    /// Solid colour panel with the name reversed out of it.
    fn block(&mut self) {
        let (size, lines) = self.fit_masthead(CONTENT_W, &[(96.0, 76.0, 2), (76.0, 40.0, 3)]);
        let name_h = self.masthead_height(size, lines.len());
        let below = 40.0 + descent(&lines) * size * 0.6;
        let panel_h = (MARGIN + 72.0 + 56.0 + name_h + below).max(300.0);
        self.canvas.fill(0.0, 0.0, W, panel_h, Ink::Accent);
        self.icon(MARGIN, MARGIN, true);
        let (day, time) = self.dateline();
        self.label(&day, MARGIN, MARGIN + 11.0, CONTENT_W, Align::Right, Ink::Reversed);
        self.label(&time, MARGIN, MARGIN + 29.0, CONTENT_W, Align::Right, Ink::Reversed);
        self.draw_masthead(&lines, size, MARGIN - 2.0, panel_h - below - name_h, CONTENT_W, Align::Left, Ink::Reversed);
        self.headlines(0, &List { top: panel_h + 36.0, ..List::DEFAULT });
    }

    /// Magazine: the first headline is the cover, the others support it.
    fn lead(&mut self) {
        let side = self.icon_side().map_or(0.0, |s| s + 18.0);
        self.icon(MARGIN, MARGIN, false);
        let (day, time) = self.dateline();
        let (x, w) = (MARGIN + side, CONTENT_W - side);
        let (size, lines) = self.fit_masthead(w, &[(32.0, 22.0, 1)]);
        let name_h = self.masthead_height(size, 1);
        let block_h = name_h + 26.0;
        let row_h = (side - 18.0).max(block_h);
        let top = MARGIN + (row_h - block_h) / 2.0;
        self.draw_masthead(&lines, size, x, top, w, Align::Left, Ink::Black);
        self.label(&day, x, top + block_h, w, Align::Left, Ink::Muted);
        self.label(&time, x, top + block_h, w, Align::Right, Ink::Muted);

        let mut y = MARGIN + row_h + 56.0;
        let Some(lead) = self.titles.first() else { return };
        let rest = self.titles.len() > 1;
        let (face, tracking, leading) = if self.serif.covers(lead) {
            (&self.serif, 0.0, 1.0)
        } else {
            (&self.sans, -0.03, 1.08)
        };
        let para = Para::new(face, lead, tracking);
        let max_h = if rest { 290.0 } else { 600.0 };
        let (size, lines) = para.fit_evenly(CONTENT_W, max_h, leading, (92.0, 40.0));
        let cap = face.cap_height * size;
        for (i, line) in lines.iter().enumerate() {
            let baseline = y + cap + i as f32 * size * leading;
            self.canvas.text(face, line, MARGIN - 2.0, baseline, size, tracking, Ink::Black);
        }
        y += cap + (lines.len() - 1) as f32 * size * leading + 48.0;
        if rest {
            self.rule(MARGIN, y, 48.0, 4.0, Ink::Accent);
            self.headlines(1, &List { top: y + 36.0, sizes: &[28.0, 26.0, 24.0, 22.0, 20.0], max_lines: 2, ..List::DEFAULT });
        }
    }

    /// Two columns under a large name: the day on the left, headlines on the
    /// right, white space in between.
    fn column(&mut self) {
        const SIDE_W: f32 = 152.0;
        let y = self.masthead(MARGIN - 3.0, MARGIN, CONTENT_W + 3.0, &[(150.0, 84.0, 2), (84.0, 44.0, 3)], Align::Left, Ink::Black) + 64.0;
        if let Some(date) = self.date {
            let size = 84.0;
            let baseline = y + self.serif.cap_height * size;
            self.canvas.text(&self.serif, &date.day().to_string(), MARGIN - 2.0, baseline, size, 0.0, Ink::Accent);
            self.label(&date.format("%B").to_string(), MARGIN, baseline + 30.0, SIDE_W, Align::Left, Ink::Black);
            self.label(&date.year().to_string(), MARGIN, baseline + 51.0, SIDE_W, Align::Left, Ink::Black);
            self.label(&self.dateline().1, MARGIN, baseline + 72.0, SIDE_W, Align::Left, Ink::Muted);
        }
        if let Some(side) = self.icon_side() {
            self.icon(MARGIN, FOOT - side, false);
        }
        self.headlines(0, &List {
            x: MARGIN + SIDE_W, w: CONTENT_W - SIDE_W, top: y,
            sizes: &[36.0, 32.0, 29.0, 26.0, 24.0, 22.0], ..List::DEFAULT
        });
    }

    /// The name as a picture: as wide as the page, at its foot, in colour.
    fn poster(&mut self) {
        let (day, time) = self.dateline();
        self.icon(MARGIN, MARGIN, false);
        self.label(&day, MARGIN, MARGIN + 11.0, CONTENT_W, Align::Right, Ink::Black);
        self.label(&time, MARGIN, MARGIN + 33.0, CONTENT_W, Align::Right, Ink::Muted);

        // One line across the full measure if that is large enough.
        let (size, lines) = self.fit_masthead(CONTENT_W, &[(230.0, 80.0, 1), (140.0, 84.0, 2), (84.0, 44.0, 3)]);
        let name_h = self.masthead_height(size, lines.len());
        let top = FOOT - descent(&lines) * size - name_h;
        self.draw_masthead(&lines, size, MARGIN - 3.0, top, CONTENT_W, Align::Left, Ink::Accent);

        let foot = top - 56.0;
        self.headlines(0, &List { top: MARGIN + 72.0 + 48.0, bottom: foot - 38.0, foot, ..List::DEFAULT });
    }

    // ── Parts ────────────────────────────────────────────────────────────────

    /// Sets the headlines from `first` on: the largest size at which the
    /// wanted number fits, then the leftover space shared between them.
    fn headlines(&mut self, first: usize, list: &List) {
        let indent = if list.numbers { 52.0 } else { 0.0 };
        let (x, w) = (list.x + indent, list.w - indent);
        let height = list.bottom - list.top;
        let cap = self.text.cap_height;
        // More than ten never fit, so don't measure them.
        let paras: Vec<Para> = self.titles[first..].iter().take(10).map(|t| Para::new(&self.text, t, 0.0)).collect();
        if paras.is_empty() {
            return;
        }
        let wanted = paras.len().min(6);
        // With few headlines there is room to print long ones in full.
        let max_lines = if paras.len() <= 3 { list.max_lines + 2 } else { list.max_lines };

        let mut best: Option<(f32, f32, Vec<Vec<String>>)> = None;
        for &size in list.sizes {
            let (leading, gap) = list.spacing(size);
            let mut used = 0.0;
            let mut items = Vec::new();
            for para in &paras {
                let lines = para.wrap(w / size, max_lines);
                let h = cap * size + (lines.len() - 1) as f32 * leading;
                let with_gap = if items.is_empty() { h } else { h + gap };
                if used + with_gap > height {
                    break;
                }
                used += with_gap;
                items.push(lines);
            }
            let enough = items.len() >= wanted;
            if best.as_ref().is_none_or(|(_, _, b)| items.len() > b.len()) {
                best = Some((size, used, items));
            }
            if enough {
                break;
            }
        }
        let Some((size, used, items)) = best else { return };
        let (leading, gap) = list.spacing(size);
        let slack = if items.len() > 1 { (height - used) / (items.len() - 1) as f32 } else { 0.0 };
        let extra = slack.clamp(0.0, gap * 0.6).floor();
        let gap = gap + extra;

        let mut y = list.top + cap * size;
        for (i, lines) in items.iter().enumerate() {
            if list.numbers {
                self.canvas.text(&self.sans, &(first + i + 1).to_string(), list.x, y, size, 0.0, Ink::Accent);
            }
            for line in lines {
                self.canvas.text(&self.text, line, x, y, size, 0.0, Ink::Black);
                y += leading;
            }
            y += gap + cap * size - leading;
        }

        let more = self.total.saturating_sub(first + items.len());
        if more > 0 {
            self.label(&format!("+ {more} more"), x, list.foot, w, Align::Left, Ink::Accent);
        }
    }

    /// Draws the name with its cap line at `top`; returns the bottom
    /// edge of the letters, descenders included.
    #[allow(clippy::too_many_arguments)]
    fn masthead(&mut self, x: f32, top: f32, w: f32, options: &[(f32, f32, usize)], align: Align, ink: Ink) -> f32 {
        let (size, lines) = self.fit_masthead(w, options);
        self.draw_masthead(&lines, size, x, top, w, align, ink);
        top + self.masthead_height(size, lines.len()) + descent(&lines) * size
    }

    /// The name in the largest size that fits, trying each (largest size,
    /// smallest size, lines) in turn. Words are never broken to gain size; a
    /// name that fits nowhere is cut at the last option's smallest size.
    fn fit_masthead(&self, w: f32, options: &[(f32, f32, usize)]) -> (f32, Vec<String>) {
        let para = Para::new(&self.name_face, &self.name, self.title_tracking);
        let (size, max_lines) = options.iter()
            .find_map(|&(max, min, lines)| {
                steps(max, min, 2.0).find(|s| para.fits(w / s, lines)).map(|size| (size, lines))
            })
            .or_else(|| options.last().map(|&(_, min, lines)| (min, lines)))
            .unwrap_or((44.0, 1));
        (size, para.wrap(w / size, max_lines))
    }

    fn masthead_height(&self, size: f32, lines: usize) -> f32 {
        size * (self.name_face.cap_height + lines.saturating_sub(1) as f32)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_masthead(&mut self, lines: &[String], size: f32, x: f32, top: f32, w: f32, align: Align, ink: Ink) {
        for (i, line) in lines.iter().enumerate() {
            let line_x = align.x(x, w, self.name_face.width(line, self.title_tracking) * size);
            let baseline = top + self.masthead_height(size, i + 1);
            self.canvas.text(&self.name_face, line, line_x, baseline, size, self.title_tracking, ink);
        }
    }

    /// Small type for dates and counts.
    fn label(&mut self, text: &str, x: f32, baseline: f32, w: f32, align: Align, ink: Ink) {
        const SIZE: f32 = 17.0;
        let x = align.x(x, w, self.text.width(text, 0.01) * SIZE);
        self.canvas.text(&self.text, text, x, baseline, SIZE, 0.01, ink);
    }

    fn rule(&mut self, x: f32, y: f32, w: f32, h: f32, ink: Ink) {
        self.canvas.fill(x, y, w, h, ink);
    }

    fn icon_side(&self) -> Option<f32> {
        self.icon.map(|i| i.side as f32 / SCALE)
    }

    /// Draws the icon. On the accent panel it sits on a white tile; an icon
    /// that would vanish on white paper gets an accent tile instead.
    fn icon(&mut self, x: f32, y: f32, on_panel: bool) {
        let Some(icon) = self.icon else { return };
        let side = icon.side as f32 / SCALE;
        let light = is_light(icon);
        if on_panel && !light {
            self.canvas.rounded(x, y, side + 16.0, 14.0, Ink::Reversed);
            self.canvas.icon(icon, x + 8.0, y + 8.0);
        } else {
            if light && !on_panel {
                self.canvas.rounded(x, y, side, 14.0, Ink::Accent);
            }
            self.canvas.icon(icon, x, y);
        }
    }

    /// ("Thursday, 24 December 2026", "08:30"), empty when the feed has no date.
    fn dateline(&self) -> (String, String) {
        self.date.map_or_else(Default::default, |d| (
            format!("{}, {} {} {}", d.format("%A"), d.day(), d.format("%B"), d.year()),
            format!("{:02}:{:02}", d.hour(), d.minute()),
        ))
    }
}

/// Depth below the baseline (in em) of the last line of a masthead.
fn descent(lines: &[String]) -> f32 {
    let deep = lines.last().is_some_and(|l| l.contains(['g', 'j', 'p', 'q', 'y', 'Q', ',', 'р', 'у', 'ф', 'щ', 'ц']));
    if deep { 0.21 } else { 0.0 }
}

#[derive(Clone, Copy)]
enum Align {
    Left,
    Right,
}

impl Align {
    fn x(self, x: f32, w: f32, text_w: f32) -> f32 {
        match self {
            Align::Left => x,
            Align::Right => x + w - text_w,
        }
    }
}

/// Where and how a list of headlines is set.
struct List {
    x:         f32,
    w:         f32,
    top:       f32,
    bottom:    f32,
    foot:      f32,
    /// Candidate type sizes, largest first.
    sizes:     &'static [f32],
    max_lines: usize,
    numbers:   bool,
}

impl List {
    const DEFAULT: List = List {
        x: MARGIN, w: CONTENT_W, top: MARGIN, bottom: LIST_END, foot: FOOT,
        sizes: &[44.0, 38.0, 33.0, 30.0, 27.0, 25.0, 23.0, 21.0], max_lines: 3,
        numbers: false,
    };

    /// (line distance, space between headlines), on a 2-unit grid.
    fn spacing(&self, size: f32) -> (f32, f32) {
        let grid = |v: f32| (v / 2.0).round() * 2.0;
        (grid(size * 1.24), grid(size * 0.95))
    }
}

/// `max`, `max - step`, … down to `min`.
fn steps(max: f32, min: f32, step: f32) -> impl Iterator<Item = f32> {
    std::iter::successors(Some(max), move |s| Some(s - step)).take_while(move |s| *s >= min)
}

/// "Headline | The Site" → "Headline": the name is already on the cover.
fn without_site_suffix<'a>(title: &'a str, name: &str) -> &'a str {
    for separator in [" | ", " - ", " – ", " — ", " · "] {
        if let Some((head, tail)) = title.rsplit_once(separator)
            && !head.trim().is_empty()
            && tail.trim().to_lowercase() == name.to_lowercase()
        {
            return head.trim_end();
        }
    }
    title
}

// ── Colour ───────────────────────────────────────────────────────────────────

/// The icon's dominant hue, or `None` if it is essentially grey.
fn icon_accent(icon: &CoverIcon) -> Option<Rgb> {
    // Per hue bin: total weight, then weighted r, g, b.
    let mut bins = [[0u64; 4]; 12];
    let mut opaque = 0u64;
    for p in icon.rgba.as_chunks::<4>().0.iter().filter(|p| p[3] > 128) {
        opaque += 1;
        let (r, g, b) = (i32::from(p[0]), i32::from(p[1]), i32::from(p[2]));
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        let chroma = max - min;
        if chroma < 48 {
            continue;
        }
        // Hue in 0..360, offset by half a bin so pure red isn't split.
        let hue = if max == r {
            60 * (g - b) / chroma
        } else if max == g {
            120 + 60 * (b - r) / chroma
        } else {
            240 + 60 * (r - g) / chroma
        };
        let bin = &mut bins[((hue + 375) % 360 / 30) as usize];
        let weight = chroma as u64;
        bin[0] += weight;
        for c in 0..3 {
            bin[c + 1] += u64::from(p[c]) * weight;
        }
    }
    let best = bins.iter().max_by_key(|b| b[0])?;
    // At least ~3 % of the icon in a strong colour.
    (best[0] > opaque * 5).then(|| [1, 2, 3].map(|c| (best[c] / best[0]) as u8))
}

/// Darkens `color` until text in it reads well on white (5.5:1), which also
/// makes it a dark grey on e-ink and lets white text stand on it.
fn legible_on_white(mut color: Rgb) -> Rgb {
    while contrast_with_white(color) < 5.5 {
        color = color.map(|c| (f32::from(c) * 0.94) as u8);
    }
    color
}

fn contrast_with_white(color: Rgb) -> f32 {
    let [r, g, b] = color.map(|c| {
        let c = f32::from(c) / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    });
    1.05 / (0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05)
}

/// Whether nothing in the icon would be visible on white paper.
fn is_light(icon: &CoverIcon) -> bool {
    let visible = icon.rgba.as_chunks::<4>().0.iter().filter(|p| {
        let darkness = 255 - (u32::from(p[0]) * 2 + u32::from(p[1]) * 5 + u32::from(p[2])) / 8;
        darkness * u32::from(p[3]) > 40 * 255
    }).count();
    visible * 50 < icon.rgba.len() / 4
}

// ── Type ─────────────────────────────────────────────────────────────────────

#[derive(Clone)]
struct Face {
    font:       FontRef<'static>,
    address:    *const u8,
    upem:       f32,
    /// Converts a type size (em) to ab_glyph's ascent-to-descent height.
    em_to_px:   f32,
    /// Height of "H", in em.
    cap_height: f32,
}

impl Face {
    fn load(bytes: &'static [u8]) -> Result<Self, AppError> {
        let font = FontRef::try_from_slice(bytes).map_err(|e| AppError::Other(format!("Font load error: {e}")))?;
        let upem = font.units_per_em().unwrap_or(1000.0);
        let cap_height = font.outline(font.glyph_id('H')).map_or(0.7, |o| o.bounds.height().abs() / upem);
        Ok(Self { address: bytes.as_ptr(), upem, em_to_px: font.height_unscaled() / upem, cap_height, font })
    }

    /// Width in em, kerning included. `tracking` is added after every letter
    /// but the last.
    fn width(&self, text: &str, tracking: f32) -> f32 {
        let mut units = 0.0;
        let mut previous = None;
        let mut letters = 0;
        for c in text.chars() {
            let id = self.font.glyph_id(c);
            units += self.font.h_advance_unscaled(id);
            if let Some(p) = previous {
                units += self.font.kern_unscaled(p, id);
            }
            previous = Some(id);
            letters += 1;
        }
        units / self.upem + tracking * (letters as f32 - 1.0).max(0.0)
    }

    fn rasterize(&self, id: GlyphId, em: f32) -> GlyphBitmap {
        let glyph = id.with_scale_and_position(PxScale::from(em * self.em_to_px), point(0.0, 0.0));
        let Some(outline) = self.font.outline_glyph(glyph) else {
            return GlyphBitmap { left: 0, top: 0, w: 0, levels: Vec::new() };
        };
        let bounds = outline.px_bounds();
        let (w, h) = (bounds.width() as usize, bounds.height() as usize);
        let mut levels = vec![0; w * h];
        outline.draw(|x, y, coverage| {
            if let Some(level) = levels.get_mut(y as usize * w + x as usize) {
                *level = to_level(coverage);
            }
        });
        GlyphBitmap { left: bounds.min.x as i32, top: bounds.min.y as i32, w, levels }
    }

    /// Whether every character of an already `printable` text is in this font.
    fn covers(&self, text: &str) -> bool {
        text.chars().all(|c| self.font.glyph_id(c).0 != 0)
    }

    /// `text` with whitespace collapsed and undrawable symbols (emoji) removed,
    /// or `None` if letters are missing from the font or nothing is left.
    fn printable(&self, text: &str) -> Option<String> {
        let mut out = String::with_capacity(text.len());
        for word in text.split_whitespace() {
            let start = out.len();
            if start > 0 {
                out.push(' ');
            }
            let before = out.len();
            for c in word.chars() {
                // Look-alikes the fonts lack; dropping them would join words.
                let c = match c {
                    '\u{2010}' | '\u{2011}' => '-',
                    '\u{2012}' => '–',
                    '\u{2015}' => '—',
                    c => c,
                };
                if self.font.glyph_id(c).0 != 0 {
                    out.push(c);
                } else if c.is_alphanumeric() {
                    return None;
                }
            }
            if out.len() == before {
                out.truncate(start);
            }
        }
        out.contains(char::is_alphanumeric).then(|| curly_apostrophes(&out))
    }
}

/// "don't" → "don’t". Quotation marks are left alone: their shape depends on
/// the language.
fn curly_apostrophes(text: &str) -> String {
    let mut previous = ' ';
    let mut chars = text.chars().peekable();
    let mut out = String::with_capacity(text.len() + 4);
    while let Some(c) = chars.next() {
        let inside = previous.is_alphanumeric() && chars.peek().is_some_and(|n| n.is_alphanumeric());
        out.push(if c == '\'' && inside { '’' } else { c });
        previous = c;
    }
    out
}

/// Splits at spaces, keeping a free-standing dash with the word before it so
/// that no line starts with one.
fn break_opportunities(text: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut start = 0;
    for (i, _) in text.match_indices(' ') {
        let next = text[i + 1..].split(' ').next().unwrap_or_default();
        if !matches!(next, "-" | "–" | "—" | "|" | "·" | "/") {
            words.push(&text[start..i]);
            start = i + 1;
        }
    }
    words.push(&text[start..]);
    words
}

/// A text measured once, in em, so it can be wrapped at many sizes cheaply.
struct Para<'a> {
    face:     &'a Face,
    tracking: f32,
    words:    Vec<(&'a str, f32)>,
    space:    f32,
}

impl<'a> Para<'a> {
    fn new(face: &'a Face, text: &'a str, tracking: f32) -> Self {
        let words = break_opportunities(text).into_iter().map(|w| (w, face.width(w, tracking))).collect();
        Self { face, tracking, words, space: face.width(" ", 0.0) + 2.0 * tracking }
    }

    /// Greedy line breaks: the index after the last word of each line.
    fn breaks(&self, max_w: f32) -> Vec<usize> {
        let mut ends = Vec::new();
        let mut line_w = 0.0;
        for (i, (_, w)) in self.words.iter().enumerate() {
            if i > 0 && line_w + self.space + w > max_w {
                ends.push(i);
                line_w = *w;
            } else {
                line_w += w + if i > 0 { self.space } else { 0.0 };
            }
        }
        ends.push(self.words.len());
        ends
    }

    fn widest_word(&self) -> f32 {
        self.words.iter().map(|w| w.1).fold(0.0, f32::max)
    }

    /// Whether the text fits without cutting or breaking a word.
    fn fits(&self, max_w: f32, max_lines: usize) -> bool {
        self.widest_word() <= max_w && self.breaks(max_w).len() <= max_lines
    }

    /// Breaks into at most `max_lines` lines of similar length; text that
    /// doesn't fit ends in an ellipsis.
    fn wrap(&self, max_w: f32, max_lines: usize) -> Vec<String> {
        let max_lines = max_lines.max(1);
        let ends = self.breaks(max_w);
        if ends.len() > max_lines || self.widest_word() > max_w {
            return self.wrap_cut(max_w, max_lines);
        }
        let mut start = 0;
        self.balanced(max_w, ends.len()).into_iter().map(|end| {
            let line = self.words[start..end].iter().map(|w| w.0).collect::<Vec<_>>().join(" ");
            start = end;
            line
        }).collect()
    }

    /// The largest size at which the text fills `w` × `h` without leaving a
    /// short line; failing that, the largest that fits.
    fn fit_evenly(&self, w: f32, h: f32, leading: f32, (max, min): (f32, f32)) -> (f32, Vec<String>) {
        let mut first = None;
        for size in steps(max, min, 2.0) {
            let max_lines = (h / (size * leading)) as usize;
            if !self.fits(w / size, max_lines) {
                continue;
            }
            let lines = self.wrap(w / size, max_lines);
            let even = lines.iter().all(|l| self.face.width(l, self.tracking) * size >= w * 0.45);
            if even || lines.len() == 1 {
                return (size, lines);
            }
            first.get_or_insert((size, lines));
        }
        first.unwrap_or_else(|| (min, self.wrap(w / min, (h / (min * leading)) as usize)))
    }

    /// Breaks into exactly `lines` lines (known to be enough) so that the sum
    /// of squared leftover widths is smallest: no line ends up much shorter.
    fn balanced(&self, max_w: f32, lines: usize) -> Vec<usize> {
        let n = self.words.len();
        if lines <= 1 {
            return vec![n];
        }
        // best[l][end]: (cost, start of line l) with the first `end` words on lines 0..=l.
        let mut best = vec![vec![(f32::INFINITY, 0); n + 1]; lines];
        for l in 0..lines {
            for end in l + 1..=n {
                let mut w = -self.space;
                for start in (l..end).rev() {
                    w += self.space + self.words[start].1;
                    if w > max_w {
                        break;
                    }
                    let before = match l {
                        0 if start == 0 => 0.0,
                        0 => continue,
                        _ => best[l - 1][start].0,
                    };
                    let cost = before + (max_w - w) * (max_w - w);
                    if cost < best[l][end].0 {
                        best[l][end] = (cost, start);
                    }
                }
            }
        }
        let mut ends = vec![n; lines];
        for l in (1..lines).rev() {
            ends[l - 1] = best[l][ends[l]].1;
        }
        // Rounding at the very edge of the measure can leave no solution.
        if best[lines - 1][n].0.is_finite() { ends } else { self.breaks(max_w) }
    }

    /// The rare case: too long, or a single word wider than the measure.
    fn wrap_cut(&self, max_w: f32, max_lines: usize) -> Vec<String> {
        let width = |s: &str| self.face.width(s, self.tracking);
        let hyphen = width("-");
        let mut lines = vec![String::new()];
        let mut cut = false;
        'words: for (word, _) in &self.words {
            let line = lines.last_mut().expect("never empty");
            let candidate = if line.is_empty() { (*word).to_string() } else { format!("{line} {word}") };
            if width(&candidate) <= max_w {
                *line = candidate;
                continue;
            }
            if !line.is_empty() {
                if lines.len() == max_lines {
                    cut = true;
                    break;
                }
                lines.push(String::new());
            }
            for c in word.chars() {
                let on_last_line = lines.len() == max_lines;
                let line = lines.last_mut().expect("never empty");
                line.push(c);
                if width(line) + hyphen > max_w && line.chars().count() > 1 {
                    line.pop();
                    if on_last_line {
                        cut = true;
                        break 'words;
                    }
                    if line.ends_with(char::is_alphabetic) && c.is_alphabetic() {
                        line.push('-');
                    }
                    lines.push(c.to_string());
                }
            }
        }
        if cut && let Some(last) = lines.last_mut() {
            while width(&format!("{last}…")) > max_w && !last.is_empty() {
                match last.rfind(' ') {
                    Some(i) => last.truncate(i),
                    None => { last.pop(); }
                }
            }
            last.truncate(last.trim_end_matches(|c: char| !c.is_alphanumeric()).len());
            last.push('…');
        }
        lines
    }
}

// ── Pixels ───────────────────────────────────────────────────────────────────

/// One palette index per pixel. Ink always lies on its own ground, so drawing
/// is storing a level, never blending colours.
struct Canvas {
    w:       usize,
    h:       usize,
    px:      Vec<u8>,
    palette: Vec<Rgb>,
    glyphs:  HashMap<GlyphKey, GlyphBitmap>,
}

/// Face (by address), glyph, type size in 1/64 px. Letters are placed on
/// whole pixels, which can't be told from exact positions at 300 dpi.
type GlyphKey = (*const u8, u16, u32);

/// Coverage levels of a rasterized glyph, relative to pen and baseline.
struct GlyphBitmap {
    left:   i32,
    top:    i32,
    w:      usize,
    levels: Vec<u8>,
}

fn mix(from: u8, to: u8, amount: u32, whole: u32) -> u8 {
    ((u32::from(from) * (whole - amount) + u32::from(to) * amount + whole / 2) / whole) as u8
}

fn mix_rgb(from: Rgb, to: Rgb, amount: u32, whole: u32) -> Rgb {
    [0, 1, 2].map(|c| mix(from[c], to[c], amount, whole))
}

impl Canvas {
    fn new(w: usize, h: usize, accent: Rgb) -> Self {
        let palette = [Ink::Black, Ink::Muted, Ink::Accent, Ink::Reversed].into_iter()
            .flat_map(|ink| {
                let (ground, full) = ink.colors(accent);
                (0..LEVELS).map(move |l| mix_rgb(ground, full, l.into(), (LEVELS - 1).into()))
            })
            .collect();
        Self { w, h, px: vec![Ink::Black.index(0); w * h], palette, glyphs: HashMap::new() }
    }

    #[inline]
    fn dab(&mut self, x: i32, y: i32, ink: Ink, level: u8) {
        if x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.h {
            return;
        }
        lay(&mut self.px[y as usize * self.w + x as usize], ink, level);
    }

    /// Fills a rectangle snapped to whole pixels, so rules are always sharp.
    fn fill(&mut self, x: f32, y: f32, w: f32, h: f32, ink: Ink) {
        let px = |v: f32, max: usize| ((v * SCALE).round().max(0.0) as usize).min(max);
        let (x0, y0) = (px(x, self.w), px(y, self.h));
        let x1 = (x0 + ((w * SCALE).round() as usize).max(1)).min(self.w);
        let y1 = (y0 + ((h * SCALE).round() as usize).max(1)).min(self.h);
        for row in y0..y1 {
            self.px[row * self.w + x0..row * self.w + x1].fill(ink.solid());
        }
    }

    /// Fills a square with rounded corners.
    fn rounded(&mut self, x: f32, y: f32, side: f32, radius: f32, ink: Ink) {
        let (left, top) = ((x * SCALE).round() as i32, (y * SCALE).round() as i32);
        let (n, r) = ((side * SCALE).round() as i32, radius * SCALE);
        for py in 0..n {
            for px in 0..n {
                let dx = (r - (px.min(n - 1 - px) as f32 + 0.5)).max(0.0);
                let dy = (r - (py.min(n - 1 - py) as f32 + 0.5)).max(0.0);
                let coverage = if dx > 0.0 && dy > 0.0 { (r - dx.hypot(dy) + 0.5).clamp(0.0, 1.0) } else { 1.0 };
                self.dab(left + px, top + py, ink, to_level(coverage));
            }
        }
    }

    /// Copies the icon onto what is already there, giving its colours the free
    /// palette entries. Similar colours are merged only if there are too many.
    fn icon(&mut self, icon: &CoverIcon, x: f32, y: f32) {
        let (left, top) = ((x * SCALE).round() as usize, (y * SCALE).round() as usize);
        let side = icon.side as usize;
        if left + side > self.w || top + side > self.h {
            return;
        }
        let mut blended: Vec<(usize, Rgb)> = Vec::with_capacity(side * side);
        for (i, &[r, g, b, alpha]) in icon.rgba.as_chunks::<4>().0.iter().enumerate() {
            let at = (top + i / side) * self.w + left + i % side;
            match alpha {
                0 => {}
                255 => blended.push((at, [r, g, b])),
                _ => {
                    let ground = self.palette[usize::from(self.px[at])];
                    blended.push((at, mix_rgb(ground, [r, g, b], alpha.into(), 255)));
                }
            }
        }
        let room = 256 - usize::from(ICON_COLORS);
        for bits in (2..=5).rev() {
            // A table instead of a hash map: this runs once per icon pixel.
            let key = |c: Rgb| c.iter().fold(0, |k, v| k << bits | usize::from(v >> (8 - bits)));
            let mut slots = vec![u8::MAX; 1 << (3 * bits)];
            // Per slot: r, g, b sums and pixel count; the average is printed.
            let mut sums: Vec<[u32; 4]> = Vec::with_capacity(room);
            let complete = blended.iter().all(|&(_, color)| {
                let slot = &mut slots[key(color)];
                if *slot == u8::MAX {
                    if sums.len() == room {
                        return false;
                    }
                    *slot = sums.len() as u8;
                    sums.push([0; 4]);
                }
                let sum = &mut sums[usize::from(*slot)];
                for c in 0..3 {
                    sum[c] += u32::from(color[c]);
                }
                sum[3] += 1;
                true
            });
            if !complete {
                continue;
            }
            self.palette.truncate(ICON_COLORS.into());
            self.palette.extend(sums.iter().map(|s| [0, 1, 2].map(|c| (s[c] / s[3]) as u8)));
            for (at, color) in blended {
                self.px[at] = ICON_COLORS + slots[key(color)];
            }
            return;
        }
    }

    /// Sets one line of text with its baseline at `y`.
    #[allow(clippy::too_many_arguments)]
    fn text(&mut self, face: &Face, text: &str, x: f32, y: f32, size: f32, tracking: f32, ink: Ink) {
        let em = size * SCALE;
        let unit = em / face.upem;
        let baseline = (y * SCALE).round() as i32;
        let mut pen = x * SCALE;
        let mut previous = None;
        for c in text.chars() {
            let id = face.font.glyph_id(c);
            if let Some(p) = previous {
                pen += face.font.kern_unscaled(p, id) * unit + tracking * em;
            }
            self.glyph(face, id, em, pen.round() as i32, baseline, ink);
            pen += face.font.h_advance_unscaled(id) * unit;
            previous = Some(id);
        }
    }

    /// Letters repeat a lot within a headline list, so each is rasterized once.
    fn glyph(&mut self, face: &Face, id: GlyphId, em: f32, origin: i32, baseline: i32, ink: Ink) {
        let key = (face.address, id.0, (em * 64.0) as u32);
        let bitmap = match self.glyphs.entry(key) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => e.insert(face.rasterize(id, em)),
        };
        if bitmap.w == 0 {
            return;
        }
        // Clip once per glyph, then copy whole rows.
        let (left, top) = (origin + bitmap.left, baseline + bitmap.top);
        let skip = usize::try_from(-left).unwrap_or(0);
        let x = left.max(0) as usize;
        for (y, line) in (top..).zip(bitmap.levels.chunks_exact(bitmap.w)) {
            let Ok(y) = usize::try_from(y) else { continue };
            if y >= self.h || x >= self.w || skip >= line.len() {
                continue;
            }
            for (px, &level) in self.px[y * self.w + x..(y + 1) * self.w].iter_mut().zip(&line[skip..]) {
                lay(px, ink, level);
            }
        }
    }

    fn encode_png(&self) -> Result<Vec<u8>, AppError> {
        let error = |e: png::EncodingError| AppError::Other(format!("cover png: {e}"));
        let mut out = Vec::with_capacity(128 * 1024);
        let mut encoder = png::Encoder::new(&mut out, self.w as u32, self.h as u32);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_palette(self.palette.concat());
        encoder.set_compression(png::Compression::Fast);
        // A fixed filter: trying all of them per row doubles the encoding time.
        encoder.set_filter(png::Filter::Up);
        let mut writer = encoder.write_header().map_err(error)?;
        writer.write_image_data(&self.px).map_err(error)?;
        writer.finish().map_err(error)?;
        Ok(out)
    }
}

/// Lays `level` of an ink on a pixel; where shapes touch, the stronger wins.
#[inline]
fn lay(px: &mut u8, ink: Ink, level: u8) {
    let index = ink.index(level);
    if level != 0 && (*px < index || *px > ink.solid()) {
        *px = index;
    }
}

fn to_level(coverage: f32) -> u8 {
    (coverage.min(1.0) * f32::from(LEVELS - 1) + 0.5) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    const TITLES: [&str; 3] = ["How LLMs Work", "A history of the hyphen", "Ask HN: What are you reading?"];

    fn icon(rgba: [u8; 4]) -> CoverIcon {
        CoverIcon::from_raw(144, 144, rgba.repeat(144 * 144)).unwrap()
    }

    fn content<'a>(name: &'a str, titles: &'a [&'a str], icon: Option<&'a CoverIcon>) -> CoverContent<'a> {
        let date = DateTime::parse_from_rfc3339("2024-06-15T08:30:00Z").unwrap().to_utc();
        CoverContent { identity: "https://example.com/feed", name, fallback_name: "example", date: Some(date), titles, icon }
    }

    fn decode(png: &[u8]) -> image::RgbImage {
        image::load_from_memory(png).unwrap().into_rgb8()
    }

    // ── designs ───────────────────────────────────────────────────────────────

    /// Contract: a publication keeps its look across releases.
    #[test]
    fn design_choice_is_stable() {
        assert_eq!(stable_hash("https://example.com/feed"), 3285702299235383280);
        let order = [Design::Swiss, Design::Block, Design::Lead, Design::Column, Design::Poster];
        assert_eq!(DESIGNS, order);
    }

    #[test]
    fn publications_are_spread_over_all_designs() {
        let mut counts = [0; 5];
        for i in 0..500 {
            counts[(stable_hash(&format!("https://site{i}.example/feed.xml")) % 5) as usize] += 1;
        }
        assert!(counts.iter().all(|&c| (60..=140).contains(&c)), "{counts:?}");
    }

    #[test]
    fn every_design_renders_every_kind_of_content() {
        let long = "word ".repeat(80);
        let unbroken = "x".repeat(300);
        let icon = icon([200, 30, 30, 255]);
        for design in DESIGNS {
            for (seed, icon) in [(0, None), (1, Some(&icon))] {
                for (name, titles) in [
                    ("My Feed", &TITLES[..]),
                    ("My Feed", &[]),
                    ("", &["", "日本語", "🎉"]),
                    (&long, &[long.as_str(); 12]),
                    (&unbroken, &[unbroken.as_str(); 4]),
                ] {
                    let png = render_design(&content(name, titles, icon), design, seed).unwrap();
                    assert!(png.starts_with(b"\x89PNG"), "{design:?}");
                }
            }
        }
    }

    #[test]
    fn headlines_change_the_cover() {
        for design in DESIGNS {
            let a = render_design(&content("My Feed", &TITLES, None), design, 0).unwrap();
            let b = render_design(&content("My Feed", &["Something else"], None), design, 0).unwrap();
            assert_ne!(a, b, "{design:?}");
        }
    }

    #[test]
    fn undated_cover_renders() {
        let content = CoverContent { date: None, ..content("My Feed", &TITLES, None) };
        assert!(render_cover(&content).unwrap().starts_with(b"\x89PNG"));
    }

    #[test]
    fn icon_keeps_its_colour() {
        let icon = icon([255, 102, 0, 255]);
        let png = render_design(&content("My Feed", &TITLES, Some(&icon)), Design::Lead, 0).unwrap();
        let at = ((MARGIN + 36.0) * SCALE) as u32;
        assert_eq!(decode(&png).get_pixel(at, at).0, [255, 102, 0]);
    }

    #[test]
    fn icon_with_too_many_colours_stays_close() {
        let rgba = (0..144u32 * 144).flat_map(|i| [(i % 144) as u8, (i / 144) as u8, (i % 251) as u8, 255]).collect();
        let icon = CoverIcon::from_raw(144, 144, rgba).unwrap();
        let png = render_design(&content("My Feed", &TITLES, Some(&icon)), Design::Lead, 0).unwrap();
        let img = decode(&png);
        assert_eq!(img.dimensions(), (1264, 1680));
        for (x, y) in [(5u32, 5u32), (120, 60), (60, 120)] {
            let p = img.get_pixel(96 + x, 96 + y).0;
            assert!(p[0].abs_diff(x as u8) <= 64 && p[1].abs_diff(y as u8) <= 64, "{p:?} at {x},{y}");
        }
    }

    // ── colour ────────────────────────────────────────────────────────────────

    #[test]
    fn accent_follows_the_icon() {
        let [r, g, b] = icon_accent(&icon([250, 90, 10, 255])).unwrap();
        assert!(r > g && g > b);
        assert_eq!(icon_accent(&icon([120, 120, 120, 255])), None);
        assert_eq!(icon_accent(&icon([250, 90, 10, 0])), None);
    }

    #[test]
    fn accents_are_legible() {
        for color in [[255, 255, 0], [255, 102, 0], [0, 255, 255], [255, 255, 255], [0, 0, 0]].into_iter().chain(PALETTE) {
            assert!(contrast_with_white(legible_on_white(color)) >= 5.5, "{color:?}");
        }
        assert!(PALETTE.iter().all(|&c| legible_on_white(c) == c), "palette should need no correction");
    }

    #[test]
    fn light_icons_are_detected() {
        assert!(is_light(&icon([255, 255, 255, 255])));
        assert!(is_light(&icon([0, 0, 0, 0])));
        assert!(!is_light(&icon([255, 102, 0, 255])));
    }

    // ── type ──────────────────────────────────────────────────────────────────

    fn face() -> Face {
        Face::load(SANS_TEXT).unwrap()
    }

    #[test]
    fn wrap_balances_and_keeps_every_word() {
        let face = face();
        let text = "The quiet return of the mechanical keyboard to offices";
        let lines = Para::new(&face, text, 0.0).wrap(20.0, 3);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines.join(" "), text);
        let widths: Vec<f32> = lines.iter().map(|l| face.width(l, 0.0)).collect();
        assert!((widths[0] - widths[1]).abs() < 6.0, "{widths:?}");
    }

    #[test]
    fn large_headline_strands_no_word() {
        let face = Face::load(SERIF_DISPLAY).unwrap();
        for text in [
            "The Atlantic’s cover story: what happens to a country that stops reading",
            "How LLMs Work — A Visual Deep Dive",
            "SQLite is all you need for durable workflows",
        ] {
            let (size, lines) = Para::new(&face, text, 0.0).fit_evenly(CONTENT_W, 290.0, 1.0, (92.0, 40.0));
            assert_eq!(lines.join(" "), text);
            assert!(size * lines.len() as f32 <= 290.0);
            let widths: Vec<f32> = lines.iter().map(|l| face.width(l, 0.0) * size).collect();
            assert!(widths.iter().all(|w| *w <= CONTENT_W + 0.1 && *w >= CONTENT_W * 0.45), "{lines:?}");
        }
    }

    #[test]
    fn balanced_lines_are_never_worse_than_greedy_ones() {
        let face = face();
        let para = Para::new(&face, "Why AV1 still struggles on low-end hardware, and what engineers do about it", 0.0);
        let cost = |ends: &[usize], w: f32| {
            let mut start = 0;
            ends.iter().map(|&end| {
                let line: Vec<&str> = para.words[start..end].iter().map(|x| x.0).collect();
                start = end;
                (w - face.width(&line.join(" "), 0.0)).powi(2)
            }).sum::<f32>()
        };
        for w in [8.0, 10.0, 13.0, 17.0, 25.0] {
            let greedy = para.breaks(w);
            let balanced = para.balanced(w, greedy.len());
            assert_eq!((balanced.len(), balanced.last()), (greedy.len(), greedy.last()));
            assert!(cost(&balanced, w) <= cost(&greedy, w) + 0.5, "measure {w}");
        }
    }

    #[test]
    fn wrap_marks_a_cut_with_an_ellipsis() {
        let face = face();
        let lines = Para::new(&face, "several words, ".repeat(20).trim_end(), 0.0).wrap(12.0, 2);
        assert_eq!(lines.len(), 2);
        assert!(lines[1].ends_with('…') && !lines[1].contains(",…"), "{lines:?}");
        assert!(lines.iter().all(|l| face.width(l, 0.0) <= 12.0));
    }

    #[test]
    fn overlong_word_is_hyphenated_within_the_measure() {
        let face = face();
        let word = "Donaudampfschifffahrtsgesellschaftskapitän";
        let lines = Para::new(&face, word, 0.0).wrap(10.0, 5);
        assert!(lines.len() > 1 && lines[0].ends_with('-'));
        assert!(lines.iter().all(|l| face.width(l, 0.0) <= 10.0), "{lines:?}");
        assert_eq!(lines.concat().replace('-', ""), word);
    }

    #[test]
    fn dash_stays_with_the_word_before_it() {
        assert_eq!(break_opportunities("Work — A Visual"), ["Work —", "A", "Visual"]);
        assert_eq!(break_opportunities("one"), ["one"]);
    }

    #[test]
    fn printable_drops_emoji_but_rejects_missing_scripts() {
        let face = face();
        assert_eq!(face.printable("  Łódź \n news 🎉 "), Some("Łódź news".to_string()));
        assert_eq!(face.printable("Новости дня"), Some("Новости дня".to_string()));
        assert_eq!(face.printable("Τα νέα"), None);
        assert_eq!(face.printable("low\u{2011}end soft\u{ad}ware"), Some("low-end software".to_string()));
        assert_eq!(face.printable("日本語 news"), None);
        assert_eq!(face.printable("🎉"), None);
        assert_eq!(face.printable("Don't say 'no'"), Some("Don’t say 'no'".to_string()));
    }

    #[test]
    fn all_faces_kern_and_cover_their_scripts() {
        for bytes in [SERIF_DISPLAY, SANS_DISPLAY, SANS_TEXT] {
            let face = Face::load(bytes).unwrap();
            assert!(face.font.kern_unscaled(face.font.glyph_id('T'), face.font.glyph_id('o')) < 0.0);
            assert!(face.printable("AZaz09 ÄÖÜß éèñç ŁőșțŽ “„«»” ‘’ –—… €").is_some_and(|t| face.covers(&t)));
            assert!(bytes == SERIF_DISPLAY || face.covers("ẞЖя№"));
        }
    }

    #[test]
    fn site_suffix_is_removed() {
        assert_eq!(without_site_suffix("Headline | My Site", "my site"), "Headline");
        assert_eq!(without_site_suffix("Headline - Part 2", "My Site"), "Headline - Part 2");
        assert_eq!(without_site_suffix("My Site", "My Site"), "My Site");
    }
}
