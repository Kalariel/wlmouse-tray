//! Tray icon rendering.
//!
//! The icon shows the battery percentage itself, drawn with a hand-made,
//! size-adaptive bitmap digit font (no system fonts). Every shape gets a 1 px
//! dark outline so the icon reads on both light and dark panels. While
//! charging, the digits keep their size, their outline turns yellow and a
//! lightning bolt stands to their left. When asleep, a small band above the
//! digits carries a "zz".
//!
//! Everything here is pure: `render` turns an [`IconState`] into an RGBA
//! [`Pixmap`]; [`Pixmap::to_argb32`] converts it to the ARGB32 big-endian
//! layout expected by StatusNotifierItem / `ksni::Icon`.

#[cfg(test)]
mod board;

/// Levels strictly above this are drawn green.
pub const GREEN_ABOVE: u8 = 50;
/// Levels strictly below this are drawn red. Levels in
/// `RED_BELOW..=GREEN_ABOVE` are amber.
pub const RED_BELOW: u8 = 20;

/// Straight (non-premultiplied) RGBA colour.
pub type Rgba = [u8; 4];

pub const COLOR_HIGH: Rgba = [0x4C, 0xD9, 0x64, 0xFF];
pub const COLOR_MEDIUM: Rgba = [0xFF, 0xB0, 0x20, 0xFF];
pub const COLOR_LOW: Rgba = [0xFF, 0x45, 0x3A, 0xFF];
/// Asleep (last known level) and unknown level.
pub const COLOR_INACTIVE: Rgba = [0xA8, 0xAD, 0xB4, 0xFF];
pub const COLOR_OUTLINE: Rgba = [0x10, 0x12, 0x15, 0xFF];
pub const COLOR_BOLT: Rgba = [0xFF, 0xE8, 0x4A, 0xFF];
/// Outline of the digits while charging.
pub const COLOR_CHARGING_OUTLINE: Rgba = COLOR_BOLT;
pub const COLOR_ZZ: Rgba = [0xA6, 0xC8, 0xFF, 0xFF];

/// Smallest icon side drawn; smaller requests are rendered at this size.
pub const MIN_SIZE: u32 = 16;

/// What the icon has to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconState {
    /// No receiver / mouse found at all.
    Disconnected,
    /// Mouse present. `level` is the last known percentage (`None` = never
    /// read). When `asleep`, the level is the last one read before sleeping.
    Present {
        level: Option<u8>,
        charging: bool,
        asleep: bool,
    },
}

/// Colour bucket of a battery level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LevelBucket {
    High,
    Medium,
    Low,
}

impl LevelBucket {
    pub fn color(self) -> Rgba {
        match self {
            LevelBucket::High => COLOR_HIGH,
            LevelBucket::Medium => COLOR_MEDIUM,
            LevelBucket::Low => COLOR_LOW,
        }
    }
}

pub fn bucket(level: u8) -> LevelBucket {
    if level > GREEN_ABOVE {
        LevelBucket::High
    } else if level < RED_BELOW {
        LevelBucket::Low
    } else {
        LevelBucket::Medium
    }
}

/// Text drawn for a level (clamped to 100, so a full battery reads "100").
pub fn label(level: u8) -> String {
    level.min(100).to_string()
}

