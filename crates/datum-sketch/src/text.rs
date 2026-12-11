//! Text elements in 2D sketches: TrueType/OpenType outline extraction, analytical stencil
//! bridges for falling islands, and exact spline/line loop output.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use datum_math::Vec2;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ttf_parser::{Face, GlyphId, OutlineBuilder, name_id};

use crate::Num;

/// Horizontal alignment of a text block relative to its anchor point `at`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// Vertical alignment of a text block relative to its anchor point `at`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextVAlign {
    #[default]
    Baseline,
    Bottom,
    Middle,
    Top,
}

fn zero_num() -> Num {
    Num::Value(0.0)
}

fn is_zero_num(n: &Num) -> bool {
    matches!(n, Num::Value(v) if *v == 0.0)
}

fn default_line_spacing() -> Num {
    Num::Value(1.35)
}

fn is_default_line_spacing(n: &Num) -> bool {
    matches!(n, Num::Value(v) if (*v - 1.35).abs() < 1e-12)
}

fn is_default_align(a: &TextAlign) -> bool {
    *a == TextAlign::Left
}

fn is_default_valign(v: &TextVAlign) -> bool {
    *v == TextVAlign::Baseline
}

fn default_bridge_count() -> u8 {
    1
}

fn is_default_bridge_count(n: &u8) -> bool {
    *n == 1
}

/// A text annotation / cutout contour block in a 2D sketch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Text {
    /// Named anchor point in `Sketch.points`.
    pub at: String,
    /// Multi-line text (`\n`-separated).
    pub text: String,
    /// Font family name (e.g. `"Arial"`, `"GOST 2.304-81 Type B"`) or `.ttf`/`.otf` file name.
    pub font: String,
    /// Capital letter height in millimetres (`CapHeight` calibrated).
    pub height: Num,
    /// Counter-clockwise rotation angle in degrees.
    #[serde(default = "zero_num", skip_serializing_if = "is_zero_num")]
    pub angle: Num,
    /// Horizontal alignment relative to `at`.
    #[serde(default, skip_serializing_if = "is_default_align")]
    pub align: TextAlign,
    /// Vertical alignment relative to `at`.
    #[serde(default, skip_serializing_if = "is_default_valign")]
    pub valign: TextVAlign,
    /// Line spacing multiplier relative to `height` (default `1.35`).
    #[serde(default = "default_line_spacing", skip_serializing_if = "is_default_line_spacing")]
    pub line_spacing: Num,
    /// Optional bridge width in millimetres for connecting falling islands to the outer sheet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge_width: Option<Num>,
    /// Number of bridges per falling island (`1..=4`, default `1`; e.g. `2` = top+bottom, `4` = all four sides).
    #[serde(default = "default_bridge_count", skip_serializing_if = "is_default_bridge_count")]
    pub bridge_count: u8,
}

/// One exact curve segment of a text outline in sketch coordinates (millimetres).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CurveSeg {
    Line(Vec2, Vec2),
    Quad(Vec2, Vec2, Vec2),
    Cubic(Vec2, Vec2, Vec2, Vec2),
}

impl CurveSeg {
    pub fn start(self) -> Vec2 {
        match self {
            Self::Line(a, _) | Self::Quad(a, _, _) | Self::Cubic(a, _, _, _) => a,
        }
    }

    pub fn end(self) -> Vec2 {
        match self {
            Self::Line(_, b) | Self::Quad(_, _, b) | Self::Cubic(_, _, _, b) => b,
        }
    }

    pub fn eval(self, t: f64) -> Vec2 {
        let u = 1.0 - t;
        match self {
            Self::Line(a, b) => Vec2::new(u * a.x + t * b.x, u * a.y + t * b.y),
            Self::Quad(p0, p1, p2) => Vec2::new(u * u * p0.x + 2.0 * u * t * p1.x + t * t * p2.x, u * u * p0.y + 2.0 * u * t * p1.y + t * t * p2.y),
            Self::Cubic(p0, p1, p2, p3) => {
                let u2 = u * u;
                let t2 = t * t;
                Vec2::new(
                    u2 * u * p0.x + 3.0 * u2 * t * p1.x + 3.0 * u * t2 * p2.x + t2 * t * p3.x,
                    u2 * u * p0.y + 3.0 * u2 * t * p1.y + 3.0 * u * t2 * p2.y + t2 * t * p3.y,
                )
            }
        }
    }

    pub fn tangent(self, t: f64) -> Vec2 {
        let u = 1.0 - t;
        match self {
            Self::Line(a, b) => Vec2::new(b.x - a.x, b.y - a.y),
            Self::Quad(p0, p1, p2) => Vec2::new(2.0 * u * (p1.x - p0.x) + 2.0 * t * (p2.x - p1.x), 2.0 * u * (p1.y - p0.y) + 2.0 * t * (p2.y - p1.y)),
            Self::Cubic(p0, p1, p2, p3) => Vec2::new(
                3.0 * u * u * (p1.x - p0.x) + 6.0 * u * t * (p2.x - p1.x) + 3.0 * t * t * (p3.x - p2.x),
                3.0 * u * u * (p1.y - p0.y) + 6.0 * u * t * (p2.y - p1.y) + 3.0 * t * t * (p3.y - p2.y),
            ),
        }
    }

    pub fn reversed(self) -> Self {
        match self {
            Self::Line(a, b) => Self::Line(b, a),
            Self::Quad(p0, p1, p2) => Self::Quad(p2, p1, p0),
            Self::Cubic(p0, p1, p2, p3) => Self::Cubic(p3, p2, p1, p0),
        }
    }

    pub fn map_points(self, f: impl Fn(Vec2) -> Vec2) -> Self {
        match self {
            Self::Line(a, b) => Self::Line(f(a), f(b)),
            Self::Quad(p0, p1, p2) => Self::Quad(f(p0), f(p1), f(p2)),
            Self::Cubic(p0, p1, p2, p3) => Self::Cubic(f(p0), f(p1), f(p2), f(p3)),
        }
    }

    /// Exact sub-segment on `[t0, t1]` via de Casteljau subdivision.
    pub fn subsegment(self, t0: f64, t1: f64) -> Self {
        let right = self.split_at(t0).1;
        if (1.0 - t0).abs() < 1e-15 {
            return right;
        }
        let u = ((t1 - t0) / (1.0 - t0)).clamp(0.0, 1.0);
        right.split_at(u).0
    }

    /// Exact de Casteljau split at `t in [0, 1]`.
    pub fn split_at(self, t: f64) -> (Self, Self) {
        let lerp = |a: Vec2, b: Vec2| Vec2::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t);
        match self {
            Self::Line(a, b) => {
                let m = lerp(a, b);
                (Self::Line(a, m), Self::Line(m, b))
            }
            Self::Quad(p0, p1, p2) => {
                let q0 = lerp(p0, p1);
                let q1 = lerp(p1, p2);
                let r = lerp(q0, q1);
                (Self::Quad(p0, q0, r), Self::Quad(r, q1, p2))
            }
            Self::Cubic(p0, p1, p2, p3) => {
                let q0 = lerp(p0, p1);
                let q1 = lerp(p1, p2);
                let q2 = lerp(p2, p3);
                let r0 = lerp(q0, q1);
                let r1 = lerp(q1, q2);
                let s = lerp(r0, r1);
                (Self::Cubic(p0, q0, r0, s), Self::Cubic(s, r1, q2, p3))
            }
        }
    }

    /// Approximate chord length for degeneracy checks.
    pub fn approx_len(self) -> f64 {
        let d = |a: Vec2, b: Vec2| libm::hypot(b.x - a.x, b.y - a.y);
        match self {
            Self::Line(a, b) => d(a, b),
            Self::Quad(p0, p1, p2) => d(p0, p1) + d(p1, p2),
            Self::Cubic(p0, p1, p2, p3) => d(p0, p1) + d(p1, p2) + d(p2, p3),
        }
    }

    /// Sample this segment into a polyline (appending points after `start`, up to and including `end`).
    pub fn flatten_into(self, steps: usize, out: &mut Vec<Vec2>) {
        match self {
            Self::Line(_, b) => out.push(b),
            Self::Quad(..) | Self::Cubic(..) => {
                let n = steps.max(2);
                for i in 1..=n {
                    out.push(self.eval(i as f64 / n as f64));
                }
            }
        }
    }
}

