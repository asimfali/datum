//! Drawing fonts and deterministic text metrics (D378).
//!
//! Fonts are loaded strictly from `fonts/` directories (project then program, never OS system
//! fonts). Text height `h` in millimetres follows GOST 2.304-81: it is calibrated to the font's
//! capital letter height (`CapHeight`), not its `em` square.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ttf_parser::{Face, GlyphId, OutlineBuilder, name_id};

/// Standard text heights `h` in millimetres by GOST 2.304-81.
pub const GOST_HEIGHTS_MM: &[f64] = &[2.5, 3.5, 5.0, 7.0, 10.0, 14.0, 20.0];

/// Default bundled GOST 2.304-81 Type B regular font file name.
pub const DEFAULT_REGULAR_FILE: &str = "GOST2.304-81TypeB-Regular.ttf";

/// Default bundled GOST 2.304-81 Type B slanted font file name.
pub const DEFAULT_SLANTED_FILE: &str = "GOST2.304-81TypeB-Slanted.ttf";

/// Default bundled GOST 2.304-81 Type B family name.
pub const DEFAULT_FONT_FAMILY: &str = "GOST 2.304-81 Type B";

/// Font slant (upright vs true slanted drawing face).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Slant {
    #[default]
    Regular,
    Slanted,
}

fn default_width_factor() -> f64 {
    1.0
}

/// Drawing text style in millimetres (D378).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TextStyle {
    /// Family name (e.g. `"GOST 2.304-81 Type B"`) or font file name.
    pub font: String,
    /// Upright (`regular`) or slanted (`slanted`) face.
    #[serde(default)]
    pub slant: Slant,
    /// Select the bold face of the font family.
    #[serde(default)]
    pub bold: bool,
    /// Capital letter height `h` in millimetres (GOST 2.304-81).
    pub height_mm: f64,
    /// Horizontal width factor (compression), `1.0` = uncompressed.
    #[serde(default = "default_width_factor")]
    pub width_factor: f64,
    /// Optional lower bound for automatic horizontal compression in table cells / title blocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_width_factor: Option<f64>,
    /// Counter-clockwise rotation angle in degrees.
    #[serde(default)]
    pub angle_deg: f64,
}

impl TextStyle {
    /// Slanted GOST 2.304-81 Type B style at `height_mm`.
    pub fn gost(height_mm: f64) -> Self {
        Self {
            font: DEFAULT_FONT_FAMILY.to_string(),
            slant: Slant::Slanted,
            bold: false,
            height_mm,
            width_factor: 1.0,
            min_width_factor: None,
            angle_deg: 0.0,
        }
    }

    /// Upright GOST 2.304-81 Type B style at `height_mm`.
    pub fn gost_regular(height_mm: f64) -> Self {
        Self { slant: Slant::Regular, ..Self::gost(height_mm) }
    }

    pub fn with_width_factor(mut self, width_factor: f64) -> Self {
        self.width_factor = width_factor;
        self
    }

    pub fn with_min_width_factor(mut self, min_width_factor: f64) -> Self {
        self.min_width_factor = Some(min_width_factor);
        self
    }

    pub fn with_angle_deg(mut self, angle_deg: f64) -> Self {
        self.angle_deg = angle_deg;
        self
    }

    /// Checks that numeric parameters are finite and in valid ranges.
    pub fn validate(&self) -> Result<(), FontError> {
        if self.font.trim().is_empty() {
            return Err(FontError::InvalidStyle("font name must not be empty".to_string()));
        }
        if !self.height_mm.is_finite() || self.height_mm <= 0.0 {
            return Err(FontError::InvalidStyle(format!("height_mm must be finite and > 0, got {}", self.height_mm)));
        }
        if !self.width_factor.is_finite() || self.width_factor <= 0.0 {
            return Err(FontError::InvalidStyle(format!("width_factor must be finite and > 0, got {}", self.width_factor)));
        }
        if let Some(min_wf) = self.min_width_factor
            && (!min_wf.is_finite() || min_wf <= 0.0 || min_wf > self.width_factor)
        {
            return Err(FontError::InvalidStyle(format!("min_width_factor must be finite and in (0, {}], got {min_wf}", self.width_factor)));
        }
        if !self.angle_deg.is_finite() {
            return Err(FontError::InvalidStyle(format!("angle_deg must be finite, got {}", self.angle_deg)));
        }
        Ok(())
    }
}

/// Deterministic `blake3` digest of a font file's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FontHash(pub [u8; 32]);

impl FontHash {
    pub fn of(bytes: &[u8]) -> Self {
        Self(*blake3::hash(bytes).as_bytes())
    }

