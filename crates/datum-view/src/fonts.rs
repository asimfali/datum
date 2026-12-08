//! Drawing fonts in the window (D378, stage 3): the bundled GOST 2.304-81 Type B faces
//! registered with egui, the deterministic measurer of `datum-drawing` used for table layout, and
//! cell text drawn as a galley of that font.
//!
//! Widths are always those of [`datum_drawing::font`], so the table lays text out by the same
//! metrics the PDF export will use. egui only draws: its galley advance matches the measurer
//! because characters are shaped one by one (the fonts' `GPOS` kerning is not read by the
//! measurer either), as the test at the end of this module asserts.

use std::sync::{Arc, OnceLock};

use datum_drawing::font::{DEFAULT_FONT_FAMILY, FontFace, FontStore, Slant, TextStyle};
use egui::text::{ByteIndex, LayoutJob, LayoutSection};
use egui::{Color32, FontData, FontDefinitions, FontFamily, FontId, Galley, Painter, Rect};

/// egui family of the upright GOST 2.304-81 Type B face.
pub const REGULAR_FAMILY: &str = "GOST 2.304-81 Type B";

/// egui family of the slanted GOST 2.304-81 Type B face.
pub const SLANTED_FAMILY: &str = "GOST 2.304-81 Type B Slanted";

/// The bundled fonts, loaded once; `None` when `fonts/` is missing or broken: the window then
/// keeps its ordinary font (one warning is written to the log).
static STORE: OnceLock<Option<FontStore>> = OnceLock::new();

/// The fonts from `fonts/` in the cascade of [`datum_model::workspace::font_dirs`], or `None`
/// when they cannot be loaded.
fn store() -> Option<&'static FontStore> {
    STORE
        .get_or_init(|| match datum_model::workspace::font_dirs(None) {
            Ok(dirs) if !dirs.is_empty() => match FontStore::load_dirs(&dirs) {
                Ok(store) => Some(store),
                Err(e) => {
                    crate::log::write(&format!("drawing fonts: {e}; the table keeps the window's font"));
                    None
                }
            },
            Ok(_) => {
                crate::log::write("drawing fonts: no fonts/ folder found; the table keeps the window's font");
                None
            }
            Err(e) => {
                crate::log::write(&format!("drawing fonts: {e}; the table keeps the window's font"));
                None
            }
        })
        .as_ref()
}

/// The default style's face: the slanted GOST face at any height (the height only scales it).
fn default_face() -> Option<&'static FontFace> {
    store().and_then(|store| store.resolve(DEFAULT_FONT_FAMILY, Slant::Slanted).ok())
}

/// The drawing style of text `height_mm` high (D378): the slanted GOST 2.304-81 Type B face,
/// uncompressed. The single place the window's default style is built.
pub fn drawing_style(height_mm: f64) -> TextStyle {
    TextStyle::gost(height_mm)
}

/// Whether the bundled fonts are loaded.
pub fn available() -> bool {
    default_face().is_some()
}

/// Whether `ctx` has the GOST families registered, so text can be laid out in them: it is not
/// before [`register`] runs or before the context's first frame.
pub fn ready(ctx: &egui::Context) -> bool {
    available() && ctx.fonts_mut(|fonts| fonts.families().contains(&egui_family(Slant::Slanted)))
}

/// A deterministic measurer of text width in millimetres at capital height `height_mm`, for table
/// layout and fractions; `None` when the fonts are not loaded, so the caller falls back to egui.
pub fn measure() -> Option<impl Fn(&str, f64) -> f64> {
    let face = default_face()?;
    Some(move |text: &str, height_mm: f64| face.measure_width_mm(text, height_mm, 1.0))
}

/// The egui family of a GOST slant.
fn egui_family(slant: Slant) -> FontFamily {
    FontFamily::Name(
        match slant {
            Slant::Regular => REGULAR_FAMILY,
            Slant::Slanted => SLANTED_FAMILY,
        }
        .into(),
    )
}

/// Registers both bundled GOST faces in `ctx` as families of their own, the defaults kept.
pub fn register(ctx: &egui::Context) {
    let Some(store) = store() else { return };
    let mut definitions = FontDefinitions::default();
    for (slant, name) in [(Slant::Regular, REGULAR_FAMILY), (Slant::Slanted, SLANTED_FAMILY)] {
        let Ok(face) = store.resolve(DEFAULT_FONT_FAMILY, slant) else { continue };
        definitions.font_data.insert(name.to_owned(), Arc::new(FontData::from_owned(face.bytes().to_vec())));
        definitions.families.insert(egui_family(slant), vec![name.to_owned()]);
    }
    ctx.set_fonts(definitions);
}

