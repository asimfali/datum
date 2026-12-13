//! Vector PDF export of laid-out drawing sheets.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

use flate2::{Compression, write::ZlibEncoder};
use pdf_writer::types::{CidFontType, FontFlags, LineCapStyle, SystemInfo, UnicodeCmap};
use pdf_writer::{Content, Filter, Name, Pdf, Rect, Ref, Str};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::font::{FontFace, FontStore, kerning_units};
use crate::sheet::{DrawingElement, SheetLayout};

const PT_PER_MM: f32 = 72.0 / 25.4;
const CID_SYSTEM: SystemInfo = SystemInfo { registry: Str(b"Adobe"), ordering: Str(b"Identity"), supplement: 0 };

struct EmbeddedFont<'a> {
    face: &'a FontFace,
    name: String,
    reference: Ref,
    codes: BTreeMap<char, u16>,
}

/// Defaults accepted with a sheet standard. The scale only affects PDF stroke weights.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PdfSettings {
    pub monochrome: bool,
    pub thin_lines: bool,
    pub thin_factor: f64,
}

impl Default for PdfSettings {
    fn default() -> Self {
        Self { monochrome: false, thin_lines: false, thin_factor: 0.5 }
    }
}

impl PdfSettings {
    pub fn valid(self) -> bool {
        self.thin_factor > 0.0 && self.thin_factor < 1.0
    }

    pub fn width_scale(self) -> f64 {
        if self.thin_lines { self.thin_factor } else { 1.0 }
    }

    pub fn color(self, rgb: [u8; 3]) -> [u8; 3] {
        if self.monochrome { [0; 3] } else { rgb }
    }
}

/// One export can override either switch independently for all pages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfOverrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monochrome: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thin_lines: Option<bool>,
}

impl PdfOverrides {
    fn apply(self, defaults: PdfSettings) -> PdfSettings {
        PdfSettings {
            monochrome: self.monochrome.unwrap_or(defaults.monochrome),
            thin_lines: self.thin_lines.unwrap_or(defaults.thin_lines),
            ..defaults
        }
    }
}

/// A page and its optional drawing geometry, in sheet-local millimetres.
pub struct Page<'a> {
    pub sheet: &'a SheetLayout,
    pub strokes: &'a [Stroke<'a>],
}

/// A vector primitive with a line weight and an optional dash sequence.
/// Use alternating painted and unpainted lengths for dashed or dash-dot strokes.
#[derive(Clone, Copy)]
pub struct Stroke<'a> {
    pub element: DrawingElement,
    pub geometry: Geometry,
    pub width_mm: f64,
    pub dash_mm: &'a [f64],
    /// Distance already traversed in the dash pattern, in millimetres.
    pub dash_phase_mm: f64,
    /// Round ends cover the joint between adjacent contour primitives.
    pub round_caps: bool,
}

#[derive(Clone, Copy)]
pub enum Geometry {
    /// Closed, filled triangle, such as a dimension arrowhead.
    Triangle {
        points: [[f64; 2]; 3],
    },
    Line {
        from: [f64; 2],
        to: [f64; 2],
    },
    /// Positive sweeps are counterclockwise. Use a full turn for a circle.
    Arc {
        center: [f64; 2],
        radius_mm: f64,
        start_rad: f64,
        sweep_rad: f64,
    },
}