    pub fn to_hex(self) -> String {
        let mut out = String::with_capacity(64);
        for b in self.0 {
            use std::fmt::Write;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }
}

/// Errors produced when loading, resolving or measuring fonts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontError {
    Io { path: PathBuf, message: String },
    InvalidFont { path: PathBuf, message: String },
    InvalidMetrics { path: PathBuf, message: String },
    NotFound { font: String, slant: Slant },
    InvalidStyle(String),
}

impl fmt::Display for FontError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, message } => write!(f, "{}: {message}", path.display()),
            Self::InvalidFont { path, message } => write!(f, "{}: invalid font: {message}", path.display()),
            Self::InvalidMetrics { path, message } => write!(f, "{}: invalid font metrics: {message}", path.display()),
            Self::NotFound { font, slant } => write!(f, "font not found: '{font}' ({slant:?})"),
            Self::InvalidStyle(msg) => write!(f, "invalid text style: {msg}"),
        }
    }
}

impl std::error::Error for FontError {}

/// Vertical metrics of a font face in font units, with `CapHeight` calibration for GOST 2.304-81.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FontMetrics {
    pub units_per_em: u16,
    /// Capital letter height in font units (`OS/2` `sCapHeight` or measured uppercase glyph).
    pub cap_height: u16,
    pub ascender: i16,
    pub descender: i16,
    pub line_gap: i16,
}

impl FontMetrics {
    /// Millimetres per font unit so that capital letters have exact height `height_mm`.
    pub fn scale_for_height(&self, height_mm: f64) -> f64 {
        height_mm / f64::from(self.cap_height)
    }

    /// The `em`-square size in millimetres that yields capital letter height `height_mm`.
    pub fn em_size_mm(&self, height_mm: f64) -> f64 {
        self.scale_for_height(height_mm) * f64::from(self.units_per_em)
    }

    /// Ascender above baseline in millimetres for capital height `height_mm`.
    pub fn ascender_mm(&self, height_mm: f64) -> f64 {
        self.scale_for_height(height_mm) * f64::from(self.ascender)
    }

    /// Descender below baseline (typically negative) in millimetres for capital height `height_mm`.
    pub fn descender_mm(&self, height_mm: f64) -> f64 {
        self.scale_for_height(height_mm) * f64::from(self.descender)
    }

    /// Typographic line height in millimetres for capital height `height_mm`.
    pub fn line_height_mm(&self, height_mm: f64) -> f64 {
        let span = i32::from(self.ascender) - i32::from(self.descender) + i32::from(self.line_gap);
        self.scale_for_height(height_mm) * f64::from(span)
    }
}

/// Result of fitting text into a maximum horizontal width with optional auto-compression.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FitResult {
    /// Chosen horizontal width factor (clamped to `[min_width_factor, width_factor]`).
    pub width_factor: f64,
    /// Measured string width in millimetres at `width_factor`.
    pub width_mm: f64,
    /// Whether the text fits within `max_width_mm` without violating `min_width_factor`.
    pub fits: bool,
}

/// 2D point in millimetres (Y up, baseline at `y = 0`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point2 {
    pub x: f64,
    pub y: f64,
}

/// Vector path segment of a glyph or text outline in millimetres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathSegment {
    MoveTo(Point2),
    LineTo(Point2),
    QuadTo { ctrl: Point2, to: Point2 },
    CurveTo { ctrl1: Point2, ctrl2: Point2, to: Point2 },
    Close,
}

/// Vector outline of a single glyph in millimetres.
#[derive(Clone, Debug, PartialEq)]
pub struct GlyphOutline {
    pub advance_mm: f64,
    pub segments: Vec<PathSegment>,
}

/// Vector outline of a laid-out text run in millimetres (after `width_factor` and `angle_deg`).
#[derive(Clone, Debug, PartialEq)]
pub struct TextOutline {
    pub width_mm: f64,
    pub height_mm: f64,
    pub segments: Vec<PathSegment>,
}

/// A loaded TrueType/OpenType font face with validated bytes and cached metadata.
#[derive(Clone, Debug)]
pub struct FontFace {
    bytes: Arc<[u8]>,
    path: PathBuf,
    file_name: String,
    family_names: Vec<String>,
    postscript_name: Option<String>,
    slant: Slant,
    bold: bool,
    hash: FontHash,
    metrics: FontMetrics,
}