/// Draws `text` with the default style in `box_rect`, whose height in millimetres is the capital
/// height: the baseline sits at the box's bottom edge and the cap top at its top, centred across.
/// `px_per_mm` is the screen scale; the context must have the families registered ([`register`],
/// see [`ready`]). Returns the drawn rect, or `None` when the fonts are missing.
pub fn paint_text(painter: &Painter, box_rect: Rect, px_per_mm: f32, height_mm: f64, text: &str, color: Color32) -> Option<Rect> {
    paint_styled(painter, box_rect, px_per_mm, &drawing_style(height_mm), text, color)
}

/// The layout job of `text` drawn one character at a time. egui shapes each section on its own,
/// so no `GPOS` kerning runs between characters — just as [`FontFace::measure_width_mm`] reads no
/// `kern` table — and the galley's advance is the measurer's width.
fn unshaped_job(text: &str, font: FontId, color: Color32) -> LayoutJob {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), font, color);
    let format = job.sections[0].format.clone();
    job.sections = text
        .char_indices()
        .map(|(start, ch)| LayoutSection {
            leading_space: 0.0,
            byte_range: ByteIndex(start)..ByteIndex(start + ch.len_utf8()),
            format: format.clone(),
        })
        .collect();
    job
}

/// [`paint_text`] with an explicit style: `width_factor` compresses the galley horizontally, and
/// `angle_deg` (counter-clockwise, as in [`TextStyle`]) rotates it about the box's centre.
pub fn paint_styled(painter: &Painter, box_rect: Rect, px_per_mm: f32, style: &TextStyle, text: &str, color: Color32) -> Option<Rect> {
    let face = store().and_then(|store| store.resolve(&style.font, style.slant).ok())?;
    if text.is_empty() || !style.height_mm.is_finite() || style.height_mm <= 0.0 || !px_per_mm.is_finite() || px_per_mm <= 0.0 {
        return None;
    }
    let em_px = (face.metrics().em_size_mm(style.height_mm) * f64::from(px_per_mm)) as f32;
    if !em_px.is_finite() || em_px <= 0.0 {
        return None;
    }
    let mut galley = painter.layout_job(unshaped_job(text, FontId::new(em_px, egui_family(style.slant)), color));
    if galley.rows.is_empty() {
        return None;
    }
    compress(&mut galley, style.width_factor as f32);

    // The baseline of the first row: the row's own offset plus the glyphs' baseline in it.
    let baseline_in_galley = galley.rows[0].pos.y + galley.rows[0].glyphs.first().map_or(0.0, |g| g.pos.y);
    let baseline_y = box_rect.center().y + (style.height_mm * f64::from(px_per_mm) / 2.0) as f32;
    let mut pos = egui::pos2(box_rect.center().x - galley.size().x / 2.0, baseline_y - baseline_in_galley);

    // TextShape turns clockwise in screen coordinates: the style's angle is counter-clockwise.
    let angle = -(style.angle_deg as f32).to_radians();
    if angle != 0.0 {
        // Keep the cap box's centre where it was: the pivot is the galley's origin.
        let v = box_rect.center() - pos;
        let (sin, cos) = (libm::sin(f64::from(angle)) as f32, libm::cos(f64::from(angle)) as f32);
        pos = box_rect.center() - egui::vec2(cos * v.x - sin * v.y, sin * v.x + cos * v.y);
    }
    let rect = Rect::from_min_size(pos, galley.size());
    painter.add(egui::epaint::TextShape::new(pos, galley, color).with_angle(angle));
    Some(rect)
}

/// Scales the galley's glyph meshes horizontally about its origin by `width_factor` (D378).
fn compress(galley: &mut Arc<Galley>, width_factor: f32) {
    if !width_factor.is_finite() || width_factor <= 0.0 || (width_factor - 1.0).abs() <= f32::EPSILON {
        return;
    }
    let galley = Arc::make_mut(galley);
    galley.rect = scale_x(galley.rect, width_factor);
    galley.mesh_bounds = scale_x(galley.mesh_bounds, width_factor);
    for placed in &mut galley.rows {
        placed.pos.x *= width_factor;
        let row = Arc::make_mut(&mut placed.row);
        row.size.x *= width_factor;
        row.visuals.mesh_bounds = scale_x(row.visuals.mesh_bounds, width_factor);
        for vertex in &mut row.visuals.mesh.vertices {
            vertex.pos.x *= width_factor;
        }
        for glyph in &mut row.glyphs {
            glyph.pos.x *= width_factor;
            glyph.advance_width *= width_factor;
        }
    }
}