/// RGBA8 image, straight alpha, row-major, top-left origin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pixmap {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl Pixmap {
    /// Fully transparent pixmap.
    pub fn new(width: u32, height: u32) -> Self {
        Pixmap {
            width,
            height,
            data: vec![0; (width * height * 4) as usize],
        }
    }

    pub fn pixel(&self, x: u32, y: u32) -> Rgba {
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.data[i],
            self.data[i + 1],
            self.data[i + 2],
            self.data[i + 3],
        ]
    }

    /// Source-over blend of `c` onto pixel (x, y); out-of-bounds is ignored.
    fn blend(&mut self, x: i32, y: i32, c: Rgba) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let i = ((y as u32 * self.width + x as u32) * 4) as usize;
        let sa = c[3] as f32 / 255.0;
        let da = self.data[i + 3] as f32 / 255.0;
        let oa = sa + da * (1.0 - sa);
        if oa <= 0.0 {
            return;
        }
        for k in 0..3 {
            let v = (c[k] as f32 * sa + self.data[i + k] as f32 * da * (1.0 - sa)) / oa;
            self.data[i + k] = v.round() as u8;
        }
        self.data[i + 3] = (oa * 255.0).round() as u8;
    }

    /// ARGB32 in network byte order (A, R, G, B per pixel), as used by
    /// StatusNotifierItem `IconPixmap` and `ksni::Icon::data`.
    pub fn to_argb32(&self) -> Vec<u8> {
        rgba_to_argb32(&self.data)
    }
}

/// Converts RGBA8 bytes to ARGB32 big-endian bytes.
pub fn rgba_to_argb32(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[3], p[0], p[1], p[2]])
        .collect()
}

/// Renders the icon as a `size`×`size` RGBA pixmap. `size` is raised to
/// [`MIN_SIZE`] if smaller: the glyph metrics need that much room.
pub fn render(state: &IconState, size: u32) -> Pixmap {
    let size = size.max(MIN_SIZE);
    let s = size as i32;
    let layers = match *state {
        IconState::Disconnected => disconnected_layers(s),
        IconState::Present {
            level,
            charging,
            asleep,
        } => present_layers(s, level, charging, asleep),
    };
    let mut pix = Pixmap::new(size, size);
    for layer in &layers {
        layer.paint(&mut pix);
    }
    pix
}

// ---------------------------------------------------------------------------
// Geometry and masks
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Rect {
    fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Rect { x, y, w, h }
    }
    fn right(&self) -> i32 {
        self.x + self.w
    }
    fn bottom(&self) -> i32 {
        self.y + self.h
    }
}

/// Binary coverage mask, same size as the icon.
#[derive(Clone)]
struct Mask {
    w: i32,
    h: i32,
    bits: Vec<bool>,
}

impl Mask {
    fn new(s: i32) -> Self {
        Mask {
            w: s,
            h: s,
            bits: vec![false; (s * s) as usize],
        }
    }

    fn get(&self, x: i32, y: i32) -> bool {
        x >= 0 && y >= 0 && x < self.w && y < self.h && self.bits[(y * self.w + x) as usize]
    }

    fn put(&mut self, x: i32, y: i32, v: bool) {
        if x >= 0 && y >= 0 && x < self.w && y < self.h {
            self.bits[(y * self.w + x) as usize] = v;
        }
    }

    fn fill_rect(&mut self, r: Rect) {
        for y in r.y..r.bottom() {
            for x in r.x..r.right() {
                self.put(x, y, true);
            }
        }
    }

    /// Sets every pixel whose area is at least half covered by `inside`
    /// (4×4 supersampling).
    fn raster(&mut self, inside: impl Fn(f32, f32) -> bool) {
        for y in 0..self.h {
            for x in 0..self.w {
                let mut hits = 0;
                for sy in 0..4 {
                    for sx in 0..4 {
                        let px = x as f32 + (sx as f32 + 0.5) / 4.0;
                        let py = y as f32 + (sy as f32 + 0.5) / 4.0;
                        if inside(px, py) {
                            hits += 1;
                        }
                    }
                }
                if hits >= 8 {
                    self.put(x, y, true);
                }
            }
        }
    }

    fn union_with(&mut self, other: &Mask) {
        for (a, b) in self.bits.iter_mut().zip(&other.bits) {
            *a |= *b;
        }
    }

    /// 8-neighbourhood dilation by one pixel.
    fn dilate(&self) -> Mask {
        let mut out = self.clone();
        for y in 0..self.h {
            for x in 0..self.w {
                if !self.get(x, y) {
                    continue;
                }
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        out.put(x + dx, y + dy, true);
                    }
                }
            }
        }
        out
    }
}