impl FontFace {
    /// Loads and validates a `.ttf`/`.otf` font file from disk.
    pub fn from_file(path: &Path) -> Result<Self, FontError> {
        let bytes = std::fs::read(path).map_err(|e| FontError::Io { path: path.to_path_buf(), message: e.to_string() })?;
        Self::from_bytes(path.to_path_buf(), bytes)
    }

    /// Parses and validates a font face from raw bytes.
    pub fn from_bytes(path: PathBuf, bytes: Vec<u8>) -> Result<Self, FontError> {
        let face = Face::parse(&bytes, 0).map_err(|e| FontError::InvalidFont { path: path.clone(), message: e.to_string() })?;
        let units_per_em = face.units_per_em();
        if units_per_em == 0 {
            return Err(FontError::InvalidMetrics { path, message: "units_per_em is 0".to_string() });
        }
        let cap_height = extract_cap_height(&face)
            .ok_or_else(|| FontError::InvalidMetrics { path: path.clone(), message: "cannot determine positive CapHeight".to_string() })?;
        let metrics = FontMetrics { units_per_em, cap_height, ascender: face.ascender(), descender: face.descender(), line_gap: face.line_gap() };
        let slant = if face.is_italic() || face.is_oblique() || face.italic_angle().abs() > 0.0 { Slant::Slanted } else { Slant::Regular };
        let bold = face.is_bold() || face.weight().to_number() >= 700;
        let family_names = extract_names(&face, &[name_id::TYPOGRAPHIC_FAMILY, name_id::FAMILY]);
        let postscript_name = extract_names(&face, &[name_id::POST_SCRIPT_NAME]).into_iter().next();
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        let hash = FontHash::of(&bytes);

        Ok(Self { bytes: Arc::from(bytes), path, file_name, family_names, postscript_name, slant, bold, hash, metrics })
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    pub fn family_names(&self) -> &[String] {
        &self.family_names
    }

    pub fn postscript_name(&self) -> Option<&str> {
        self.postscript_name.as_deref()
    }

    pub fn slant(&self) -> Slant {
        self.slant
    }

    pub fn hash(&self) -> FontHash {
        self.hash
    }

    pub fn metrics(&self) -> FontMetrics {
        self.metrics
    }

    pub(crate) fn face(&self) -> Option<Face<'_>> {
        Face::parse(&self.bytes, 0).ok()
    }

    /// Whether the font contains a glyph for `ch`.
    pub fn has_glyph(&self, ch: char) -> bool {
        self.face().and_then(|f| f.glyph_index(ch)).is_some()
    }

    /// Returns unique non-control characters in `text` missing from this font, in order of first
    /// appearance.
    pub fn missing_glyphs(&self, text: &str) -> Vec<char> {
        let Some(face) = self.face() else { return Vec::new() };
        let mut seen = BTreeSet::new();
        let mut missing = Vec::new();
        for ch in text.chars() {
            if ch.is_control() {
                continue;
            }
            if face.glyph_index(ch).is_none() && seen.insert(ch) {
                missing.push(ch);
            }
        }
        missing
    }

    /// Deterministic advance width of `text` in millimetres for capital height `height_mm` and
    /// horizontal compression `width_factor`, including horizontal kerning.
    pub fn measure_width_mm(&self, text: &str, height_mm: f64, width_factor: f64) -> f64 {
        (self.advance_units(text) as f64) * self.metrics.scale_for_height(height_mm) * width_factor
    }

    /// Total horizontal advance of `text` in font units (`kern` table pairs included), the
    /// building block of [`Self::measure_width_mm`] and the PDF export.
    pub fn advance_units(&self, text: &str) -> i64 {
        let Some(face) = self.face() else { return 0 };
        for_each_positioned_glyph(&face, text, |_, _| {})
    }

    /// Ink bounds relative to the baseline, in millimetres before the text's rotation.
    pub(crate) fn ink_bounds_mm(&self, text: &str, style: &TextStyle) -> Option<[[f64; 2]; 2]> {
        let face = self.face()?;
        let sy = self.metrics.scale_for_height(style.height_mm);
        let sx = sy * style.width_factor;
        let mut bounds = None::<[[f64; 2]; 2]>;
        for_each_positioned_glyph(&face, text, |gid, x| {
            let Some(bbox) = face.glyph_bounding_box(gid) else { return };
            let min = [((x + i64::from(bbox.x_min)) as f64) * sx, f64::from(bbox.y_min) * sy];
            let max = [((x + i64::from(bbox.x_max)) as f64) * sx, f64::from(bbox.y_max) * sy];
            let [lo, hi] = bounds.get_or_insert([min, max]);
            for axis in 0..2 {
                lo[axis] = lo[axis].min(min[axis]);
                hi[axis] = hi[axis].max(max[axis]);
            }
        });
        bounds
    }