/// `rect` with its horizontal extents scaled about `x = 0`.
fn scale_x(rect: Rect, width_factor: f32) -> Rect {
    Rect::from_min_max(egui::pos2(rect.min.x * width_factor, rect.min.y), egui::pos2(rect.max.x * width_factor, rect.max.y))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const SCALE: f32 = 5.0;

    /// A context with the GOST faces registered and its fonts built (they exist only after a run).
    fn context() -> egui::Context {
        let ctx = egui::Context::default();
        register(&ctx);
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {});
        output.textures_delta.clear();
        ctx
    }

    fn face(slant: Slant) -> &'static FontFace {
        store().unwrap().resolve(DEFAULT_FONT_FAMILY, slant).unwrap()
    }

    /// The galley width in millimetres as egui lays it out for a capital height `height_mm`.
    fn galley_width(ctx: &egui::Context, text: &str, height_mm: f64) -> f64 {
        let em_px = (face(Slant::Slanted).metrics().em_size_mm(height_mm) * f64::from(SCALE)) as f32;
        let job = unshaped_job(text, FontId::new(em_px, egui_family(Slant::Slanted)), Color32::PLACEHOLDER);
        let galley = ctx.fonts_mut(|f| f.layout_job(job));
        f64::from(galley.size().x) / f64::from(SCALE)
    }

    #[test]
    fn the_bundled_faces_load_and_resolve() {
        assert!(available());
        for slant in [Slant::Regular, Slant::Slanted] {
            assert!(face(slant).metrics().cap_height > 0);
            assert_eq!(face(slant).slant(), slant);
        }
        let store = store().unwrap();
        assert_eq!(store.faces().len(), 2);
    }

    #[test]
    fn the_measurer_is_a_deterministic_width_in_millimetres() {
        let measure = measure().unwrap();
        let (short, long) = (measure("Ст", 3.5), measure("Ст3 материал", 3.5));
        assert!(long > short);
        assert!(measure("", 3.5) == 0.0);

        // Width scales linearly with the height and with the compression factor.
        let natural = face(Slant::Slanted).measure_width_mm("ГОСТ 2.304", 5.0, 1.0);
        assert!((measure("ГОСТ 2.304", 10.0) - 2.0 * natural).abs() < 1e-12);
        assert!((face(Slant::Slanted).measure_width_mm("ГОСТ 2.304", 5.0, 0.8) - 0.8 * natural).abs() < 1e-12);
    }

    /// The galley egui draws has the advance the measurer gives: characters are shaped one by one,
    /// so the font's `GPOS` kerning — which the measurer does not read either — does not apply. A
    /// 1% tolerance keeps this true if the bundled faces change.
    #[test]
    fn the_galley_advance_matches_the_drawing_measurer() {
        let ctx = context();
        for text in ["ГОСТ 2.304", "Ст3", "0123456789", "Ш", "Лист [Б-ПН | Ст3]"] {
            for height_mm in [2.45, 3.5, 5.0, 10.0] {
                let drawn = galley_width(&ctx, text, height_mm);
                let measured = face(Slant::Slanted).measure_width_mm(text, height_mm, 1.0);
                assert!(measured > 0.0);
                assert!((drawn - measured).abs() / measured < 0.01, "{text:?} at {height_mm}: drawn {drawn}, measured {measured}");
            }
        }
    }

    #[test]
    fn register_makes_both_gost_families_available() {
        let ctx = context();
        let families: Vec<FontFamily> = ctx.fonts_mut(|f| f.families());
        assert!(families.contains(&egui_family(Slant::Regular)));
        assert!(families.contains(&egui_family(Slant::Slanted)));
    }

    #[test]
    fn compressed_galleys_have_the_compressed_width() {
        let ctx = context();
        let em_px = (face(Slant::Slanted).metrics().em_size_mm(3.5) * f64::from(SCALE)) as f32;
        let natural = ctx.fonts_mut(|f| f.layout_no_wrap("Ст3".to_owned(), FontId::new(em_px, egui_family(Slant::Slanted)), Color32::PLACEHOLDER));
        let mut galley = natural.clone();
        compress(&mut galley, 0.8);
        assert!((galley.size().x - natural.size().x * 0.8).abs() < 0.5);
    }
}