/// One closed contour loop made of exact curve segments.
pub type TextLoop = Vec<CurveSeg>;

/// Resolved text outlines in sketch coordinates, plus any non-fatal warnings
/// (e.g. a bridge wider than a tiny lowercase island).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextOutlines {
    pub loops: Vec<TextLoop>,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Font discovery and caching
// ---------------------------------------------------------------------------

static FONT_CACHE: OnceLock<Mutex<BTreeMap<String, Arc<Vec<u8>>>>> = OnceLock::new();
static EXTRA_FONT_DIRS: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();

fn font_cache() -> &'static Mutex<BTreeMap<String, Arc<Vec<u8>>>> {
    FONT_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn extra_font_dirs() -> &'static Mutex<Vec<PathBuf>> {
    EXTRA_FONT_DIRS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Register additional `fonts/` directories (e.g. from the active project workspace, highest priority).
pub fn set_extra_font_dirs(dirs: Vec<PathBuf>) {
    if let Ok(mut guard) = extra_font_dirs().lock()
        && *guard != dirs
    {
        *guard = dirs;
        if let Ok(mut cache) = font_cache().lock() {
            cache.clear();
        }
    }
}

fn search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_dir = |dir: PathBuf| {
        if dir.is_dir() && !dirs.iter().any(|existing| existing == &dir) {
            dirs.push(dir);
        }
    };
    // 0. Extra registered `fonts/` directories (active project workspace)
    if let Ok(extra) = extra_font_dirs().lock() {
        for dir in extra.iter() {
            push_dir(dir.clone());
        }
    }
    // 1. Project / working-directory `fonts/`
    push_dir(PathBuf::from("fonts"));
    // 2. Program-adjacent `fonts/` (never OS system font folders, matching D378)
    let mut has_program_fonts = false;
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        let adjacent = parent.join("fonts");
        if adjacent.is_dir() {
            has_program_fonts = true;
            push_dir(adjacent);
        } else if let Some(grand) = parent.parent().and_then(Path::parent) {
            // Dev/release binary inside `target/<profile>/`: check workspace `fonts/`
            push_dir(grand.join("fonts"));
        }
    }
    // 3. Dev workspace fallback (`crates/datum-sketch/../../fonts`)
    if !has_program_fonts && let Some(root) = Path::new(env!("CARGO_MANIFEST_DIR")).parent().and_then(Path::parent) {
        push_dir(root.join("fonts"));
    }
    dirs
}

/// Deterministic list of font names (file stems) available in `fonts/` directories.
pub fn available_fonts() -> Vec<String> {
    let mut seen = BTreeMap::<String, String>::new();
    for dir in search_dirs() {
        let mut files = Vec::new();
        collect_font_files(&dir, &mut files);
        for path in files {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                let key = stem.to_ascii_lowercase();
                seen.entry(key).or_insert_with(|| stem.to_string());
            }
        }
    }
    seen.into_values().collect()
}

/// Chooses an available regular-weight font for a new sketch text block.
pub fn default_font() -> Option<String> {
    let fonts = available_fonts();
    for name in &fonts {
        if let Ok(bytes) = load_font_bytes(name)
            && let Ok(face) = Face::parse(&bytes, 0)
            && !face.is_bold()
            && face.weight().to_number() < 700
        {
            return Some(name.clone());
        }
    }
    fonts.into_iter().next()
}

fn collect_font_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        if p.is_dir() {
            collect_font_files(&p, out);
        } else if let Some(ext) = p.extension().and_then(|e| e.to_str())
            && matches!(ext.to_ascii_lowercase().as_str(), "ttf" | "otf")
        {
            out.push(p);
        }
    }
}

fn face_family_and_style(bytes: &[u8]) -> Option<(String, String)> {
    let face = Face::parse(bytes, 0).ok()?;
    let mut family = None;
    let mut style = None;
    for name in face.names() {
        if !name.is_unicode() {
            continue;
        }
        if name.name_id == name_id::FAMILY && family.is_none() {
            family = name.to_string();
        } else if name.name_id == name_id::SUBFAMILY && style.is_none() {
            style = name.to_string();
        }
    }
    Some((family?, style.unwrap_or_default()))
}

fn is_regular_style(style: &str) -> bool {
    let s = style.trim().to_ascii_lowercase();
    s.is_empty() || s == "regular" || s == "normal" || s == "book" || s == "roman"
}

/// Locate and load a TrueType/OpenType font from `fonts/` directories by file name, stem or family name.
/// If `font_name` is empty or not found, falls back to the first available font in `fonts/`.
pub fn load_font_bytes(font_name: &str) -> Result<Arc<Vec<u8>>, String> {
    let key = font_name.trim().to_ascii_lowercase();
    if !key.is_empty()
        && let Ok(cache) = font_cache().lock()
        && let Some(bytes) = cache.get(&key)
    {
        return Ok(Arc::clone(bytes));
    }

    // Direct file path
    if !key.is_empty() {
        let direct = Path::new(font_name.trim());
        if direct.is_file() {
            let data = std::fs::read(direct).map_err(|e| format!("cannot read font '{}': {e}", direct.display()))?;
            Face::parse(&data, 0).map_err(|e| format!("invalid font '{}': {e}", direct.display()))?;
            let arc = Arc::new(data);
            if let Ok(mut cache) = font_cache().lock() {
                cache.insert(key, Arc::clone(&arc));
            }
            return Ok(arc);
        }
    }

    let mut fallback_match: Option<Arc<Vec<u8>>> = None;
    let mut first_available: Option<Arc<Vec<u8>>> = None;

    for dir in search_dirs() {
        if !dir.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        collect_font_files(&dir, &mut files);
        for path in files {
            if !key.is_empty() {
                // Fast check by file name or stem first
                let fname_match = path.file_name().and_then(|s| s.to_str()).is_some_and(|s| s.eq_ignore_ascii_case(font_name.trim()));
                let stem_match = path.file_stem().and_then(|s| s.to_str()).is_some_and(|s| s.eq_ignore_ascii_case(font_name.trim()));

                if (fname_match || stem_match)
                    && let Ok(data) = std::fs::read(&path)
                    && Face::parse(&data, 0).is_ok()
                {
                    let arc = Arc::new(data);
                    if let Ok(mut cache) = font_cache().lock() {
                        cache.insert(key, Arc::clone(&arc));
                    }
                    return Ok(arc);
                }
            }
            if first_available.is_none()
                && let Ok(data) = std::fs::read(&path)
                && Face::parse(&data, 0).is_ok()
            {
                first_available = Some(Arc::new(data));
            }
        }
    }

    // Second pass: match by TTF family name table
    if !key.is_empty() {
        for dir in search_dirs() {
            if !dir.is_dir() {
                continue;
            }
            let mut files = Vec::new();
            collect_font_files(&dir, &mut files);
            for path in files {
                let Ok(data) = std::fs::read(&path) else { continue };
                let Some((family, style)) = face_family_and_style(&data) else { continue };
                if family.trim().eq_ignore_ascii_case(font_name.trim()) {
                    let arc = Arc::new(data);
                    if is_regular_style(&style) {
                        if let Ok(mut cache) = font_cache().lock() {
                            cache.insert(key, Arc::clone(&arc));
                        }
                        return Ok(arc);
                    }
                    if fallback_match.is_none() {
                        fallback_match = Some(arc);
                    }
                }
            }
        }
    }

    if let Some(arc) = fallback_match.or(first_available) {
        if !key.is_empty()
            && let Ok(mut cache) = font_cache().lock()
        {
            cache.insert(key, Arc::clone(&arc));
        }
        return Ok(arc);
    }

    Err("no fonts found in fonts/".to_string())
}

// ---------------------------------------------------------------------------
// Glyph outline extraction
// ---------------------------------------------------------------------------

struct GlyphCollector {
    scale: f64,
    offset: Vec2,
    loops: Vec<TextLoop>,
    current: TextLoop,
    start: Vec2,
    pos: Vec2,
    open: bool,
}

impl GlyphCollector {
    fn new(scale: f64, offset: Vec2) -> Self {
        Self { scale, offset, loops: Vec::new(), current: Vec::new(), start: Vec2::new(0.0, 0.0), pos: Vec2::new(0.0, 0.0), open: false }
    }