    /// Fits `text` into `max_width_mm`, compressing horizontally from `style.width_factor` down to
    /// `style.min_width_factor` when configured.
    pub fn fit_width(&self, text: &str, style: &TextStyle, max_width_mm: f64) -> Result<FitResult, FontError> {
        style.validate()?;
        if !max_width_mm.is_finite() || max_width_mm < 0.0 {
            return Err(FontError::InvalidStyle(format!("max_width_mm must be finite and >= 0, got {max_width_mm}")));
        }
        let natural = self.measure_width_mm(text, style.height_mm, style.width_factor);
        if natural <= max_width_mm {
            return Ok(FitResult { width_factor: style.width_factor, width_mm: natural, fits: true });
        }
        let Some(min_wf) = style.min_width_factor else {
            return Ok(FitResult { width_factor: style.width_factor, width_mm: natural, fits: false });
        };
        if natural <= 0.0 {
            return Ok(FitResult { width_factor: style.width_factor, width_mm: 0.0, fits: true });
        }
        let needed = style.width_factor * (max_width_mm / natural);
        if needed >= min_wf {
            let width_mm = self.measure_width_mm(text, style.height_mm, needed);
            Ok(FitResult { width_factor: needed, width_mm, fits: true })
        } else {
            let width_mm = self.measure_width_mm(text, style.height_mm, min_wf);
            Ok(FitResult { width_factor: min_wf, width_mm, fits: false })
        }
    }

    /// Extracts the vector outline of a single glyph in millimetres at `(0, 0)` baseline origin.
    pub fn glyph_outline(&self, ch: char, height_mm: f64, width_factor: f64) -> Option<GlyphOutline> {
        let face = self.face()?;
        let gid = face.glyph_index(ch)?;
        let scale = self.metrics.scale_for_height(height_mm);
        let advance_units = face.glyph_hor_advance(gid).unwrap_or(0);
        let advance_mm = f64::from(advance_units) * scale * width_factor;
        let mut builder = SegmentBuilder::new(scale * width_factor, scale, 0.0);
        let _ = face.outline_glyph(gid, &mut builder);
        Some(GlyphOutline { advance_mm, segments: builder.segments })
    }

    /// Extracts the combined vector outline of `text` in millimetres, applying kerning,
    /// `style.width_factor` and `style.angle_deg` (using `libm` for cross-OS determinism).
    pub fn text_outline(&self, text: &str, style: &TextStyle) -> Result<TextOutline, FontError> {
        style.validate()?;
        let Some(face) = self.face() else {
            return Ok(TextOutline { width_mm: 0.0, height_mm: style.height_mm, segments: Vec::new() });
        };
        let scale = self.metrics.scale_for_height(style.height_mm);
        let scale_x = scale * style.width_factor;
        let mut segments = Vec::new();
        let pen_units = for_each_positioned_glyph(&face, text, |gid, x| {
            let mut builder = SegmentBuilder::new(scale_x, scale, (x as f64) * scale_x);
            let _ = face.outline_glyph(gid, &mut builder);
            segments.extend(builder.segments);
        });

        if style.angle_deg != 0.0 {
            let rad = style.angle_deg.to_radians();
            let (sin_a, cos_a) = (libm::sin(rad), libm::cos(rad));
            for seg in &mut segments {
                rotate_segment(seg, sin_a, cos_a);
            }
        }

        let width_mm = (pen_units as f64) * scale_x;
        Ok(TextOutline { width_mm, height_mm: style.height_mm, segments })
    }
}

/// Deterministic registry of loaded drawing fonts from `fonts/` directories.
#[derive(Clone, Debug, Default)]
pub struct FontStore {
    faces: Vec<Arc<FontFace>>,
    by_file: BTreeMap<String, usize>,
    by_family: BTreeMap<String, BTreeMap<(Slant, bool), usize>>,
    by_postscript: BTreeMap<String, usize>,
}