/// A group of filled shapes sharing one 1 px outline. Layers are painted in
/// order, so a later layer's outline cuts through earlier ones.
struct Layer {
    shapes: Vec<(Mask, Rgba)>,
    outline: Rgba,
}

impl Layer {
    fn paint(&self, pix: &mut Pixmap) {
        let Some(first) = self.shapes.first() else {
            return;
        };
        let mut all = Mask::new(first.0.w);
        for (m, _) in &self.shapes {
            all.union_with(m);
        }
        let outline = all.dilate();
        paint_mask(pix, &outline, self.outline);
        for (m, c) in &self.shapes {
            paint_mask(pix, m, *c);
        }
    }
}

fn paint_mask(pix: &mut Pixmap, m: &Mask, c: Rgba) {
    for y in 0..m.h {
        for x in 0..m.w {
            if m.get(x, y) {
                pix.blend(x, y, c);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Digit font
// ---------------------------------------------------------------------------

/// Glyphs are 3×5 cell patterns. The outer columns and the three bars are
/// `t` (stroke) thick; the middle column and the two counters stretch, so the
/// same pattern scales to any size while staying pixel-crisp.
fn glyph_pattern(c: char) -> Option<[&'static str; 5]> {
    Some(match c {
        '0' => ["###", "#.#", "#.#", "#.#", "###"],
        '2' => ["###", "..#", "###", "#..", "###"],
        '3' => ["###", "..#", ".##", "..#", "###"],
        '4' => ["#.#", "#.#", "###", "..#", "..#"],
        '5' => ["###", "#..", "###", "..#", "###"],
        '6' => ["###", "#..", "###", "#.#", "###"],
        '7' => ["###", "..#", "..#", "..#", "..#"],
        '8' => ["###", "#.#", "###", "#.#", "###"],
        '9' => ["###", "#.#", "###", "..#", "###"],
        '?' => ["###", "..#", ".##", "...", ".#."],
        _ => return None,
    })
}

/// Size of the digit glyphs for one rendering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GlyphMetrics {
    /// Width of a regular glyph.
    w: i32,
    /// Height of every glyph.
    h: i32,
    /// Stroke thickness.
    t: i32,
}

/// Stroke thickness relative to glyph width.
const WEIGHT: f32 = 0.28;
/// Target width/height ratio of a regular glyph.
const ASPECT: f32 = 0.62;

impl GlyphMetrics {
    fn with_width(w: i32, h: i32) -> Self {
        let t = (w as f32 * WEIGHT).round() as i32;
        Self::with_stroke(w, h, t)
    }

    /// Stroke `t`, thinned if needed to leave a 1 px counter.
    fn with_stroke(w: i32, h: i32, t: i32) -> Self {
        let t = t.min((w - 1) / 2).max(1);
        GlyphMetrics { w, h, t }
    }

    fn advance(&self, c: char) -> i32 {
        if c == '1' {
            2 * self.t
        } else {
            self.w
        }
    }

    /// Glyph shape as rectangles relative to the glyph origin.
    fn rects(&self, c: char) -> Vec<Rect> {
        let GlyphMetrics { w, h, t } = *self;
        if c == '1' {
            // Stem on the right, flag on the second row.
            return vec![Rect::new(t, 0, t, h), Rect::new(0, t, t, t)];
        }
        let Some(pat) = glyph_pattern(c) else {
            return Vec::new();
        };
        let a = (h - 3 * t) / 2;
        let b = h - 3 * t - a;
        let xs = [0, t, w - t, w];
        let ys = [0, t, t + a, 2 * t + a, 2 * t + a + b, h];
        let mut out = Vec::new();
        for (r, row) in pat.iter().enumerate() {
            for (col, ch) in row.chars().enumerate() {
                if ch == '#' {
                    out.push(Rect::new(
                        xs[col],
                        ys[r],
                        xs[col + 1] - xs[col],
                        ys[r + 1] - ys[r],
                    ));
                }
            }
        }
        out
    }

    /// Outer corners to soften: a corner cell is rounded when it and both of
    /// its neighbours along the glyph edge are filled (e.g. all four corners of
    /// "0", but not the top-left of "7").
    fn rounded_corners(&self, c: char) -> [bool; 4] {
        let Some(p) = glyph_pattern(c) else {
            return [false; 4];
        };
        let on = |r: usize, col: usize| p[r].as_bytes()[col] == b'#';
        [
            on(0, 0) && on(0, 1) && on(1, 0), // top-left
            on(0, 2) && on(0, 1) && on(1, 2), // top-right
            on(4, 0) && on(4, 1) && on(3, 0), // bottom-left
            on(4, 2) && on(4, 1) && on(3, 2), // bottom-right
        ]
    }

    fn draw(&self, c: char, x0: i32, y0: i32, m: &mut Mask) {
        for r in self.rects(c) {
            m.fill_rect(Rect::new(x0 + r.x, y0 + r.y, r.w, r.h));
        }
        let cut = (self.t / 2).max(1);
        let (w, h) = (self.advance(c), self.h);
        for (i, round) in self.rounded_corners(c).into_iter().enumerate() {
            if !round || self.t < 2 {
                continue;
            }
            for dy in 0..cut {
                for dx in 0..cut - dy {
                    let x = if i % 2 == 0 { dx } else { w - 1 - dx };
                    let y = if i < 2 { dy } else { h - 1 - dy };
                    m.put(x0 + x, y0 + y, false);
                }
            }
        }
    }
}

/// Where the text, the charging bolt and the status band go in a `s`×`s` icon.
#[derive(Clone, Debug)]
struct TextLayout {
    metrics: GlyphMetrics,
    /// (char, x) of every glyph; all glyphs share `y`.
    glyphs: Vec<(char, i32)>,
    y: i32,
    /// Bounding box of the glyph fills (outline excluded).
    bounds: Rect,
    /// Charging bolt, left of the digits.
    bolt: Option<Rect>,
    /// Area for the "zz" above the digits.
    band: Option<Rect>,
}

/// Horizontal gap between glyphs (the outline fills it).
fn glyph_gap(s: i32) -> i32 {
    if s >= 40 {
        2
    } else {
        1
    }
}

/// Minimum height of the status band, when present.
fn band_min(s: i32) -> i32 {
    ((s as f32 * 0.30).round() as i32).max(5)
}

/// Width of the charging bolt for digits of height `h`.
fn bolt_width(h: i32) -> i32 {
    ((h as f32 * 0.32).round() as i32).max(4)
}

/// Narrowest glyph `fit_text` goes down to.
const MIN_GLYPH_W: i32 = 3;

/// Glyphs of height `h`, starting at width `w` and narrowed until `width_of`
/// fits in `avail` (or the glyph is minimal). The stroke keeps the usual
/// [`WEIGHT`] ratio to the width, never exceeding `t`.
fn fit_text(
    w: i32,
    h: i32,
    t: i32,
    avail: i32,
    width_of: impl Fn(&GlyphMetrics) -> i32,
) -> GlyphMetrics {
    let at = |w: i32| GlyphMetrics::with_stroke(w, h, GlyphMetrics::with_width(w, h).t.min(t));
    let mut w = w.max(MIN_GLYPH_W);
    let mut m = at(w);
    while width_of(&m) > avail && w > MIN_GLYPH_W {
        w -= 1;
        m = at(w);
    }
    m
}

fn layout_text(text: &str, s: i32, with_band: bool, with_bolt: bool) -> TextLayout {
    let gap = glyph_gap(s);
    let avail = s - 2; // 1 px outline on each side
    let base_w = (avail - gap) / 2; // two regular digits fill the width
    let h_max = if with_band {
        s - 3 - band_min(s)
    } else {
        avail
    };
    let h = ((base_w as f32 / ASPECT).round() as i32).min(h_max);

    let chars: Vec<char> = text.chars().collect();
    let width_of = |m: &GlyphMetrics| {
        chars.iter().map(|&c| m.advance(c)).sum::<i32>() + gap * (chars.len() as i32 - 1).max(0)
    };
    // Full-size glyphs, narrowed only as far as the text needs ("100").
    let full = GlyphMetrics::with_width(base_w, h);
    let full = fit_text(base_w, h, full.t, avail, width_of);

    // The bolt takes room on the left: the glyphs keep their height and only
    // get narrower. The bolt may touch the icon's left edge.
    let (metrics, bolt_w) = if with_bolt {
        let bolt_w = bolt_width(h);
        let text_avail = s - 2 - bolt_w; // bolt, outline column, text, outline
        (fit_text(full.w, h, full.t, text_avail, width_of), bolt_w)
    } else {
        (full, 0)
    };
    let total = width_of(&metrics);

    let lead = if with_bolt { bolt_w + 1 } else { 0 };
    let group = lead + total;
    let gx = ((s - group) / 2).max(0);
    let x0 = gx + lead;
    let y = if with_band { s - 1 - h } else { (s - h) / 2 };
    let mut glyphs = Vec::with_capacity(chars.len());
    let mut x = x0;
    for &c in &chars {
        glyphs.push((c, x));
        x += metrics.advance(c) + gap;
    }
    TextLayout {
        metrics,
        glyphs,
        y,
        bounds: Rect::new(x0, y, total, h),
        bolt: with_bolt.then(|| Rect::new(gx, y, bolt_w, h)),
        band: with_band.then(|| Rect::new(1, 1, s - 2, y - 2)),
    }
}

// ---------------------------------------------------------------------------
// Marks and states
// ---------------------------------------------------------------------------

/// Lightning bolt filling `r`.
fn draw_bolt(m: &mut Mask, r: Rect) {
    const PTS: [(f32, f32); 7] = [
        (0.55, 0.0),
        (0.90, 0.0),
        (0.58, 0.40),
        (1.00, 0.40),
        (0.28, 1.00),
        (0.44, 0.58),
        (0.00, 0.58),
    ];
    let pts: Vec<(f32, f32)> = PTS
        .iter()
        .map(|&(u, v)| (r.x as f32 + u * r.w as f32, r.y as f32 + v * r.h as f32))
        .collect();
    m.raster(|x, y| point_in_polygon(&pts, x, y));
}

fn point_in_polygon(pts: &[(f32, f32)], x: f32, y: f32) -> bool {
    let mut inside = false;
    let mut j = pts.len() - 1;
    for i in 0..pts.len() {
        let (xi, yi) = pts[i];
        let (xj, yj) = pts[j];
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Sizes of the big and small "z" for a band of height `bh`.
fn zz_sizes(bh: i32) -> (i32, i32) {
    let big = ((bh as f32 * 0.75).round() as i32).min(bh).max(3);
    let small = ((big as f32 * 0.7).round() as i32).max(3);
    (big, small)
}

fn zz_width(bh: i32) -> i32 {
    let (big, small) = zz_sizes(bh);
    big + 1 + small
}

/// A square "z" of side `n` at (x0, y0).
fn draw_z(m: &mut Mask, x0: i32, y0: i32, n: i32) {
    let s = ((n as f32 / 5.0).round() as i32).max(1);
    for y in 0..n {
        if y < s || y >= n - s {
            m.fill_rect(Rect::new(x0, y0 + y, n, 1));
        } else {
            let xd = ((n - 1 - y) * (n - s)) / (n - 1);
            m.fill_rect(Rect::new(x0 + xd, y0 + y, s, 1));
        }
    }
}

/// Big "z" bottom-left, small "z" top-right, inside a `zz_width`×`bh` box.
fn draw_zz(m: &mut Mask, x0: i32, y0: i32, bh: i32) {
    let (big, small) = zz_sizes(bh);
    draw_z(m, x0, y0 + bh - big, big);
    draw_z(m, x0 + big + 1, y0, small);
}

fn present_layers(s: i32, level: Option<u8>, charging: bool, asleep: bool) -> Vec<Layer> {
    let text = match level {
        Some(l) => label(l),
        None => "?".to_owned(),
    };
    let color = match level {
        Some(l) if !asleep => bucket(l.min(100)).color(),
        _ => COLOR_INACTIVE,
    };
    let layout = layout_text(&text, s, asleep, charging);

    let mut layers = Vec::new();
    if let Some(r) = layout.bolt {
        let mut m = Mask::new(s);
        draw_bolt(&mut m, r);
        layers.push(Layer {
            shapes: vec![(m, COLOR_BOLT)],
            outline: COLOR_OUTLINE,
        });
    }

    if let Some(band) = layout.band {
        let x = band.x + (band.w - zz_width(band.h)) / 2;
        let mut m = Mask::new(s);
        draw_zz(&mut m, x, band.y, band.h);
        layers.push(Layer {
            shapes: vec![(m, COLOR_ZZ)],
            outline: COLOR_OUTLINE,
        });
    }

    let mut digits = Mask::new(s);
    for &(c, x) in &layout.glyphs {
        layout.metrics.draw(c, x, layout.y, &mut digits);
    }
    let outline = if charging {
        COLOR_CHARGING_OUTLINE
    } else {
        COLOR_OUTLINE
    };
    layers.push(Layer {
        shapes: vec![(digits, color)],
        outline,
    });
    layers
}

/// Greyed mouse outline crossed by a red slash.
fn disconnected_layers(s: i32) -> Vec<Layer> {
    let sf = s as f32;
    let t = ((sf / 11.0).round()).max(2.0);
    let bw = (sf * 0.5).round();
    let bh = (sf * 0.78).round();
    let x0 = ((sf - bw) / 2.0).floor();
    let y0 = ((sf - bh) / 2.0).floor();

    let stadium = |x: f32, y: f32, inset: f32| {
        let r = bw / 2.0 - inset;
        let cx = x0 + bw / 2.0;
        let cy = y.clamp(y0 + bw / 2.0, y0 + bh - bw / 2.0);
        let (dx, dy) = (x - cx, y - cy);
        dx * dx + dy * dy <= r * r
    };
    let mut body = Mask::new(s);
    body.raster(|x, y| stadium(x, y, 0.0) && !stadium(x, y, t));
    let lw = (t / 2.0).max(1.0);
    let cx = x0 + bw / 2.0;
    body.raster(|x, y| (x - cx).abs() <= lw / 2.0 && y >= y0 && y <= y0 + bh * 0.38);

    let (a, b) = ((sf * 0.14, sf * 0.14), (sf * 0.86, sf * 0.86));
    let mut slash = Mask::new(s);
    slash.raster(|x, y| dist_to_segment((x, y), a, b) <= t / 2.0);

    vec![
        Layer {
            shapes: vec![(body, COLOR_INACTIVE)],
            outline: COLOR_OUTLINE,
        },
        Layer {
            shapes: vec![(slash, COLOR_LOW)],
            outline: COLOR_OUTLINE,
        },
    ]
}

fn dist_to_segment(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (abx, aby) = (b.0 - a.0, b.1 - a.1);
    let (apx, apy) = (p.0 - a.0, p.1 - a.1);
    let k = ((apx * abx + apy * aby) / (abx * abx + aby * aby)).clamp(0.0, 1.0);
    let (dx, dy) = (apx - k * abx, apy - k * aby);
    (dx * dx + dy * dy).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZES: [u32; 4] = [22, 24, 32, 48];

    fn present(level: Option<u8>, charging: bool, asleep: bool) -> IconState {
        IconState::Present {
            level,
            charging,
            asleep,
        }
    }

    #[test]
    fn colour_buckets_follow_thresholds() {
        assert_eq!(bucket(100), LevelBucket::High);
        assert_eq!(bucket(GREEN_ABOVE + 1), LevelBucket::High);
        assert_eq!(bucket(GREEN_ABOVE), LevelBucket::Medium);
        assert_eq!(bucket(RED_BELOW), LevelBucket::Medium);
        assert_eq!(bucket(RED_BELOW - 1), LevelBucket::Low);
        assert_eq!(bucket(0), LevelBucket::Low);
    }

    #[test]
    fn labels() {
        assert_eq!(label(7), "7");
        assert_eq!(label(42), "42");
        assert_eq!(label(100), "100");
        assert_eq!(label(250), "100");
    }

    #[test]
    fn every_glyph_has_a_shape() {
        let m = GlyphMetrics::with_width(9, 14);
        for c in "0123456789?".chars() {
            assert!(!m.rects(c).is_empty(), "{c}");
        }
    }

    #[test]
    fn glyph_metrics_never_panic_on_tiny_widths() {
        for w in -2..=4 {
            let m = GlyphMetrics::with_width(w, 5);
            assert!(m.t >= 1, "{m:?}");
        }
        for bh in -2..=3 {
            let (big, small) = zz_sizes(bh);
            assert!(big >= 3 && small >= 3);
        }
    }

    #[test]
    fn text_layout_fits_with_room_for_outline() {
        for s in SIZES.iter().map(|&s| s as i32).chain(MIN_SIZE as i32..=64) {
            let texts = (0..=100u8).map(label).chain(["?".to_owned()]);
            for text in texts {
                for band in [false, true] {
                    let plain = layout_text(&text, s, band, false);
                    for bolt in [false, true] {
                        let l = layout_text(&text, s, band, bolt);
                        let ctx = format!("{text:?} at {s}px (band {band}, bolt {bolt})");
                        let b = l.bounds;
                        assert!(
                            b.x >= 1 && b.y >= 1 && b.right() < s && b.bottom() < s,
                            "{ctx}: {b:?}"
                        );
                        let m = l.metrics;
                        assert!(m.w - 2 * m.t >= 1, "no counter: {ctx} {m:?}");
                        assert!(m.h - 3 * m.t >= 2, "no counter: {ctx} {m:?}");
                        // Charging keeps the digits' height.
                        assert_eq!(m.h, plain.metrics.h, "{ctx}");
                        // Glyphs never touch: the outline separates them.
                        for pair in l.glyphs.windows(2) {
                            let (c, x) = pair[0];
                            assert!(x + m.advance(c) < pair[1].1, "{ctx}");
                        }
                        if let Some(r) = l.bolt {
                            assert!(r.x >= 0 && r.right() < b.x, "{ctx}: bolt {r:?}");
                            assert!(r.y >= 1 && r.bottom() < s && r.w >= 4, "{ctx}");
                        }
                        if let Some(r) = l.band {
                            assert!(r.y >= 1 && r.bottom() < l.y && r.h >= 5, "{ctx}");
                            assert!(zz_width(r.h) <= r.w, "{ctx}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn two_digits_are_readable_at_22px() {
        let l = layout_text("88", 22, false, false);
        assert!(l.metrics.w >= 8 && l.metrics.h >= 13, "{:?}", l.metrics);
        let l = layout_text("88", 22, true, false);
        assert!(l.metrics.w >= 8 && l.metrics.h >= 11, "{:?}", l.metrics);
        let l = layout_text("88", 22, false, true);
        assert!(l.metrics.w >= 6 && l.metrics.h >= 13, "{:?}", l.metrics);
    }

    #[test]
    fn argb_conversion_is_big_endian() {
        assert_eq!(
            rgba_to_argb32(&[1, 2, 3, 4, 10, 20, 30, 40]),
            vec![4, 1, 2, 3, 40, 10, 20, 30]
        );
        let p = render(&IconState::Disconnected, 22);
        assert_eq!(p.to_argb32().len(), 22 * 22 * 4);
    }

    fn has_colour(p: &Pixmap, c: Rgba) -> bool {
        p.data.as_chunks::<4>().0.contains(&c)
    }

    #[test]
    fn render_uses_level_colours_and_stays_transparent_at_corners() {
        for &s in &SIZES {
            let p = render(&present(Some(78), false, false), s);
            assert_eq!(
                (p.width, p.height, p.data.len()),
                (s, s, (s * s * 4) as usize)
            );
            assert!(has_colour(&p, COLOR_HIGH));
            assert!(has_colour(&p, COLOR_OUTLINE));
            assert_eq!(p.pixel(0, 0)[3], 0);
            assert!(has_colour(
                &render(&present(Some(35), false, false), s),
                COLOR_MEDIUM
            ));
            assert!(has_colour(
                &render(&present(Some(5), false, false), s),
                COLOR_LOW
            ));
            let charging = render(&present(Some(5), true, false), s);
            assert!(has_colour(&charging, COLOR_BOLT) && has_colour(&charging, COLOR_LOW));
            assert_eq!(charging.pixel(0, 0)[3], 0);
            let asleep = render(&present(Some(78), false, true), s);
            assert!(has_colour(&asleep, COLOR_ZZ) && has_colour(&asleep, COLOR_INACTIVE));
            assert!(!has_colour(&asleep, COLOR_HIGH));
        }
    }

    #[test]
    fn charging_digits_have_a_yellow_outline() {
        for &s in &SIZES {
            let l = layout_text("42", s as i32, false, true);
            let p = render(&present(Some(42), true, false), s);
            // Pixel just right of the last glyph is its outline.
            let x = l.bounds.right() as u32;
            let y = (l.y + l.metrics.h / 2) as u32;
            assert_eq!(p.pixel(x, y), COLOR_CHARGING_OUTLINE, "{s}px");
            let p = render(&present(Some(42), false, false), s);
            assert!(!has_colour(&p, COLOR_CHARGING_OUTLINE), "{s}px");
        }
    }

    #[test]
    fn tiny_sizes_render_at_min_size() {
        for size in 0..MIN_SIZE {
            let p = render(&present(Some(100), true, true), size);
            assert_eq!((p.width, p.height), (MIN_SIZE, MIN_SIZE));
        }
    }

    #[test]
    fn render_sweep_never_panics() {
        let small: Vec<u32> = (9..=48).collect();
        let large = [64, 96, 128, 256];
        let all_levels: Vec<Option<u8>> = (0..=100).map(Some).chain([None]).collect();
        let some_levels = [None, Some(0), Some(5), Some(42), Some(99), Some(100)];
        let combos = [(false, false), (true, false), (false, true), (true, true)];
        let cases = small
            .iter()
            .flat_map(|&s| all_levels.iter().map(move |&l| (s, l)))
            .chain(
                large
                    .iter()
                    .flat_map(|&s| some_levels.iter().map(move |&l| (s, l))),
            );
        for (size, level) in cases {
            for (charging, asleep) in combos {
                let p = render(&present(level, charging, asleep), size);
                let side = size.max(MIN_SIZE);
                assert_eq!((p.width, p.height), (side, side));
                assert_eq!(p.data.len(), (side * side * 4) as usize);
                assert!(p.data.as_chunks::<4>().0.iter().any(|px| px[3] == 0xFF));
            }
        }
        for size in [9, 16, 22, 256] {
            let p = render(&IconState::Disconnected, size);
            assert_eq!(p.data.len(), (p.width * p.height * 4) as usize);
        }
    }
}