    fn pt(&self, x: f32, y: f32) -> Vec2 {
        Vec2::new(self.offset.x + f64::from(x) * self.scale, self.offset.y + f64::from(y) * self.scale)
    }

    fn finish_loop(&mut self) {
        if self.open && !self.current.is_empty() {
            if libm::hypot(self.pos.x - self.start.x, self.pos.y - self.start.y) > 1e-7 {
                self.current.push(CurveSeg::Line(self.pos, self.start));
            }
            if !self.current.is_empty() {
                self.loops.push(std::mem::take(&mut self.current));
            }
        }
        self.current.clear();
        self.open = false;
    }
}

impl OutlineBuilder for GlyphCollector {
    fn move_to(&mut self, x: f32, y: f32) {
        self.finish_loop();
        let p = self.pt(x, y);
        self.start = p;
        self.pos = p;
        self.open = true;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.pt(x, y);
        if libm::hypot(p.x - self.pos.x, p.y - self.pos.y) > 1e-7 {
            self.current.push(CurveSeg::Line(self.pos, p));
            self.pos = p;
        }
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let c = self.pt(x1, y1);
        let p = self.pt(x, y);
        if libm::hypot(p.x - self.pos.x, p.y - self.pos.y) > 1e-7 || libm::hypot(c.x - self.pos.x, c.y - self.pos.y) > 1e-7 {
            self.current.push(CurveSeg::Quad(self.pos, c, p));
            self.pos = p;
        }
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let c1 = self.pt(x1, y1);
        let c2 = self.pt(x2, y2);
        let p = self.pt(x, y);
        if libm::hypot(p.x - self.pos.x, p.y - self.pos.y) > 1e-7 {
            self.current.push(CurveSeg::Cubic(self.pos, c1, c2, p));
            self.pos = p;
        }
    }

    fn close(&mut self) {
        self.finish_loop();
    }
}

fn cap_height_units(face: &Face<'_>) -> f64 {
    if let Some(ch) = face.capital_height()
        && ch > 0
    {
        return f64::from(ch);
    }
    for ch in ['H', 'Н', 'I', 'M'] {
        if let Some(gid) = face.glyph_index(ch)
            && let Some(bb) = face.glyph_bounding_box(gid)
            && bb.y_max > 0
        {
            return f64::from(bb.y_max);
        }
    }
    f64::from(face.units_per_em()) * 0.7
}

fn kerning_units(face: &Face<'_>, prev: GlyphId, next: GlyphId) -> f64 {
    let Some(kern) = face.tables().kern else { return 0.0 };
    for sub in kern.subtables {
        if sub.horizontal
            && !sub.variable
            && let Some(k) = sub.glyphs_kerning(prev, next)
        {
            return f64::from(k);
        }
    }
    0.0
}

/// Extract exact outlines for a `Text` placed at `anchor` (already solved).
/// If `bridge_width` is `Some(w)` with `w > 0`, falling islands are analytically connected
/// to the outer sheet with bridges of width `w`.
pub fn text_outlines(text: &Text, anchor: Vec2) -> Result<TextOutlines, String> {
    text_outlines_with_options(text, anchor, true)
}

/// Same as [`text_outlines`], allowing bridges to be explicitly enabled or disabled
/// (e.g. disabled for engraving/hatching export).
pub fn text_outlines_with_options(text: &Text, anchor: Vec2, apply_bridges: bool) -> Result<TextOutlines, String> {
    let height = text.height.value().ok_or_else(|| "text height is not resolved".to_string())?;
    if !height.is_finite() || height <= 0.0 {
        return Err(format!("text height must be > 0, got {height}"));
    }
    let angle_deg = text.angle.value().ok_or_else(|| "text angle is not resolved".to_string())?;
    let line_spacing = text.line_spacing.value().ok_or_else(|| "text line_spacing is not resolved".to_string())?;
    if !line_spacing.is_finite() || line_spacing <= 0.0 {
        return Err(format!("text line_spacing must be > 0, got {line_spacing}"));
    }
    let bridge_width = if apply_bridges {
        match &text.bridge_width {
            Some(n) => {
                let w = n.value().ok_or_else(|| "text bridge_width is not resolved".to_string())?;
                if !w.is_finite() || w < 0.0 {
                    return Err(format!("text bridge_width must be >= 0, got {w}"));
                }
                if w > 0.0 { Some(w) } else { None }
            }
            None => None,
        }
    } else {
        None
    };

    let bytes = load_font_bytes(&text.font)?;
    let face = Face::parse(&bytes, 0).map_err(|e| format!("invalid font '{}': {e}", text.font))?;
    text_outlines_with_face(
        &face,
        &text.text,
        height,
        angle_deg,
        text.align,
        text.valign,
        line_spacing,
        bridge_width,
        text.bridge_count.clamp(1, 4),
        anchor,
    )
}

/// Lower-level outline builder taking a parsed `ttf_parser::Face` (handy for unit tests).
#[allow(clippy::too_many_arguments)]
pub fn text_outlines_with_face(
    face: &Face<'_>,
    content: &str,
    height_mm: f64,
    angle_deg: f64,
    align: TextAlign,
    valign: TextVAlign,
    line_spacing: f64,
    bridge_width: Option<f64>,
    bridge_count: u8,
    anchor: Vec2,
) -> Result<TextOutlines, String> {
    let cap_u = cap_height_units(face);
    let scale = height_mm / cap_u;
    let line_step = height_mm * line_spacing;

    let raw_lines: Vec<&str> = content.split('\n').collect();
    let n_lines = raw_lines.len();

    // Measure advance width of each line for horizontal alignment.
    let mut line_widths = Vec::with_capacity(n_lines);
    for line in &raw_lines {
        let mut x = 0.0;
        let mut prev: Option<GlyphId> = None;
        for ch in line.chars() {
            if let Some(gid) = face.glyph_index(ch) {
                if let Some(p) = prev {
                    x += kerning_units(face, p, gid) * scale;
                }
                let adv = face.glyph_hor_advance(gid).unwrap_or(0);
                x += f64::from(adv) * scale;
                prev = Some(gid);
            }
        }
        line_widths.push(x);
    }

    // Total vertical block height from last line baseline (0) to first line cap top:
    // line 0 baseline is at y0, line k baseline is at y0 - k * line_step.
    let total_height = if n_lines == 0 { 0.0 } else { height_mm + (n_lines - 1) as f64 * line_step };
    let y0 = match valign {
        TextVAlign::Baseline => 0.0,
        TextVAlign::Bottom => (n_lines.saturating_sub(1)) as f64 * line_step,
        TextVAlign::Middle => total_height * 0.5 - height_mm,
        TextVAlign::Top => -height_mm,
    };

    let mut all_loops: Vec<TextLoop> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    for (line_idx, line) in raw_lines.iter().enumerate() {
        let lw = line_widths[line_idx];
        let x0 = match align {
            TextAlign::Left => 0.0,
            TextAlign::Center => -lw * 0.5,
            TextAlign::Right => -lw,
        };
        let baseline_y = y0 - line_idx as f64 * line_step;

        let mut pen_x = x0;
        let mut prev: Option<GlyphId> = None;
        for ch in line.chars() {
            let Some(gid) = face.glyph_index(ch) else { continue };
            if let Some(p) = prev {
                pen_x += kerning_units(face, p, gid) * scale;
            }
            let mut collector = GlyphCollector::new(scale, Vec2::new(pen_x, baseline_y));
            face.outline_glyph(gid, &mut collector);
            collector.finish_loop();

            let mut glyph_loops = collector.loops;
            if let Some(w) = bridge_width
                && !glyph_loops.is_empty()
            {
                let (bridged, glyph_warns) = apply_stencil_bridges(glyph_loops, w, bridge_count.clamp(1, 4), ch);
                glyph_loops = bridged;
                warnings.extend(glyph_warns);
            }
            all_loops.extend(glyph_loops);

            let adv = face.glyph_hor_advance(gid).unwrap_or(0);
            pen_x += f64::from(adv) * scale;
            prev = Some(gid);
        }
    }

    // Apply rotation around (0, 0) and translation to `anchor`.
    let rad = angle_deg.to_radians();
    let (s, c) = (libm::sin(rad), libm::cos(rad));
    let transform = |p: Vec2| {
        if angle_deg == 0.0 {
            Vec2::new(anchor.x + p.x, anchor.y + p.y)
        } else {
            Vec2::new(anchor.x + p.x * c - p.y * s, anchor.y + p.x * s + p.y * c)
        }
    };
    for lp in &mut all_loops {
        for seg in lp.iter_mut() {
            *seg = seg.map_points(transform);
        }
    }

    Ok(TextOutlines { loops: all_loops, warnings })
}