impl FontStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads all `.ttf` and `.otf` files from `dirs` in priority order (earlier directories win
    /// on filename or family, slant and weight collisions). Never searches OS system font folders.
    pub fn load_dirs(dirs: &[PathBuf]) -> Result<Self, FontError> {
        let mut store = Self::new();
        let mut seen_files: BTreeSet<String> = BTreeSet::new();
        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(dir) else { continue };
            let mut local: Vec<(String, PathBuf)> = entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.is_file() && is_font_file(p))
                .filter_map(|p| Some((p.file_name()?.to_str()?.to_ascii_lowercase(), p)))
                .collect();
            local.sort_by(|a, b| a.0.cmp(&b.0));
            for (key, path) in local {
                if seen_files.insert(key) {
                    store.load_file(&path)?;
                }
            }
        }
        Ok(store)
    }

    /// Loads a single font file into the store (does not overwrite already registered keys).
    pub fn load_file(&mut self, path: &Path) -> Result<Arc<FontFace>, FontError> {
        let face = Arc::new(FontFace::from_file(path)?);
        let idx = self.faces.len();
        self.faces.push(Arc::clone(&face));
        self.by_file.entry(face.file_name().to_ascii_lowercase()).or_insert(idx);
        for family in face.family_names() {
            self.by_family.entry(family.to_lowercase()).or_default().entry((face.slant(), face.bold)).or_insert(idx);
        }
        if let Some(ps) = face.postscript_name() {
            self.by_postscript.entry(ps.to_ascii_lowercase()).or_insert(idx);
        }
        Ok(face)
    }

    /// Resolves a font by file name, family + slant, or PostScript name. Returns
    /// [`FontError::NotFound`] if unavailable (no silent fallback to another font).
    pub fn resolve(&self, font: &str, slant: Slant) -> Result<&FontFace, FontError> {
        self.resolve_face(font, slant, false)
    }

    /// Resolves the font face referenced by `style`, using the available weight if the requested one is absent.
    pub fn resolve_style(&self, style: &TextStyle) -> Result<&FontFace, FontError> {
        style.validate()?;
        self.resolve_face(&style.font, style.slant, style.bold)
    }

    fn resolve_face(&self, font: &str, slant: Slant, bold: bool) -> Result<&FontFace, FontError> {
        let trimmed = font.trim();
        let lower_ascii = trimmed.to_ascii_lowercase();
        if let Some(&idx) = self.by_file.get(&lower_ascii) {
            return Ok(self.with_bold(idx, bold));
        }
        if let Some(faces) = self.by_family.get(&trimmed.to_lowercase())
            && let Some(&idx) = faces.get(&(slant, bold)).or_else(|| faces.get(&(slant, !bold)))
        {
            return Ok(&self.faces[idx]);
        }
        if let Some(&idx) = self.by_postscript.get(&lower_ascii) {
            return Ok(self.with_bold(idx, bold));
        }
        Err(FontError::NotFound { font: font.to_string(), slant })
    }

    fn with_bold(&self, idx: usize, bold: bool) -> &FontFace {
        let face = &self.faces[idx];
        if bold && !face.bold {
            for family in face.family_names() {
                if let Some(&idx) = self.by_family.get(&family.to_lowercase()).and_then(|faces| faces.get(&(face.slant(), true))) {
                    return &self.faces[idx];
                }
            }
        }
        face
    }

    pub fn faces(&self) -> &[Arc<FontFace>] {
        &self.faces
    }
}

fn is_font_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("ttf") || e.eq_ignore_ascii_case("otf"))
}

fn extract_cap_height(face: &Face<'_>) -> Option<u16> {
    if let Some(cap) = face.capital_height()
        && cap > 0
    {
        return u16::try_from(cap).ok();
    }
    for ch in ['H', 'Н', 'А', 'A'] {
        if let Some(gid) = face.glyph_index(ch)
            && let Some(bbox) = face.glyph_bounding_box(gid)
            && bbox.y_max > 0
        {
            return u16::try_from(bbox.y_max).ok();
        }
    }
    u16::try_from(face.ascender()).ok().filter(|&v| v > 0)
}

fn extract_names(face: &Face<'_>, ids: &[u16]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for name in face.names() {
        if !ids.contains(&name.name_id) {
            continue;
        }
        if let Some(s) = name.to_string() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                set.insert(trimmed.to_string());
            }
        }
    }
    set.into_iter().collect()
}

fn for_each_positioned_glyph(face: &Face<'_>, text: &str, mut emit: impl FnMut(GlyphId, i64)) -> i64 {
    let mut total: i64 = 0;
    let mut prev: Option<GlyphId> = None;
    for ch in text.chars() {
        if ch.is_control() {
            continue;
        }
        let gid = face.glyph_index(ch).unwrap_or(GlyphId(0));
        if let Some(p) = prev {
            total += i64::from(kerning_units(face, p, gid));
        }
        emit(gid, total);
        total += i64::from(face.glyph_hor_advance(gid).unwrap_or(0));
        prev = Some(gid);
    }
    total
}