/// Writes one PDF page per sheet, in input order, with page-local coordinates in millimetres.
pub fn export(sheets: &[Page<'_>], fonts: &FontStore) -> Result<Vec<u8>, String> {
    export_with_options(sheets, fonts, PdfOverrides::default())
}

pub fn export_with_options(sheets: &[Page<'_>], fonts: &FontStore, options: PdfOverrides) -> Result<Vec<u8>, String> {
    if sheets.is_empty() {
        return Err("no enabled drawing sheets".into());
    }
    let mut used = BTreeMap::new();
    for text in sheets.iter().flat_map(|page| &page.sheet.texts) {
        text.style.validate().map_err(|e| e.to_string())?;
        let face = fonts.resolve_style(&text.style).map_err(|e| e.to_string())?;
        let (_, chars) = used.entry(face.hash().0).or_insert_with(|| (face, BTreeSet::new()));
        chars.extend(text.text.chars().filter(|c| !c.is_control()));
    }

    let mut pdf = Pdf::new();
    let mut next = Ref::new(1);
    let catalog = next.bump();
    let pages = next.bump();
    let page_ids: Vec<_> = sheets.iter().map(|_| next.bump()).collect();
    pdf.catalog(catalog).pages(pages);
    pdf.pages(pages).kids(page_ids.iter().copied()).count(page_ids.len() as i32);

    let mut embedded = BTreeMap::new();
    for (index, (hash, (face, chars))) in used.into_iter().enumerate() {
        if chars.len() > usize::from(u16::MAX) {
            return Err("too many distinct characters in PDF font".into());
        }
        let codes = chars.into_iter().zip(1..=u16::MAX).collect::<BTreeMap<_, _>>();
        let font = EmbeddedFont { face, name: format!("F{index}"), reference: next.bump(), codes };
        embed(&mut pdf, &mut next, &font)?;
        embedded.insert(hash, font);
    }

    for (page, id) in sheets.iter().zip(page_ids) {
        let sheet = page.sheet;
        let settings = options.apply(sheet.pdf);
        if !settings.valid() {
            return Err("PDF thin_factor must be strictly between zero and one".into());
        }
        let scale = settings.width_scale();
        let ink = |element| settings.color(sheet.color(element));
        let stream = next.bump();
        {
            let mut page = pdf.page(id);
            page.parent(pages)
                .media_box(Rect::new(0.0, 0.0, sheet.size_mm[0] as f32 * PT_PER_MM, sheet.size_mm[1] as f32 * PT_PER_MM))
                .contents(stream);
            let mut resources = page.resources();
            let mut dictionary = resources.fonts();
            for font in embedded.values() {
                dictionary.pair(Name(font.name.as_bytes()), font.reference);
            }
        }
        let mut content = Content::new();
        content.transform([PT_PER_MM, 0.0, 0.0, PT_PER_MM, 0.0, 0.0]);
        let mut stroke_rgb = [0; 3];
        let mut fill_rgb = [0; 3];
        for line in &sheet.lines {
            set_color(&mut content, &mut stroke_rgb, ink(line.element), false);
            // Recompute only the square cap overhang so joints stay flush.
            let line = crate::sheet::SheetLine { width_mm: line.width_mm * scale, ..*line };
            let [from, to] = line.stroke_endpoints();
            content.set_line_width(pdf_width(line.width_mm)?).move_to(from[0] as f32, from[1] as f32).line_to(to[0] as f32, to[1] as f32).stroke();
        }
        if !page.strokes.is_empty() {
            content.save_state();
            let mut arrow_rgb = fill_rgb;
            for stroke in page.strokes {
                let color = ink(stroke.element);
                if matches!(stroke.geometry, Geometry::Triangle { .. }) {
                    set_color(&mut content, &mut arrow_rgb, color, true);
                } else {
                    set_color(&mut content, &mut stroke_rgb, color, false);
                }
                draw_stroke(&mut content, stroke, scale)?;
            }
            content.restore_state();
        }
        for text in &sheet.texts {
            let face = fonts.resolve_style(&text.style).map_err(|e| e.to_string())?;
            let font = &embedded[&face.hash().0];
            let parsed = face.face().ok_or_else(|| format!("invalid font {}", face.file_name()))?;
            let rad = text.style.angle_deg.to_radians();
            let (sin, cos) = (libm::sin(rad) as f32, libm::cos(rad) as f32);
            set_color(&mut content, &mut fill_rgb, ink(text.element), true);
            content.begin_text();
            content
                .set_font(Name(font.name.as_bytes()), face.metrics().em_size_mm(text.style.height_mm) as f32)
                .set_horizontal_scaling((100.0 * text.style.width_factor) as f32)
                .set_text_matrix([cos, sin, -sin, cos, text.anchor[0] as f32, text.anchor[1] as f32]);
            {
                let mut positioned = content.show_positioned();
                let mut items = positioned.items();
                let mut previous = None;
                let mut run = Vec::new();
                for ch in text.text.chars().filter(|c| !c.is_control()) {
                    let code = font.codes.get(&ch).ok_or("too many distinct characters in PDF font")?;
                    let gid = parsed.glyph_index(ch).ok_or_else(|| format!("missing glyph {ch:?} in {}", face.file_name()))?;
                    let kern = previous.map_or(0, |left| kerning_units(&parsed, left, gid));
                    if kern != 0 {
                        items.show(Str(&run)).adjust(-f32::from(kern) * 1000.0 / f32::from(parsed.units_per_em()));
                        run.clear();
                    }
                    run.extend(code.to_be_bytes());
                    previous = Some(gid);
                }
                if !run.is_empty() {
                    items.show(Str(&run));
                }
            }
            content.end_text();
        }
        pdf.stream(stream, &content.finish());
    }
    Ok(pdf.finish())
}

fn set_color(content: &mut Content, current: &mut [u8; 3], color: [u8; 3], fill: bool) {
    if *current == color {
        return;
    }
    *current = color;
    let [r, g, b] = color.map(|c| f32::from(c) / 255.0);
    if fill {
        content.set_fill_rgb(r, g, b);
    } else {
        content.set_stroke_rgb(r, g, b);
    }
}

fn pdf_width(mm: f64) -> Result<f32, String> {
    let width = mm as f32;
    // PDF width zero means a device hairline, which would lose the requested ratio.
    if width.is_finite() && width > 0.0 { Ok(width) } else { Err("invalid PDF line width".into()) }
}

fn draw_stroke(content: &mut Content, stroke: &Stroke<'_>, scale: f64) -> Result<(), String> {
    let finite = |n: f64| (n as f32).is_finite();
    if let Geometry::Triangle { points: [a, b, c] } = stroke.geometry {
        if !a.into_iter().chain(b).chain(c).all(finite) {
            return Err("invalid filled drawing triangle".into());
        }
        content.move_to(a[0] as f32, a[1] as f32).line_to(b[0] as f32, b[1] as f32).line_to(c[0] as f32, c[1] as f32).close_path().fill_nonzero();
        return Ok(());
    }
    if !finite(stroke.dash_phase_mm)
        || stroke.dash_phase_mm < 0.0
        || stroke.dash_mm.iter().any(|&n| !finite(n) || n < 0.0)
        || (!stroke.dash_mm.is_empty() && stroke.dash_mm.iter().all(|&n| n as f32 == 0.0))
    {
        return Err("invalid drawing stroke".into());
    }
    content
        .set_line_width(pdf_width(stroke.width_mm * scale)?)
        .set_line_cap(if stroke.round_caps { LineCapStyle::RoundCap } else { LineCapStyle::ButtCap })
        .set_dash_pattern(stroke.dash_mm.iter().map(|&n| n as f32), stroke.dash_phase_mm as f32);
    match stroke.geometry {
        Geometry::Triangle { .. } => unreachable!(),
        Geometry::Line { from, to } => {
            if !from.into_iter().chain(to).all(finite) {
                return Err("invalid drawing line".into());
            }
            content.move_to(from[0] as f32, from[1] as f32).line_to(to[0] as f32, to[1] as f32);
        }
        Geometry::Arc { center, radius_mm, start_rad, sweep_rad } => {
            use std::f64::consts::{FRAC_PI_2, TAU};
            if !center.into_iter().all(|v| finite(v.abs() + 2.0 * radius_mm))
                || !finite(radius_mm)
                || radius_mm <= 0.0
                || !start_rad.is_finite()
                || !sweep_rad.is_finite()
                || sweep_rad == 0.0
                || sweep_rad.abs() > TAU
            {
                return Err("invalid drawing arc".into());
            }
            let start = start_rad % TAU;
            let segments = libm::ceil(sweep_rad.abs() / FRAC_PI_2) as u32;
            let step = sweep_rad / f64::from(segments);
            // PDF has cubic paths. Split the arc into spans of at most a quarter turn.
            let handle = 4.0 / 3.0 * radius_mm * libm::tan(step / 4.0);
            content.move_to((center[0] + radius_mm * libm::cos(start)) as f32, (center[1] + radius_mm * libm::sin(start)) as f32);
            for segment in 0..segments {
                let a = start + f64::from(segment) * step;
                let b = start + f64::from(segment + 1) * step;
                let (sa, ca) = (libm::sin(a), libm::cos(a));
                let (sb, cb) = (libm::sin(b), libm::cos(b));
                let (x, y) = (center[0] + radius_mm * cb, center[1] + radius_mm * sb);
                content.cubic_to(
                    (center[0] + radius_mm * ca - handle * sa) as f32,
                    (center[1] + radius_mm * sa + handle * ca) as f32,
                    (x + handle * sb) as f32,
                    (y - handle * cb) as f32,
                    x as f32,
                    y as f32,
                );
            }
            if sweep_rad.abs() == TAU {
                content.close_path();
            }
        }
    }
    content.stroke();
    Ok(())
}

fn embed(pdf: &mut Pdf, next: &mut Ref, font: &EmbeddedFont<'_>) -> Result<(), String> {
    let face = font.face;
    let parsed = face.face().ok_or_else(|| format!("invalid font {}", face.file_name()))?;
    if parsed.tables().glyf.is_none() || !face.bytes().starts_with(&[0, 1, 0, 0]) {
        return Err(format!("PDF export requires a TrueType font: {}", face.file_name()));
    }
    let name = Name(face.postscript_name().unwrap_or(&font.name).as_bytes());
    let cid = next.bump();
    let descriptor = next.bump();
    let file = next.bump();
    let cmap = next.bump();
    let gid_map = next.bump();

    pdf.type0_font(font.reference).base_font(name).encoding_predefined(Name(b"Identity-H")).descendant_font(cid).to_unicode(cmap);
    let scale = 1000.0 / f32::from(parsed.units_per_em());
    let scaled = |n: i16| f32::from(n) * scale;
    let mut glyphs = vec![0, 0];
    let mut widths = Vec::with_capacity(font.codes.len());
    let mut unicode = UnicodeCmap::new(Name(b"DatumUnicode"), CID_SYSTEM);
    for (&ch, &code) in &font.codes {
        let gid = parsed.glyph_index(ch).ok_or_else(|| format!("missing glyph {ch:?} in {}", face.file_name()))?;
        glyphs.extend(gid.0.to_be_bytes());
        widths.push(f32::from(parsed.glyph_hor_advance(gid).unwrap_or(0)) * scale);
        unicode.pair(code, ch);
    }
    pdf.cid_font(cid)
        .subtype(CidFontType::Type2)
        .base_font(name)
        .system_info(CID_SYSTEM)
        .font_descriptor(descriptor)
        .cid_to_gid_map_stream(gid_map)
        .widths()
        .consecutive(1, widths);
    pdf.stream(gid_map, &glyphs);
    pdf.stream(cmap, &unicode.finish());
    let bounds = parsed.global_bounding_box();
    let mut flags = FontFlags::SYMBOLIC;
    flags.set(FontFlags::ITALIC, parsed.is_italic());
    pdf.font_descriptor(descriptor)
        .name(name)
        .flags(flags)
        .bbox(Rect::new(scaled(bounds.x_min), scaled(bounds.y_min), scaled(bounds.x_max), scaled(bounds.y_max)))
        .italic_angle(parsed.italic_angle())
        .ascent(scaled(parsed.ascender()))
        .descent(scaled(parsed.descender()))
        .cap_height(f32::from(face.metrics().cap_height) * scale)
        .stem_v(0.0)
        .font_file2(file);
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(face.bytes()).map_err(|e| e.to_string())?;
    let compressed = encoder.finish().map_err(|e| e.to_string())?;
    pdf.stream(file, &compressed).filter(Filter::FlateDecode).pair(Name(b"Length1"), face.bytes().len() as i32);
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::font::TextStyle;
    use crate::sheet::{Align, PlacedText, SheetRect};

    #[test]
    fn pdf_defaults_preserve_color_and_line_weights() {
        let settings: PdfSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.width_scale(), 1.0);
        assert_eq!(settings.color([1, 2, 3]), [1, 2, 3]);
        for factor in [0.0, -0.2, 1.0, 1.5, f64::NAN] {
            assert!(!PdfSettings { thin_factor: factor, ..settings }.valid());
        }
    }

    #[test]
    fn embeds_searchable_text_and_writes_deterministic_vector_pages() {
        let fonts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts");
        let fonts = FontStore::load_dirs(&[fonts_dir]).unwrap();
        let sheet = SheetLayout {
            pdf: PdfSettings::default(),
            colors: BTreeMap::from([
                (DrawingElement::DimensionLine, [0, 0, 255]),
                (DrawingElement::DimensionArrow, [0, 255, 0]),
                (DrawingElement::DimensionText, [255, 0, 0]),
            ]),
            format: "A4".into(),
            size_mm: [210.0, 297.0],
            origin_x_mm: 250.0,
            frame: SheetRect { x: 20.0, y: 5.0, w: 185.0, h: 287.0 },
            lines: vec![],
            texts: vec![PlacedText {
                element: DrawingElement::DimensionText,
                text: "Лист A4".into(),
                anchor: [25.0, 30.0],
                width_mm: 15.0,
                style: TextStyle { bold: true, ..TextStyle::gost_regular(3.5).with_width_factor(0.75).with_angle_deg(90.0) },
                align: Align::Left,
                compressed: true,
            }],
            hash: [0; 32],
        };
        let strokes = [
            Stroke {
                element: DrawingElement::DimensionLine,
                geometry: Geometry::Line { from: [25.0, 40.0], to: [50.0, 40.0] },
                width_mm: 0.7,
                dash_mm: &[],
                dash_phase_mm: 0.0,
                round_caps: true,
            },
            Stroke {
                element: DrawingElement::DimensionLine,
                geometry: Geometry::Arc { center: [50.0, 50.0], radius_mm: 10.0, start_rad: 0.0, sweep_rad: std::f64::consts::TAU },
                width_mm: 0.25,
                dash_mm: &[8.0, 2.0, 1.0, 2.0],
                dash_phase_mm: 0.0,
                round_caps: false,
            },
            Stroke {
                element: DrawingElement::DimensionArrow,
                geometry: Geometry::Triangle { points: [[40.0, 50.0], [42.5, 49.5], [42.5, 50.5]] },
                width_mm: 0.25,
                dash_mm: &[],
                dash_phase_mm: 0.0,
                round_caps: false,
            },
        ];
        let pages = [Page { sheet: &sheet, strokes: &strokes }, Page { sheet: &sheet, strokes: &[] }];
        let pdf = export(&pages, &fonts).unwrap();
        assert_eq!(pdf, export(&pages, &fonts).unwrap());
        let syntax = String::from_utf8_lossy(&pdf);
        for token in [
            "0 0 1 RG",
            "0 1 0 rg",
            "1 0 0 rg",
            "/Count 2",
            "/ToUnicode",
            "/FontFile2",
            "/FlateDecode",
            "75 Tz",
            "25 30 Tm",
            "<041B>",
            "[8 2 1 2] 0 d",
            "/BaseFont /GOST2.304-81TypeB-Bold",
            "42.5 50.5 l",
        ] {
            assert!(syntax.contains(token), "missing PDF token {token}");
        }
        let geometry = |text: &str| {
            text.lines()
                .filter(|line| [" m", " l", " c", " d", " Tm", " Tf", " TJ", " cm"].iter().any(|suffix| line.ends_with(suffix)))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let options = PdfOverrides { monochrome: Some(true), thin_lines: Some(true) };
        let thin = export_with_options(&pages, &fonts, options).unwrap();
        let thin = String::from_utf8_lossy(&thin);
        assert_eq!(geometry(&syntax), geometry(&thin));
        assert!(thin.contains("0.35 w") && thin.contains("0.125 w"));
        assert!(!thin.lines().any(|line| line.ends_with(" RG") || line.ends_with(" rg")));
        assert_eq!(syntax.matches("0 0 1 RG").count(), 1);
        assert!(!syntax.lines().any(|line| line.ends_with(" Tr")));
        assert!(syntax.contains("1 J\n[] 0 d\n25 40 m\n50 40 l"));
        assert!(syntax.contains("0 J\n[8 2 1 2] 0 d"));
        assert_eq!(syntax.lines().filter(|line| line.ends_with(" c")).count(), 4);
        assert!(syntax.lines().any(|line| line.trim() == "f"));
    }
}