// ---------------------------------------------------------------------------
// 2D polygon helpers (flatten, signed area, point-in-polygon, containment)
// ---------------------------------------------------------------------------

const FLATTEN_STEPS: usize = 16;

fn flatten_loop(lp: &[CurveSeg], steps: usize) -> Vec<Vec2> {
    let mut pts = Vec::with_capacity(lp.len() * 4);
    for seg in lp {
        seg.flatten_into(steps, &mut pts);
    }
    pts
}

fn poly_signed_area(pts: &[Vec2]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        sum += a.x * b.y - b.x * a.y;
    }
    0.5 * sum
}

fn poly_bbox(pts: &[Vec2]) -> (Vec2, Vec2) {
    let mut lo = Vec2::new(f64::INFINITY, f64::INFINITY);
    let mut hi = Vec2::new(f64::NEG_INFINITY, f64::NEG_INFINITY);
    for &p in pts {
        lo.x = lo.x.min(p.x);
        lo.y = lo.y.min(p.y);
        hi.x = hi.x.max(p.x);
        hi.y = hi.y.max(p.y);
    }
    (lo, hi)
}

/// Even-odd point-in-polygon test.
fn point_in_poly(p: Vec2, poly: &[Vec2]) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let a = poly[i];
        let b = poly[j];
        if (a.y > p.y) != (b.y > p.y) {
            let x_cross = a.x + (p.y - a.y) * (b.x - a.x) / (b.y - a.y);
            if p.x < x_cross {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

/// Even-odd point-in-region test against a set of closed loops (the cutout region C).
fn point_in_region(p: Vec2, polys: &[Vec<Vec2>]) -> bool {
    let mut count = 0usize;
    for poly in polys {
        if point_in_poly(p, poly) {
            count += 1;
        }
    }
    count % 2 == 1
}

/// Compute nesting depth for each loop (number of other loops containing it).
pub fn loop_depths(loops: &[TextLoop]) -> Vec<usize> {
    let polys: Vec<Vec<Vec2>> = loops.iter().map(|l| flatten_loop(l, FLATTEN_STEPS)).collect();
    let areas: Vec<f64> = polys.iter().map(|p| poly_signed_area(p).abs()).collect();
    let mut depths = vec![0usize; loops.len()];
    for i in 0..loops.len() {
        let Some(&sample) = polys[i].first() else { continue };
        let mut d = 0usize;
        for j in 0..loops.len() {
            if i != j && areas[j] > areas[i] && point_in_poly(sample, &polys[j]) {
                d += 1;
            }
        }
        depths[i] = d;
    }
    depths
}

fn dist_point_to_segment(p: Vec2, a: Vec2, b: Vec2) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len2 = dx * dx + dy * dy;
    if len2 < 1e-18 {
        return libm::hypot(p.x - a.x, p.y - a.y);
    }
    let t = (((p.x - a.x) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0);
    libm::hypot(p.x - (a.x + t * dx), p.y - (a.y + t * dy))
}

fn dist_point_to_poly(p: Vec2, poly: &[Vec2]) -> f64 {
    let n = poly.len();
    let mut best = f64::INFINITY;
    for i in 0..n {
        let d = dist_point_to_segment(p, poly[i], poly[(i + 1) % n]);
        if d < best {
            best = d;
        }
    }
    best
}

/// Pick a well-centered point strictly inside `poly`.
fn interior_anchor(poly: &[Vec2]) -> Option<Vec2> {
    if poly.len() < 3 {
        return None;
    }
    let (lo, hi) = poly_bbox(poly);
    let mid = Vec2::new((lo.x + hi.x) * 0.5, (lo.y + hi.y) * 0.5);
    let mut best: Option<(Vec2, f64)> = None;
    if point_in_poly(mid, poly) {
        best = Some((mid, dist_point_to_poly(mid, poly)));
    }
    // Sample a 7x7 grid to handle non-convex islands or find the deepest interior point.
    let grid = 7;
    for iy in 1..grid {
        let y = lo.y + (hi.y - lo.y) * (iy as f64 / grid as f64);
        for ix in 1..grid {
            let x = lo.x + (hi.x - lo.x) * (ix as f64 / grid as f64);
            let p = Vec2::new(x, y);
            if point_in_poly(p, poly) {
                let d = dist_point_to_poly(p, poly);
                if best.is_none_or(|(_, bd)| d > bd) {
                    best = Some((p, d));
                }
            }
        }
    }
    best.map(|(p, _)| p)
}

/// All positive ray parameters `t > 1e-7` where ray `origin + t * dir` crosses `poly`.
fn ray_poly_hits(origin: Vec2, dir: Vec2, poly: &[Vec2]) -> Vec<f64> {
    let n = poly.len();
    let mut hits = Vec::new();
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        let ex = b.x - a.x;
        let ey = b.y - a.y;
        let denom = dir.x * ey - dir.y * ex;
        if denom.abs() < 1e-12 {
            continue;
        }
        let rx = a.x - origin.x;
        let ry = a.y - origin.y;
        let t = (rx * ey - ry * ex) / denom;
        let u = (rx * dir.y - ry * dir.x) / denom;
        if t > 1e-7 && (-1e-7..=1.0 + 1e-7).contains(&u) {
            hits.push(t);
        }
    }
    hits.sort_by(|a, b| a.total_cmp(b));
    // Deduplicate near-vertex double hits
    let mut dedup: Vec<f64> = Vec::with_capacity(hits.len());
    for h in hits {
        if dedup.last().is_none_or(|&prev| (h - prev).abs() > 1e-6) {
            dedup.push(h);
        }
    }
    dedup
}

// ---------------------------------------------------------------------------
// Analytical curve-line intersection & rectangle subtraction (C' = C \ B)
// ---------------------------------------------------------------------------

fn solve_linear(a: f64, b: f64, out: &mut Vec<f64>) {
    // a * t + b = 0
    if a.abs() > 1e-12 {
        let t = -b / a;
        if (0.0..=1.0).contains(&t) {
            out.push(t);
        }
    }
}

fn solve_quadratic(a: f64, b: f64, c: f64, out: &mut Vec<f64>) {
    // a * t^2 + b * t + c = 0
    if a.abs() < 1e-12 {
        solve_linear(b, c, out);
        return;
    }
    let disc = b * b - 4.0 * a * c;
    if disc < -1e-12 {
        return;
    }
    let sd = libm::sqrt(disc.max(0.0));
    let t1 = (-b - sd) / (2.0 * a);
    let t2 = (-b + sd) / (2.0 * a);
    if (-1e-9..=1.0 + 1e-9).contains(&t1) {
        out.push(t1.clamp(0.0, 1.0));
    }
    if (-1e-9..=1.0 + 1e-9).contains(&t2) {
        out.push(t2.clamp(0.0, 1.0));
    }
}

fn solve_cubic_1d(p0: f64, p1: f64, p2: f64, p3: f64, target: f64, out: &mut Vec<f64>) {
    let f = |t: f64| -> f64 {
        let u = 1.0 - t;
        u * u * u * p0 + 3.0 * u * u * t * p1 + 3.0 * u * t * t * p2 + t * t * t * p3 - target
    };
    // Sample 32 sub-intervals and bisect sign changes (deterministic, fast, exact to 1e-12).
    let samples = 32;
    let mut t_prev = 0.0;
    let mut f_prev = f(0.0);
    if f_prev.abs() < 1e-11 {
        out.push(0.0);
    }
    for i in 1..=samples {
        let t_cur = i as f64 / samples as f64;
        let f_cur = f(t_cur);
        if f_cur.abs() < 1e-11 {
            out.push(t_cur);
        } else if (f_prev < 0.0 && f_cur > 0.0) || (f_prev > 0.0 && f_cur < 0.0) {
            let (mut lo, mut hi, mut flo) = (t_prev, t_cur, f_prev);
            for _ in 0..48 {
                let mid = 0.5 * (lo + hi);
                let fm = f(mid);
                if (flo < 0.0 && fm <= 0.0) || (flo > 0.0 && fm >= 0.0) {
                    lo = mid;
                    flo = fm;
                } else {
                    hi = mid;
                }
            }
            out.push(0.5 * (lo + hi));
        }
        t_prev = t_cur;
        f_prev = f_cur;
    }
}

/// Roots `t in [0, 1]` where `coord(seg.eval(t)) == target`.
fn seg_axis_roots(seg: CurveSeg, is_x: bool, target: f64, out: &mut Vec<f64>) {
    let c = |p: Vec2| if is_x { p.x } else { p.y };
    match seg {
        CurveSeg::Line(a, b) => {
            let (p0, p1) = (c(a), c(b));
            solve_linear(p1 - p0, p0 - target, out);
        }
        CurveSeg::Quad(a, b, d) => {
            let (p0, p1, p2) = (c(a), c(b), c(d));
            let qa = p0 - 2.0 * p1 + p2;
            let qb = 2.0 * (p1 - p0);
            let qc = p0 - target;
            solve_quadratic(qa, qb, qc, out);
        }
        CurveSeg::Cubic(a, b, d, e) => {
            solve_cubic_1d(c(a), c(b), c(d), c(e), target, out);
        }
    }
}

/// Ensure outer loops (even depth) are CCW (positive area) and islands (odd depth) are CW (negative area).
fn normalize_orientations(loops: &mut [TextLoop]) {
    let depths = loop_depths(loops);
    for (i, lp) in loops.iter_mut().enumerate() {
        let poly = flatten_loop(lp, FLATTEN_STEPS);
        let area = poly_signed_area(&poly);
        let want_ccw = depths[i].is_multiple_of(2);
        if (want_ccw && area < 0.0) || (!want_ccw && area > 0.0) {
            lp.reverse();
            for seg in lp.iter_mut() {
                *seg = seg.reversed();
            }
        }
    }
}

/// Subtract an axis-aligned rectangle `[x0, x1] x [y0, y1]` (in local coords) from a closed region
/// represented by exact `CurveSeg` loops, returning the exact remaining closed loops.
fn subtract_axis_aligned_rect(loops: &[TextLoop], x0: f64, x1: f64, y0: f64, y1: f64) -> Vec<TextLoop> {
    let mut normalized = loops.to_vec();
    normalize_orientations(&mut normalized);

    let region_polys: Vec<Vec<Vec2>> = normalized.iter().map(|l| flatten_loop(l, FLATTEN_STEPS)).collect();

    let in_rect_strict = |p: Vec2| p.x > x0 + 1e-7 && p.x < x1 - 1e-7 && p.y > y0 + 1e-7 && p.y < y1 - 1e-7;
    let on_rect_boundary = |p: Vec2| {
        let near_x = ((p.x - x0).abs() <= 1e-7 || (p.x - x1).abs() <= 1e-7) && p.y >= y0 - 1e-7 && p.y <= y1 + 1e-7;
        let near_y = ((p.y - y0).abs() <= 1e-7 || (p.y - y1).abs() <= 1e-7) && p.x >= x0 - 1e-7 && p.x <= x1 + 1e-7;
        near_x || near_y
    };

    let mut kept: Vec<CurveSeg> = Vec::new();
    // Collect intersection coordinates along the 4 edges of the rectangle:
    // edge 0 (left, x=x0, going down: y1 -> y0)
    // edge 1 (bottom, y=y0, going right: x0 -> x1)
    // edge 2 (right, x=x1, going up: y0 -> y1)
    // edge 3 (top, y=y1, going left: x1 -> x0)
    // Clockwise orientation of rectangle B means C \ B lies to the LEFT of each kept edge of B!
    let mut left_ys: Vec<f64> = vec![y0, y1];
    let mut right_ys: Vec<f64> = vec![y0, y1];
    let mut bottom_xs: Vec<f64> = vec![x0, x1];
    let mut top_xs: Vec<f64> = vec![x0, x1];

    // 1. Split every segment of dC against the 4 lines of B.
    for lp in &normalized {
        for &seg in lp {
            let mut ts: Vec<f64> = vec![0.0, 1.0];
            let mut roots = Vec::new();

            for &(is_x, val) in &[(true, x0), (true, x1), (false, y0), (false, y1)] {
                roots.clear();
                seg_axis_roots(seg, is_x, val, &mut roots);
                for &t in &roots {
                    let p = seg.eval(t);
                    if is_x {
                        if p.y >= y0 - 1e-6 && p.y <= y1 + 1e-6 {
                            ts.push(t);
                            if (val - x0).abs() < 1e-9 {
                                left_ys.push(p.y.clamp(y0, y1));
                            } else {
                                right_ys.push(p.y.clamp(y0, y1));
                            }
                        }
                    } else if p.x >= x0 - 1e-6 && p.x <= x1 + 1e-6 {
                        ts.push(t);
                        if (val - y0).abs() < 1e-9 {
                            bottom_xs.push(p.x.clamp(x0, x1));
                        } else {
                            top_xs.push(p.x.clamp(x0, x1));
                        }
                    }
                }
            }

            // Also record endpoints of `seg` if they lie directly on B's boundary
            for p in [seg.start(), seg.end()] {
                if (p.x - x0).abs() < 1e-6 && p.y >= y0 - 1e-6 && p.y <= y1 + 1e-6 {
                    left_ys.push(p.y.clamp(y0, y1));
                }
                if (p.x - x1).abs() < 1e-6 && p.y >= y0 - 1e-6 && p.y <= y1 + 1e-6 {
                    right_ys.push(p.y.clamp(y0, y1));
                }
                if (p.y - y0).abs() < 1e-6 && p.x >= x0 - 1e-6 && p.x <= x1 + 1e-6 {
                    bottom_xs.push(p.x.clamp(x0, x1));
                }
                if (p.y - y1).abs() < 1e-6 && p.x >= x0 - 1e-6 && p.x <= x1 + 1e-6 {
                    top_xs.push(p.x.clamp(x0, x1));
                }
            }

            ts.sort_by(|a, b| a.total_cmp(b));
            let mut uniq: Vec<f64> = Vec::with_capacity(ts.len());
            for t in ts {
                if uniq.last().is_none_or(|&prev| (t - prev).abs() > 1e-7) {
                    uniq.push(t);
                }
            }

            for pair in uniq.windows(2) {
                let (t0, t1) = (pair[0], pair[1]);
                if t1 - t0 < 1e-7 {
                    continue;
                }
                let sub = seg.subsegment(t0, t1);
                if sub.approx_len() < 1e-7 {
                    continue;
                }
                let mid = sub.eval(0.5);
                if in_rect_strict(mid) {
                    continue;
                }
                if on_rect_boundary(mid) {
                    // Collinear with B's edge: shift slightly along inward normal (left of CCW boundary)
                    let tan = sub.tangent(0.5);
                    let len = libm::hypot(tan.x, tan.y);
                    if len > 1e-12 {
                        let inward = Vec2::new(-tan.y / len, tan.x / len);
                        let probe = Vec2::new(mid.x + inward.x * 1e-4, mid.y + inward.y * 1e-4);
                        if in_rect_strict(probe) {
                            continue;
                        }
                    }
                }
                kept.push(sub);
            }
        }
    }

    // 2. Keep segments of dB (oriented CW) whose midpoint lies strictly inside C.
    let dedup_sorted = |vals: &mut Vec<f64>| {
        vals.sort_by(|a, b| a.total_cmp(b));
        let mut out: Vec<f64> = Vec::with_capacity(vals.len());
        for &v in vals.iter() {
            if out.last().is_none_or(|&prev| (v - prev).abs() > 1e-6) {
                out.push(v);
            }
        }
        *vals = out;
    };
    dedup_sorted(&mut left_ys);
    dedup_sorted(&mut right_ys);
    dedup_sorted(&mut bottom_xs);
    dedup_sorted(&mut top_xs);

    // Left edge (x = x0), CW direction is UP (ya -> yb), so C\B (-X) is on the LEFT
    for pair in left_ys.windows(2) {
        let (ya, yb) = (pair[0], pair[1]);
        if yb - ya < 1e-6 {
            continue;
        }
        let mid = Vec2::new(x0, 0.5 * (ya + yb));
        if point_in_region(mid, &region_polys) {
            kept.push(CurveSeg::Line(Vec2::new(x0, ya), Vec2::new(x0, yb)));
        }
    }
    // Right edge (x = x1), CW direction is DOWN (yb -> ya), so C\B (+X) is on the LEFT
    for pair in right_ys.windows(2) {
        let (ya, yb) = (pair[0], pair[1]);
        if yb - ya < 1e-6 {
            continue;
        }
        let mid = Vec2::new(x1, 0.5 * (ya + yb));
        if point_in_region(mid, &region_polys) {
            kept.push(CurveSeg::Line(Vec2::new(x1, yb), Vec2::new(x1, ya)));
        }
    }
    // Bottom edge (y = y0), CW direction is LEFT (xb -> xa), so C\B (-Y) is on the LEFT
    for pair in bottom_xs.windows(2) {
        let (xa, xb) = (pair[0], pair[1]);
        if xb - xa < 1e-6 {
            continue;
        }
        let mid = Vec2::new(0.5 * (xa + xb), y0);
        if point_in_region(mid, &region_polys) {
            kept.push(CurveSeg::Line(Vec2::new(xb, y0), Vec2::new(xa, y0)));
        }
    }
    // Top edge (y = y1), CW direction is RIGHT (xa -> xb), so C\B (+Y) is on the LEFT
    for pair in top_xs.windows(2) {
        let (xa, xb) = (pair[0], pair[1]);
        if xb - xa < 1e-6 {
            continue;
        }
        let mid = Vec2::new(0.5 * (xa + xb), y1);
        if point_in_region(mid, &region_polys) {
            kept.push(CurveSeg::Line(Vec2::new(xa, y1), Vec2::new(xb, y1)));
        }
    }

    // 3. Chain kept segments end-to-start into closed loops.
    chain_segments(kept)
}

fn snap_start(seg: CurveSeg, p: Vec2) -> CurveSeg {
    match seg {
        CurveSeg::Line(_, b) => CurveSeg::Line(p, b),
        CurveSeg::Quad(_, c, b) => CurveSeg::Quad(p, c, b),
        CurveSeg::Cubic(_, c1, c2, b) => CurveSeg::Cubic(p, c1, c2, b),
    }
}

fn snap_end(seg: CurveSeg, p: Vec2) -> CurveSeg {
    match seg {
        CurveSeg::Line(a, _) => CurveSeg::Line(a, p),
        CurveSeg::Quad(a, c, _) => CurveSeg::Quad(a, c, p),
        CurveSeg::Cubic(a, c1, c2, _) => CurveSeg::Cubic(a, c1, c2, p),
    }
}

fn chain_segments(segments: Vec<CurveSeg>) -> Vec<TextLoop> {
    let n = segments.len();
    let mut used = vec![false; n];
    let mut loops: Vec<TextLoop> = Vec::new();
    let tol = 5e-4;

    for start_idx in 0..n {
        if used[start_idx] {
            continue;
        }
        used[start_idx] = true;
        let mut lp = vec![segments[start_idx]];
        let loop_start = segments[start_idx].start();
        let mut cur_end = segments[start_idx].end();

        loop {
            if libm::hypot(cur_end.x - loop_start.x, cur_end.y - loop_start.y) <= tol && lp.len() >= 2 {
                // Close watertight
                if let Some(last) = lp.last_mut() {
                    *last = snap_end(*last, loop_start);
                }
                break;
            }
            // Find unused segment whose start is closest to cur_end
            let mut best: Option<(usize, f64)> = None;
            for i in 0..n {
                if used[i] {
                    continue;
                }
                let s = segments[i].start();
                let d = libm::hypot(s.x - cur_end.x, s.y - cur_end.y);
                if d <= tol && best.is_none_or(|(_, bd)| d < bd) {
                    best = Some((i, d));
                }
            }
            let Some((next_idx, _)) = best else {
                break;
            };
            used[next_idx] = true;
            let seg = snap_start(segments[next_idx], cur_end);
            cur_end = seg.end();
            lp.push(seg);
        }

        // Keep only valid closed loops with non-trivial area
        if lp.len() >= 2 {
            let poly = flatten_loop(&lp, 8);
            if poly_signed_area(&poly).abs() > 1e-6 {
                loops.push(lp);
            }
        }
    }
    loops
}

/// Subtract a rotated bridge rectangle defined by `(origin, dir, half_width, y0, y1)` from `loops`.
fn subtract_oriented_bridge(loops: &[TextLoop], origin: Vec2, dir: Vec2, half_width: f64, y0: f64, y1: f64) -> Vec<TextLoop> {
    // Local frame: +Y along `dir`, +X along `perp = (dir.y, -dir.x)` (right-handed: perp x dir = +Z).
    let perp = Vec2::new(dir.y, -dir.x);
    let to_local = |p: Vec2| {
        let dx = p.x - origin.x;
        let dy = p.y - origin.y;
        Vec2::new(dx * perp.x + dy * perp.y, dx * dir.x + dy * dir.y)
    };
    let to_world = |p: Vec2| Vec2::new(origin.x + p.x * perp.x + p.y * dir.x, origin.y + p.x * perp.y + p.y * dir.y);

    let local_loops: Vec<TextLoop> = loops.iter().map(|lp| lp.iter().map(|&s| s.map_points(to_local)).collect()).collect();

    let cut = subtract_axis_aligned_rect(&local_loops, -half_width, half_width, y0, y1);

    cut.into_iter().map(|lp| lp.into_iter().map(|s| s.map_points(to_world)).collect()).collect()
}

// ---------------------------------------------------------------------------
// Stencil bridge placement for a glyph
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct BridgeCandidate {
    dir_idx: usize,
    dir: Vec2,
    y_start: f64,
    y_end: f64,
    score: f64,
    hits_other_island: bool,
    narrow_island: bool,
}

/// Find the starting coordinate `y_start in [0, t_island)` closest to the island's exit wall
/// where the full bridge width `[-half_width, +half_width]` stays strictly inside `island_poly`.
/// This prevents the inner corners of the bridge rectangle from nicking sloping walls (e.g. `A`).
fn safe_bridge_y_start(anchor: Vec2, dir: Vec2, half_width: f64, t_island: f64, island_poly: &[Vec2]) -> f64 {
    let perp = Vec2::new(dir.y, -dir.x);
    let world = |lx: f64, ly: f64| Vec2::new(anchor.x + lx * perp.x + ly * dir.x, anchor.y + lx * perp.y + ly * dir.y);
    let steps = 20;
    for k in 1..=steps {
        let y = t_island * (1.0 - k as f64 / (steps as f64 + 1.0));
        let all_inside = [-1.0, -0.5, 0.0, 0.5, 1.0].iter().all(|&f| point_in_poly(world(f * half_width, y), island_poly));
        if all_inside {
            return y;
        }
    }
    // Fallback when island is narrower than bridge_width everywhere: start near the exit wall.
    (t_island * 0.5).max(0.0)
}

fn bridge_candidates_for_island(island_idx: usize, polys: &[Vec<Vec2>], depths: &[usize], bridge_width: f64) -> Option<(Vec2, Vec<BridgeCandidate>)> {
    let island_poly = &polys[island_idx];
    let anchor = interior_anchor(island_poly)?;
    let island_depth = depths[island_idx];
    let (ilo, ihi) = poly_bbox(island_poly);

    let inv_s2 = 1.0 / libm::sqrt(2.0);
    let dirs = [
        (Vec2::new(0.0, -1.0), true),  // 0: down
        (Vec2::new(0.0, 1.0), true),   // 1: up
        (Vec2::new(-1.0, 0.0), false), // 2: left
        (Vec2::new(1.0, 0.0), false),  // 3: right
        (Vec2::new(inv_s2, -inv_s2), false),
        (Vec2::new(-inv_s2, -inv_s2), false),
        (Vec2::new(inv_s2, inv_s2), false),
        (Vec2::new(-inv_s2, inv_s2), false),
    ];

    let mut cands = Vec::new();

    for (dir_idx, &(dir, is_vertical)) in dirs.iter().enumerate() {
        let island_hits = ray_poly_hits(anchor, dir, island_poly);
        let Some(&t_island) = island_hits.first() else { continue };

        // Collect hits on all outer loops (depth == island_depth - 1) and other islands (depth == island_depth)
        let mut outer_hits = Vec::new();
        let mut other_island_hits = Vec::new();
        for (j, poly) in polys.iter().enumerate() {
            if j == island_idx {
                continue;
            }
            let hits = ray_poly_hits(anchor, dir, poly);
            if depths[j] == island_depth - 1 {
                outer_hits.extend(hits);
            } else if depths[j] == island_depth {
                other_island_hits.extend(hits);
            }
        }
        outer_hits.sort_by(|a, b| a.total_cmp(b));
        other_island_hits.sort_by(|a, b| a.total_cmp(b));

        // First outer hit beyond t_island is the exit into the mainland.
        let Some(&t_mainland) = outer_hits.iter().find(|&&t| t > t_island + 1e-5) else { continue };
        let wall = t_mainland - t_island;

        // Check if another island lies between t_island and t_mainland
        let hits_other_island = other_island_hits.iter().any(|&t| t > t_island + 1e-5 && t < t_mainland - 1e-5);

        // Next re-entry into any outer loop after t_mainland (so we stop cleanly in empty space)
        let next_outer = outer_hits.iter().find(|&&t| t > t_mainland + 1e-4).copied();
        let extra = wall.clamp(0.15, 1.0);
        let y_end = match next_outer {
            Some(t_next) => (t_mainland + extra).min(0.5 * (t_mainland + t_next)),
            None => t_mainland + extra,
        };

        let y_start = safe_bridge_y_start(anchor, dir, bridge_width * 0.5, t_island, island_poly);

        // Measure island span perpendicular to `dir`
        let perp_span = if dir.x.abs() < 1e-6 {
            ihi.x - ilo.x
        } else if dir.y.abs() < 1e-6 {
            ihi.y - ilo.y
        } else {
            (ihi.x - ilo.x).min(ihi.y - ilo.y)
        };
        let narrow_island = perp_span < bridge_width * 1.05;

        let mut score = wall;
        if hits_other_island {
            score += 1000.0;
        }
        if narrow_island {
            score += 50.0;
        }
        if dir_idx >= 4 {
            // Prefer cardinal directions over diagonals
            score += 5.0;
        }
        if is_vertical {
            // Slight aesthetic preference for vertical bridges (O, 0, A, D, o, e)
            score -= 0.05 * wall;
        }

        cands.push(BridgeCandidate { dir_idx, dir, y_start, y_end, score, hits_other_island, narrow_island });
    }

    if cands.is_empty() {
        return None;
    }
    cands.sort_by(|a, b| a.score.total_cmp(&b.score));
    Some((anchor, cands))
}

fn pick_bridges(cands: &[BridgeCandidate], bridge_count: u8) -> Vec<BridgeCandidate> {
    let want = (bridge_count.clamp(1, 4)) as usize;
    if want == 1 || cands.len() <= 1 {
        return cands.first().copied().into_iter().collect();
    }
    let clean_cardinal: Vec<BridgeCandidate> = cands.iter().copied().filter(|c| c.dir_idx < 4 && !c.hits_other_island).collect();
    if clean_cardinal.is_empty() {
        return cands.first().copied().into_iter().collect();
    }
    if want == 2 {
        // Prefer symmetric opposite pairs: Down+Up (0,1), then Left+Right (2,3).
        for (a, b) in [(0, 1), (2, 3)] {
            if let (Some(&ca), Some(&cb)) = (clean_cardinal.iter().find(|c| c.dir_idx == a), clean_cardinal.iter().find(|c| c.dir_idx == b)) {
                return vec![ca, cb];
            }
        }
    }
    clean_cardinal.into_iter().take(want).collect()
}

/// Automatically connect all falling islands (odd nesting depth) of a glyph to the outer sheet
/// with `bridge_count` (`1..=4`) bridges of `bridge_width` millimetres.
pub fn apply_stencil_bridges(mut loops: Vec<TextLoop>, bridge_width: f64, bridge_count: u8, ch: char) -> (Vec<TextLoop>, Vec<String>) {
    let mut warnings = Vec::new();
    let count = bridge_count.clamp(1, 4);

    // Plan bridges for all initial odd-depth islands up front so multi-bridge counts (2, 3, 4)
    // place symmetric bridges before the first bridge merges the island into the outer loop.
    let initial_depths = loop_depths(&loops);
    let initial_polys: Vec<Vec<Vec2>> = loops.iter().map(|l| flatten_loop(l, FLATTEN_STEPS)).collect();
    let mut planned: Vec<(Vec2, BridgeCandidate)> = Vec::new();
    for (idx, &d) in initial_depths.iter().enumerate() {
        if d % 2 == 1
            && let Some((anchor, cands)) = bridge_candidates_for_island(idx, &initial_polys, &initial_depths, bridge_width)
        {
            for cand in pick_bridges(&cands, count) {
                if cand.narrow_island {
                    warnings.push(format!("bridge width {bridge_width:.2} mm exceeds island opening in '{ch}'"));
                }
                planned.push((anchor, cand));
            }
        }
    }

    for (anchor, cand) in planned {
        let next_loops = subtract_oriented_bridge(&loops, anchor, cand.dir, bridge_width * 0.5, cand.y_start, cand.y_end);
        if !next_loops.is_empty() {
            loops = next_loops;
        }
    }

    // Safety pass: ensure no falling island remains (e.g. deeper nesting or unexpected split).
    let max_iters = loops.len() * 2 + 4;
    for _ in 0..max_iters {
        let depths = loop_depths(&loops);
        let island_idx = depths.iter().enumerate().filter(|&(_, &d)| d % 2 == 1).min_by_key(|&(i, &d)| (d, i)).map(|(i, _)| i);
        let Some(idx) = island_idx else {
            break;
        };
        let polys: Vec<Vec<Vec2>> = loops.iter().map(|l| flatten_loop(l, FLATTEN_STEPS)).collect();
        let Some((anchor, cands)) = bridge_candidates_for_island(idx, &polys, &depths, bridge_width) else {
            warnings.push(format!("could not place bridge for island in '{ch}'"));
            break;
        };
        let Some(&cand) = cands.first() else { break };
        let next_loops = subtract_oriented_bridge(&loops, anchor, cand.dir, bridge_width * 0.5, cand.y_start, cand.y_end);
        if next_loops == loops || next_loops.is_empty() {
            warnings.push(format!("bridge subtraction made no progress on '{ch}'"));
            break;
        }
        loops = next_loops;
    }

    (loops, warnings)
}

/// Generate parallel scanline hatch segments filling the even-odd interior of `loops`
/// (e.g. for laser engraving without bridges). `step_mm` is the spacing between hatch lines
/// and `angle_deg` is their angle in degrees.
pub fn hatch_loops(loops: &[TextLoop], step_mm: f64, angle_deg: f64) -> Vec<(Vec2, Vec2)> {
    if loops.is_empty() || !step_mm.is_finite() || step_mm <= 0.0 {
        return Vec::new();
    }
    let step = step_mm.max(0.02);
    let rad = angle_deg.to_radians();
    let (s, c) = (libm::sin(rad), libm::cos(rad));
    // Rotate by -angle so hatch lines become horizontal (y = const)
    let to_hatch = |p: Vec2| Vec2::new(p.x * c + p.y * s, -p.x * s + p.y * c);
    let from_hatch = |x: f64, y: f64| Vec2::new(x * c - y * s, x * s + y * c);

    let polys: Vec<Vec<Vec2>> = loops.iter().map(|lp| flatten_loop(lp, FLATTEN_STEPS).into_iter().map(to_hatch).collect()).collect();
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    for poly in &polys {
        for &p in poly {
            y_min = y_min.min(p.y);
            y_max = y_max.max(p.y);
        }
    }
    if !y_min.is_finite() || !y_max.is_finite() || y_max - y_min < 1e-6 {
        return Vec::new();
    }

    let mut segments = Vec::new();
    let mut xs = Vec::new();
    let mut row = 0usize;
    let mut y = y_min + 0.5 * step;
    while y < y_max {
        xs.clear();
        for poly in &polys {
            let n = poly.len();
            if n < 3 {
                continue;
            }
            for i in 0..n {
                let a = poly[i];
                let b = poly[(i + 1) % n];
                if (a.y > y) != (b.y > y) {
                    let x = a.x + (y - a.y) * (b.x - a.x) / (b.y - a.y);
                    xs.push(x);
                }
            }
        }
        xs.sort_by(|a, b| a.total_cmp(b));
        let mut row_segs: Vec<(Vec2, Vec2)> = Vec::new();
        for &[x0, x1] in xs.as_chunks::<2>().0 {
            if x1 - x0 > 1e-4 {
                row_segs.push((from_hatch(x0, y), from_hatch(x1, y)));
            }
        }
        // Alternate scanline direction (boustrophedon) to minimize laser rapid moves.
        if row % 2 == 1 {
            row_segs.reverse();
            for (a, b) in &mut row_segs {
                std::mem::swap(a, b);
            }
        }
        segments.extend(row_segs);
        row += 1;
        y += step;
    }
    segments
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_watertight(loops: &[TextLoop], label: &str) {
        assert!(!loops.is_empty(), "{label}: expected non-empty loops");
        for (li, lp) in loops.iter().enumerate() {
            assert!(lp.len() >= 2, "{label}: loop {li} has fewer than 2 segments");
            for i in 0..lp.len() {
                let a = lp[i].end();
                let b = lp[(i + 1) % lp.len()].start();
                let d = libm::hypot(a.x - b.x, a.y - b.y);
                assert!(d < 1e-4, "{label}: loop {li} gap {d} between seg {i} and next");
            }
        }
    }

    #[test]
    fn quad_bezier_split_preserves_curve() {
        let q = CurveSeg::Quad(Vec2::new(0.0, 0.0), Vec2::new(5.0, 10.0), Vec2::new(10.0, 0.0));
        let (left, right) = q.split_at(0.3);
        for i in 0..=10 {
            let u = i as f64 / 10.0;
            let p1 = q.eval(0.3 * u);
            let p2 = left.eval(u);
            assert!(libm::hypot(p1.x - p2.x, p1.y - p2.y) < 1e-12);
            let p3 = q.eval(0.3 + 0.7 * u);
            let p4 = right.eval(u);
            assert!(libm::hypot(p3.x - p4.x, p3.y - p4.y) < 1e-12);
        }
    }

    #[test]
    fn ring_with_quad_arcs_gets_bridged_into_one_loop() {
        // Outer square-with-curved-sides (CCW) and inner curved island (CW)
        let outer = vec![
            CurveSeg::Quad(Vec2::new(0.0, 0.0), Vec2::new(5.0, -2.0), Vec2::new(10.0, 0.0)),
            CurveSeg::Line(Vec2::new(10.0, 0.0), Vec2::new(10.0, 10.0)),
            CurveSeg::Quad(Vec2::new(10.0, 10.0), Vec2::new(5.0, 12.0), Vec2::new(0.0, 10.0)),
            CurveSeg::Line(Vec2::new(0.0, 10.0), Vec2::new(0.0, 0.0)),
        ];
        let inner = vec![
            CurveSeg::Line(Vec2::new(3.0, 3.0), Vec2::new(3.0, 7.0)),
            CurveSeg::Quad(Vec2::new(3.0, 7.0), Vec2::new(5.0, 8.0), Vec2::new(7.0, 7.0)),
            CurveSeg::Line(Vec2::new(7.0, 7.0), Vec2::new(7.0, 3.0)),
            CurveSeg::Quad(Vec2::new(7.0, 3.0), Vec2::new(5.0, 2.0), Vec2::new(3.0, 3.0)),
        ];
        let loops = vec![outer, inner];
        assert_eq!(loop_depths(&loops), vec![0, 1]);

        let (bridged, warns) = apply_stencil_bridges(loops, 1.2, 1, 'O');
        assert!(warns.is_empty(), "unexpected warnings: {warns:?}");
        assert_eq!(bridged.len(), 1, "expected 1 merged loop, got {}", bridged.len());
        assert_eq!(loop_depths(&bridged), vec![0]);
        assert_watertight(&bridged, "ring");
        assert!(bridged[0].iter().any(|s| matches!(s, CurveSeg::Quad(..))), "expected exact Quad splines preserved");
    }

    fn test_font() -> Option<Arc<Vec<u8>>> {
        load_font_bytes("GOST2.304-81TypeB-Regular").ok()
    }

    #[test]
    fn available_fonts_lists_bundled_fonts_only() {
        let list = available_fonts();
        assert!(list.iter().any(|f| f.eq_ignore_ascii_case("GOST2.304-81TypeB-Regular")), "bundled GOST font missing: {list:?}");
    }

    #[test]
    fn stencil_bridges_eliminate_all_islands() {
        let Some(bytes) = test_font() else {
            return;
        };
        let Ok(face) = Face::parse(&bytes, 0) else {
            return;
        };
        let samples = "КОМАНДА ГОДА 2026 Комплекс отелей VALO ВБФЯЮР80694ABDOQPRabdegopq";
        for ch in samples.chars() {
            if ch.is_whitespace() {
                continue;
            }
            let Ok(out) = text_outlines_with_face(
                &face,
                &ch.to_string(),
                10.0,
                0.0,
                TextAlign::Left,
                TextVAlign::Baseline,
                1.35,
                Some(1.0),
                1,
                Vec2::new(0.0, 0.0),
            ) else {
                continue;
            };
            let depths = loop_depths(&out.loops);
            let remaining_islands = depths.iter().filter(|&&d| d % 2 == 1).count();
            assert_eq!(
                remaining_islands, 0,
                "char '{ch}': {remaining_islands} falling islands remained (depths={depths:?}, warns={:?})",
                out.warnings
            );
            assert_watertight(&out.loops, &format!("'{ch}'"));
        }
    }

    #[test]
    fn valo_plaque_text_with_bridges() {
        let Some(bytes) = test_font() else {
            return;
        };
        let Ok(face) = Face::parse(&bytes, 0) else {
            return;
        };
        let lines = [("КОМАНДА ГОДА", 4.5, 1.0), ("2026", 4.5, 1.0), ("Комплекс отелей VALO", 2.8, 0.6)];
        for (s, h, bw) in lines {
            let out = text_outlines_with_face(&face, s, h, 0.0, TextAlign::Center, TextVAlign::Middle, 1.35, Some(bw), 1, Vec2::new(27.5, 19.0));
            assert!(out.is_ok(), "failed for '{s}': {out:?}");
            let out = out.unwrap_or_default();
            let depths = loop_depths(&out.loops);
            let islands = depths.iter().filter(|&&d| d % 2 == 1).count();
            assert_eq!(islands, 0, "line '{s}': {islands} islands remained");
            assert_watertight(&out.loops, s);
            assert!(out.loops.iter().flatten().any(|seg| matches!(seg, CurveSeg::Quad(..))), "line '{s}' should contain exact quadratic splines");
        }
    }

    #[test]
    fn letter_a_has_no_leg_notch_and_o_supports_multi_bridges() {
        let Some(bytes) = test_font() else {
            return;
        };
        let Ok(face) = Face::parse(&bytes, 0) else {
            return;
        };
        // Letter 'А' (Cyrillic) and 'A' (Latin): 1 bottom bridge must merge into 1 watertight loop without islands.
        for ch in ["А", "A"] {
            let bridged =
                text_outlines_with_face(&face, ch, 10.0, 0.0, TextAlign::Center, TextVAlign::Middle, 1.35, Some(1.0), 1, Vec2::new(0.0, 0.0))
                    .unwrap_or_default();
            assert_eq!(bridged.loops.len(), 1, "'{ch}' should merge into 1 loop");
            assert_eq!(loop_depths(&bridged.loops), vec![0]);
            assert_watertight(&bridged.loops, ch);
        }
        // Letter 'О' with 2 bridges -> 2 halves; with 4 bridges -> 4 quadrants, all watertight with splines.
        for (count, expected_loops) in [(2u8, 2usize), (4u8, 4usize)] {
            let out =
                text_outlines_with_face(&face, "О", 10.0, 0.0, TextAlign::Center, TextVAlign::Middle, 1.35, Some(1.0), count, Vec2::new(0.0, 0.0))
                    .unwrap_or_default();
            assert_eq!(out.loops.len(), expected_loops, "О with {count} bridges should split into {expected_loops} loops");
            assert!(loop_depths(&out.loops).iter().all(|&d| d == 0));
            assert_watertight(&out.loops, &format!("О x{count}"));
            assert!(out.loops.iter().flatten().any(|s| matches!(s, CurveSeg::Quad(..))));
        }
    }
}