pub(crate) fn kerning_units(face: &Face<'_>, left: GlyphId, right: GlyphId) -> i16 {
    let Some(kern) = face.tables().kern else { return 0 };
    for subtable in kern.subtables {
        if subtable.horizontal
            && !subtable.variable
            && let Some(v) = subtable.glyphs_kerning(left, right)
        {
            return v;
        }
    }
    0
}

struct SegmentBuilder {
    scale_x: f64,
    scale_y: f64,
    offset_x: f64,
    segments: Vec<PathSegment>,
}

impl SegmentBuilder {
    fn new(scale_x: f64, scale_y: f64, offset_x: f64) -> Self {
        Self { scale_x, scale_y, offset_x, segments: Vec::new() }
    }

    fn pt(&self, x: f32, y: f32) -> Point2 {
        Point2 { x: self.offset_x + f64::from(x) * self.scale_x, y: f64::from(y) * self.scale_y }
    }
}

impl OutlineBuilder for SegmentBuilder {
    fn move_to(&mut self, x: f32, y: f32) {
        self.segments.push(PathSegment::MoveTo(self.pt(x, y)));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.segments.push(PathSegment::LineTo(self.pt(x, y)));
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.segments.push(PathSegment::QuadTo { ctrl: self.pt(x1, y1), to: self.pt(x, y) });
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.segments.push(PathSegment::CurveTo { ctrl1: self.pt(x1, y1), ctrl2: self.pt(x2, y2), to: self.pt(x, y) });
    }

    fn close(&mut self) {
        self.segments.push(PathSegment::Close);
    }
}

fn rotate_point(p: &mut Point2, sin_a: f64, cos_a: f64) {
    let (x, y) = (p.x, p.y);
    p.x = x * cos_a - y * sin_a;
    p.y = x * sin_a + y * cos_a;
}

fn rotate_segment(seg: &mut PathSegment, sin_a: f64, cos_a: f64) {
    match seg {
        PathSegment::MoveTo(p) | PathSegment::LineTo(p) => rotate_point(p, sin_a, cos_a),
        PathSegment::QuadTo { ctrl, to } => {
            rotate_point(ctrl, sin_a, cos_a);
            rotate_point(to, sin_a, cos_a);
        }
        PathSegment::CurveTo { ctrl1, ctrl2, to } => {
            rotate_point(ctrl1, sin_a, cos_a);
            rotate_point(ctrl2, sin_a, cos_a);
            rotate_point(to, sin_a, cos_a);
        }
        PathSegment::Close => {}
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn repo_fonts_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().join("fonts")
    }

    fn load_bundled_store() -> FontStore {
        FontStore::load_dirs(&[repo_fonts_dir()]).unwrap()
    }

    fn outline_y_bounds(segments: &[PathSegment]) -> (f64, f64) {
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        let mut visit = |p: Point2| {
            min_y = min_y.min(p.y);
            max_y = max_y.max(p.y);
        };
        for &seg in segments {
            match seg {
                PathSegment::MoveTo(p) | PathSegment::LineTo(p) => visit(p),
                PathSegment::QuadTo { ctrl, to } => {
                    visit(ctrl);
                    visit(to);
                }
                PathSegment::CurveTo { ctrl1, ctrl2, to } => {
                    visit(ctrl1);
                    visit(ctrl2);
                    visit(to);
                }
                PathSegment::Close => {}
            }
        }
        (min_y, max_y)
    }

    #[test]
    fn resolves_all_four_gost_type_b_faces_by_family_and_file() {
        let store = load_bundled_store();
        assert_eq!(store.faces().len(), 4);

        let reg = store.resolve(DEFAULT_FONT_FAMILY, Slant::Regular).unwrap();
        let sl = store.resolve(DEFAULT_FONT_FAMILY, Slant::Slanted).unwrap();
        assert_eq!(reg.file_name(), DEFAULT_REGULAR_FILE);
        assert_eq!(sl.file_name(), DEFAULT_SLANTED_FILE);
        assert_eq!(reg.slant(), Slant::Regular);
        assert_eq!(sl.slant(), Slant::Slanted);
        assert_ne!(reg.hash(), sl.hash());
        assert_eq!(reg.hash().to_hex().len(), 64);

        for (regular, bold_file) in [(reg, "GOST2.304-81TypeB-Bold.ttf"), (sl, "GOST2.304-81TypeB-BoldSlanted.ttf")] {
            let style = TextStyle { slant: regular.slant(), bold: true, ..TextStyle::gost(3.5) };
            let bold = store.resolve_style(&style).unwrap();
            assert_eq!(bold.file_name(), bold_file);
            assert_eq!(bold.slant(), regular.slant());
            assert_ne!(bold.hash(), regular.hash());
            let filename = TextStyle { font: regular.file_name().into(), ..style.clone() };
            assert_eq!(store.resolve_style(&filename).unwrap().hash(), bold.hash());
            let localized = TextStyle { font: "ГОСТ 2.304-81 Тип Б".into(), ..style };
            assert_eq!(store.resolve_style(&localized).unwrap().hash(), bold.hash());
        }

        // Localized Russian family name and direct file name resolve to the same faces.
        assert_eq!(store.resolve("ГОСТ 2.304-81 Тип Б", Slant::Regular).unwrap().hash(), reg.hash());
        assert_eq!(store.resolve("ГОСТ 2.304-81 Тип Б", Slant::Slanted).unwrap().hash(), sl.hash());
        assert_eq!(store.resolve(DEFAULT_REGULAR_FILE, Slant::Slanted).unwrap().hash(), reg.hash());
        assert_eq!(store.resolve(DEFAULT_SLANTED_FILE, Slant::Regular).unwrap().hash(), sl.hash());
    }

    #[test]
    fn a_slanted_type_b_face_preserves_upright_drawing_symbols() {
        let store = load_bundled_store();
        for bold in [false, true] {
            let regular = store.resolve_style(&TextStyle { bold, ..TextStyle::gost_regular(3.5) }).unwrap().face().unwrap();
            let slanted = store.resolve_style(&TextStyle { bold, ..TextStyle::gost(3.5) }).unwrap().face().unwrap();
            let bounds = |font: &Face<'_>, c| font.glyph_bounding_box(font.glyph_index(c).unwrap()).unwrap();
            for c in ['⌀', '⌖', '⟂'] {
                let upright = bounds(&regular, c);
                let slanted = bounds(&slanted, c);
                assert_eq!(upright.width(), slanted.width(), "{c}");
                assert_eq!([upright.y_min, upright.y_max], [slanted.y_min, slanted.y_max], "{c}");
            }
            assert!(bounds(&regular, '0').width() < bounds(&slanted, '0').width());
        }
    }

    #[test]
    fn cap_height_matches_gost_heights_in_mm() {
        let store = load_bundled_store();
        for slant in [Slant::Regular, Slant::Slanted] {
            let face = store.resolve(DEFAULT_FONT_FAMILY, slant).unwrap();
            let metrics = face.metrics();
            assert!(metrics.units_per_em > 0);
            assert!(metrics.cap_height > 0);

            for &h in GOST_HEIGHTS_MM {
                let outline = face.glyph_outline('Н', h, 1.0).unwrap();
                assert!(!outline.segments.is_empty());
                let (min_y, max_y) = outline_y_bounds(&outline.segments);
                let measured_h = max_y - min_y;
                // GOST Type B stroke has rounded caps around the nominal CapHeight; stay within 10%.
                assert!(
                    (measured_h - h).abs() / h < 0.10,
                    "slant={slant:?} h={h}: measured_h={measured_h} (min_y={min_y}, max_y={max_y}, cap_height={})",
                    metrics.cap_height
                );
            }
        }
    }

    #[test]
    fn width_factor_scales_width_proportionally() {
        let store = load_bundled_store();
        let face = store.resolve(DEFAULT_FONT_FAMILY, Slant::Slanted).unwrap();
        let text = "Крышка корпуса Ø12±0,1";
        let w1 = face.measure_width_mm(text, 5.0, 1.0);
        let w08 = face.measure_width_mm(text, 5.0, 0.8);
        let w07 = face.measure_width_mm(text, 5.0, 0.7);
        assert!(w1 > 0.0);
        assert!((w08 - w1 * 0.8).abs() < 1e-12);
        assert!((w07 - w1 * 0.7).abs() < 1e-12);
    }

    #[test]
    fn fit_width_compresses_down_to_min_width_factor() {
        let store = load_bundled_store();
        let face = store.resolve(DEFAULT_FONT_FAMILY, Slant::Slanted).unwrap();
        let text = "Панель лицевая с перфорацией";
        let style = TextStyle::gost(3.5).with_min_width_factor(0.7);
        let full = face.measure_width_mm(text, 3.5, 1.0);

        // Fits without compression.
        let wide = face.fit_width(text, &style, full + 5.0).unwrap();
        assert!(wide.fits);
        assert!((wide.width_factor - 1.0).abs() < 1e-12);

        // Compresses into [0.7, 1.0].
        let target = full * 0.82;
        let squeezed = face.fit_width(text, &style, target).unwrap();
        assert!(squeezed.fits);
        assert!((squeezed.width_factor - 0.82).abs() < 1e-9);
        assert!((squeezed.width_mm - target).abs() < 1e-9);

        // Too narrow even at min_width_factor = 0.7 -> clamps and reports fits = false.
        let narrow = face.fit_width(text, &style, full * 0.5).unwrap();
        assert!(!narrow.fits);
        assert!((narrow.width_factor - 0.7).abs() < 1e-12);
        assert!((narrow.width_mm - full * 0.7).abs() < 1e-9);

        // Without min_width_factor -> does not compress.
        let rigid = TextStyle::gost(3.5);
        let overflow = face.fit_width(text, &rigid, full * 0.8).unwrap();
        assert!(!overflow.fits);
        assert!((overflow.width_factor - 1.0).abs() < 1e-12);
    }

    #[test]
    fn gost_fonts_cover_cyrillic_latin_digits_and_gost_2308_symbols() {
        let store = load_bundled_store();
        let sample = concat!(
            "АБВГДЕЁЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯ",
            "абвгдеёжзийклмнопрстуфхцчшщъыьэюя",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz",
            "0123456789.,-+/*=()[]№% ",
            "±°×Ø⌀⌳⌲‰",
            // GOST 2.308-2011 geometric tolerance symbols
            "⏤⏥○⌭⌒⌓∥⟂∠⌖◎⌯↗⌰"
        );
        for slant in [Slant::Regular, Slant::Slanted] {
            let face = store.resolve(DEFAULT_FONT_FAMILY, slant).unwrap();
            let missing = face.missing_glyphs(sample);
            assert!(missing.is_empty(), "slant={slant:?} missing glyphs: {missing:?}");
        }
    }

    #[test]
    fn slope_and_taper_match_digit_height_in_every_face() {
        let store = load_bundled_store();
        for bold in [false, true] {
            for slant in [Slant::Regular, Slant::Slanted] {
                let style = TextStyle { bold, slant, ..TextStyle::gost(3.5) };
                let face = store.resolve_style(&style).unwrap();
                let vertical_bounds = |text| face.ink_bounds_mm(text, &style).unwrap().map(|point| point[1]);
                for symbol in ["⌳", "\u{e030}", "⌲", "\u{e031}"] {
                    assert_eq!(vertical_bounds(symbol), vertical_bounds("1"), "{symbol} {slant:?} bold={bold}");
                }
            }
        }
    }

    #[test]
    fn text_outline_rotates_by_90_degrees() {
        let store = load_bundled_store();
        let face = store.resolve(DEFAULT_FONT_FAMILY, Slant::Regular).unwrap();
        let horiz = face.text_outline("АБ", &TextStyle::gost_regular(5.0)).unwrap();
        let vert = face.text_outline("АБ", &TextStyle::gost_regular(5.0).with_angle_deg(90.0)).unwrap();
        assert!(!horiz.segments.is_empty());
        assert_eq!(horiz.segments.len(), vert.segments.len());

        for (h_seg, v_seg) in horiz.segments.iter().zip(vert.segments.iter()) {
            if let (PathSegment::MoveTo(hp), PathSegment::MoveTo(vp)) = (h_seg, v_seg) {
                assert!((vp.x + hp.y).abs() < 1e-9, "x' = -y");
                assert!((vp.y - hp.x).abs() < 1e-9, "y' = x");
            }
        }
    }

    #[test]
    fn refuses_missing_or_corrupt_fonts_and_invalid_styles() {
        let store = load_bundled_store();
        assert!(matches!(store.resolve("Arial", Slant::Regular), Err(FontError::NotFound { .. })));

        let bad = FontFace::from_bytes(PathBuf::from("broken.ttf"), b"not a font".to_vec());
        assert!(matches!(bad, Err(FontError::InvalidFont { .. })));

        assert!(TextStyle::gost(0.0).validate().is_err());
        assert!(TextStyle::gost(-3.5).validate().is_err());
        assert!(TextStyle::gost(3.5).with_width_factor(0.0).validate().is_err());
        assert!(TextStyle::gost(3.5).with_width_factor(0.8).with_min_width_factor(0.9).validate().is_err());
        assert!(TextStyle::gost(3.5).with_angle_deg(f64::NAN).validate().is_err());

        // Serde round-trip and JsonSchema work.
        let style = TextStyle::gost(3.5).with_width_factor(0.85).with_min_width_factor(0.7).with_angle_deg(90.0);
        let json = serde_json::to_string(&style).unwrap();
        let back: TextStyle = serde_json::from_str(&json).unwrap();
        assert_eq!(back, style);
        let _schema = schemars::schema_for!(TextStyle);
    }
}
