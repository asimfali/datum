//! A sketch edited in the window (M7d1, D89): drawn over the model in its own orthographic view,
//! solved on the spot while a point is dragged (the same `Op::eval` the model uses), and changed
//! through the commands an agent uses (`edit_sketch`). What the window shows is what it writes:
//! when a drag ends, every point the solver moved is written where it stands.

use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::TAU;

use datum_brep::TopoId;
use datum_graph::{Op, Value, ValueRef};
use datum_ops::Placed;
use serde_json::{Value as Json, json};

use crate::camera::SketchCamera;
use crate::draw::{Draft, projectable};
use crate::measure::{Shape, Taken};

/// What the background thread knows of the sketch being edited: its feature's ID (for
/// `Op::eval`), its inputs by name (the body or work plane it lies on, what it projects from)
/// and what it could project from (D214): the features before it, bodies as they stand there
/// and sketches.
#[derive(Clone)]
pub struct Context {
    pub id: TopoId,
    pub inputs: Vec<(String, ValueRef)>,
    pub sources: Vec<(String, ValueRef)>,
}

/// Something under the cursor or selected.
#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    Point(String),
    /// A line, arc or circle of the sketch.
    Curve(String),
    /// A dimension, by its place in the constraints.
    Constraint(usize),
    Measure(String),
    /// A projected edge or vertex, or one of its points.
    Projection(String),
    /// A group, by its badge: under the cursor, it marks what the group holds; a click selects
    /// that (a selection holds elements, not groups).
    Group(String),
    /// A copy of a pattern (D153), by the pattern's name and the copy's place: selected to be
    /// shifted or left out.
    Copy(String, [i64; 2]),
    /// A pattern, by its badge: under the cursor, it marks its cell and copies; a click selects
    /// the copies; the right button held on it opens the pattern's menu, filled.
    Pattern(String),
}

/// What a sketch shows and does while drawn, turned on and off by keys (D167); kept from one
/// sketch to the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Modes {
    /// Element names.
    pub names: bool,
    /// The badges of geometric constraints.
    pub badges: bool,
    /// The dimensions' labels (the dimension tool shows them anyway).
    pub dimensions: bool,
    /// A line drawn takes the constraint it leans to: horizontal, vertical, parallel,
    /// perpendicular.
    pub infer: bool,
    /// A library element with presets is placed by one of them, picked from a list (D176).
    pub presets: bool,
}

impl Default for Modes {
    fn default() -> Self {
        Self { names: true, badges: true, dimensions: true, infer: true, presets: false }
    }
}

pub struct SketchEdit {
    pub feature: String,
    pub context: Context,
    /// The feature as `inspect` lists it, with the current drag applied.
    pub json: Json,
    /// Parameter values, for the expressions of dimensions.
    pub params: BTreeMap<String, f64>,
    pub placed: Result<Placed, String>,
    /// The regions the profiles bound, as triangles in sketch coordinates: filled, holes left
    /// open, so a hole pushed out of its outline shows as the disc it becomes.
    pub fill: Vec<[[f64; 2]; 3]>,
    /// Cached flattened text outline loops for fast 2D rendering in the sketch editor.
    pub text_loops: Vec<Vec<[f64; 2]>>,
    /// Warnings produced while building text stencil bridges.
    pub text_warnings: Vec<String>,
    /// Export options for sketch DXF (bridges, engraving hatch, curve mode).
    pub dxf_opts: datum_ops::SketchDxfOptions,
    pub camera: SketchCamera,
    /// The view turned away from the plane while projecting (D248), none: the sketch's own.
    pub turned: Option<crate::turned::Turned>,
    pub hover: Option<Pick>,
    pub selected: Vec<Pick>,
    /// What is being dragged.
    pub drag: Option<Drag>,
    /// The selection frame being dragged.
    pub frame: Option<SelectFrame>,
    pub modes: Modes,
    /// The drawing tool and what it has drawn so far.
    pub draft: Draft,
    /// The field by the cursor (a value typed while drawing, a dimension's value), and a new
    /// dimension that would over-constrain the sketch.
    pub field: Option<crate::dims::Field>,
    pub conflict: Option<crate::dims::Conflict>,
    /// Why the last command did nothing (a section that cannot be projected), until the next.
    pub notice: Option<String>,
}

/// The parts a drag step that would turn a tangency over is taken in (D241).
const DRAG_PARTS: usize = 8;
/// While the dragged points cannot go under the cursor, the frames between two tries (D242).
const HELD_RETRY: usize = 8;

/// What a drag moves: the sketch's own points, each from where it stood, by the cursor's way
/// from where it was grabbed. One point is grabbed where it stands: it goes under the cursor.
pub struct Drag {
    points: Vec<(String, [f64; 2])>,
    grab: [f64; 2],
    /// The own points as drawn before the drag: what it changes is written when it ends.
    drawn: BTreeMap<String, [f64; 2]>,
    /// What a single dragged point is held on now: tied to it when the drag ends.
    onto: Option<Join>,
    /// Where the last frame put the cursor: the same place again changes nothing.
    last: Option<[f64; 2]>,
    /// Frames since the dragged points last went under the cursor: while they cannot, the next
    /// frames go straight to the nearest placement, the cursor's place tried again now and then.
    held: usize,
}

/// What a dragged point is dropped onto (D209): another point, or the middle of a line or an
/// arc (D210).
#[derive(Clone, Debug, PartialEq)]
enum Join {
    Point(String),
    Middle(String),
}

/// A selection frame: where it began and where the cursor is, pixels from the middle of the
/// view; `touching` when it takes what it touches whichever way it is dragged (the dimension
/// tool), not only to the left.
#[derive(Clone, Copy, Debug)]
pub struct SelectFrame {
    pub ends: [(f64, f64); 2],
    pub touching: bool,
}

impl SelectFrame {
    /// Whether it takes whatever it touches, rather than only what lies wholly inside.
    fn crossing(&self) -> bool {
        self.touching || self.ends[1].0 < self.ends[0].0
    }
}

/// What a geometric constraint's badge shows: drawn in lines, as the window's font has few of
/// the symbols (∥, ⊥).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Glyph {
    Horizontal,
    Vertical,
    Parallel,
    Perpendicular,
    Collinear,
    Equal,
    Fix,
    Coincident,
    Tangent,
    On,
    Midpoint,
    Symmetric,
    Concentric,
    /// A group's badge: the corners of a frame.
    Group,
    /// A pattern's badge: squares in rows.
    Pattern,
}

/// A geometric constraint's badge by one of the elements it ties: the constraint, its glyph,
/// and where it stands, pixels from the middle of the view.
#[derive(Clone, Debug, PartialEq)]
pub struct Badge {
    pub pick: Pick,
    pub glyph: Glyph,
    pub at: (f64, f64),
}

/// A badge's side, pixels.
const BADGE: f64 = 14.0;

/// The glyph of a geometric constraint and the elements its badges stand by; None for a
/// dimension, which has its label.
fn glyph_of(c: &Json) -> Option<(Glyph, Vec<String>)> {
    let names = |key: &str| -> Vec<String> {
        match &c[key] {
            Json::String(n) => vec![n.clone()],
            Json::Array(a) => a.iter().filter_map(|n| n.as_str().map(str::to_string)).collect(),
            _ => Vec::new(),
        }
    };
    let line_or_points = || if c["line"].is_string() { names("line") } else { names("points") };
    let (g, on) = match c["type"].as_str()? {
        "horizontal" => (Glyph::Horizontal, line_or_points()),
        "vertical" => (Glyph::Vertical, line_or_points()),
        "parallel" => (Glyph::Parallel, names("lines")),
        "perpendicular" => (Glyph::Perpendicular, names("lines")),
        "collinear" => (Glyph::Collinear, names("lines")),
        "equal" => (Glyph::Equal, names("lines")),
        "equal_radius" => (Glyph::Equal, names("curves")),
        "fix" => (Glyph::Fix, names("point")),
        "coincident" => (Glyph::Coincident, names("points").into_iter().take(1).collect()),
        "tangent" => (Glyph::Tangent, names("curves")),
        "on" => (Glyph::On, names("point")),
        "midpoint" => (Glyph::Midpoint, names("point")),
        "symmetric" => (Glyph::Symmetric, names("points")),
        "concentric" => (Glyph::Concentric, names("curves")),
        _ => return None,
    };
    Some((g, on))
}

/// Draws glyph `g` in a badge centred at `c`.
pub(crate) fn paint_glyph(painter: &egui::Painter, c: egui::Pos2, g: Glyph, colour: egui::Color32) {
    let s = 4.5;
    let p = |x: f32, y: f32| c + egui::vec2(x * s, y * s);
    let stroke = egui::Stroke::new(1.3, colour);
    let line = |a: (f32, f32), b: (f32, f32)| {
        painter.line_segment([p(a.0, a.1), p(b.0, b.1)], stroke);
    };
    match g {
        Glyph::Horizontal => line((-1.0, 0.0), (1.0, 0.0)),
        Glyph::Vertical => line((0.0, -1.0), (0.0, 1.0)),
        Glyph::Parallel => {
            line((-0.8, 1.0), (-0.1, -1.0));
            line((0.1, 1.0), (0.8, -1.0));
        }
        Glyph::Perpendicular => {
            line((-1.0, 1.0), (1.0, 1.0));
            line((0.0, 1.0), (0.0, -1.0));
        }
        Glyph::Collinear => {
            for x in [-1.0, -0.2, 0.6] {
                line((x, 0.0), (x + 0.4, 0.0));
            }
        }
        Glyph::Equal => {
            line((-1.0, -0.4), (1.0, -0.4));
            line((-1.0, 0.4), (1.0, 0.4));
        }
        Glyph::Fix => {
            painter.rect_stroke(egui::Rect::from_two_pos(p(-0.8, -0.1), p(0.8, 1.0)), 0.0, stroke, egui::StrokeKind::Middle);
            line((-0.5, -0.1), (-0.5, -0.8));
            line((-0.5, -0.8), (0.5, -0.8));
            line((0.5, -0.8), (0.5, -0.1));
        }
        Glyph::Coincident => {
            painter.rect_filled(egui::Rect::from_center_size(c, egui::vec2(s, s)), 0.0, colour);
        }
        Glyph::Tangent => {
            painter.circle_stroke(p(0.0, 0.35), 0.65 * s, stroke);
            line((-1.0, -0.3), (1.0, -0.3));
        }
        Glyph::On => {
            painter.circle_stroke(c, 0.8 * s, stroke);
            painter.circle_filled(p(0.0, -0.8), 0.35 * s, colour);
        }
        Glyph::Midpoint => {
            line((-0.9, 0.7), (0.9, 0.7));
            line((0.9, 0.7), (0.0, -0.8));
            line((0.0, -0.8), (-0.9, 0.7));
        }
        Glyph::Symmetric => {
            for x in [-1.0, 1.0] {
                line((x, -1.0), (x, 1.0));
                line((x, -1.0), (x * 0.5, -1.0));
                line((x, 1.0), (x * 0.5, 1.0));
            }
        }
        Glyph::Concentric => {
            painter.circle_stroke(c, 0.95 * s, stroke);
            painter.circle_stroke(c, 0.4 * s, stroke);
        }
        Glyph::Group => {
            for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                line((x, y), (x * 0.3, y));
                line((x, y), (x, y * 0.3));
            }
        }
        Glyph::Pattern => {
            for x in [-0.7, 0.7] {
                for y in [-0.7, 0.7] {
                    painter.rect_filled(egui::Rect::from_center_size(p(x, y), egui::vec2(0.6 * s, 0.6 * s)), 0.0, colour);
                }
            }
        }
    }
}

/// Pixels within which the cursor is on a point, and on a curve or a label.
const NEAR_POINT: f64 = 8.0;
/// How far around a label's text its hit reaches (D287): the size's line is thin, the text alone
/// is a small target.
const NEAR_LABEL: f64 = 7.0;
const NEAR_CURVE: f64 = 6.0;

const DEFINED: egui::Color32 = egui::Color32::from_rgb(24, 26, 30);
const FREE: egui::Color32 = egui::Color32::from_rgb(30, 90, 210);
/// `FREE` as panel text: lighter on the dark theme, where `FREE` is too dim to read.
pub fn free_text(ui: &egui::Ui) -> egui::Color32 {
    if ui.visuals().dark_mode { egui::Color32::from_rgb(110, 160, 255) } else { FREE }
}
const PROJECTED: egui::Color32 = egui::Color32::from_rgb(150, 110, 20);
const SELECTED: egui::Color32 = egui::Color32::from_rgb(235, 110, 20);
const DIMENSION: egui::Color32 = egui::Color32::from_rgb(20, 120, 60);
const NAME: egui::Color32 = egui::Color32::from_rgb(110, 110, 120);
/// A pattern's copies: drawn by the pattern, not by hand.
/// What the measure tool took (D177): not a dimension's colour, it changes nothing.
const MEASURE: egui::Color32 = egui::Color32::from_rgb(150, 50, 190);
const COPY: egui::Color32 = egui::Color32::from_rgb(90, 100, 120);
const FILL: egui::Color32 = egui::Color32::from_rgba_unmultiplied_const(60, 110, 200, 45);

/// A label as shown: its pixel offset from the middle of the picture, and its size.
pub type Laid = (Label, (f64, f64), (f64, f64));

/// A dimension's or reference dimension's label: what it picks, where, and its text.
/// Segments in sketch coordinates.
pub type Segments = Vec<[[f64; 2]; 2]>;

pub struct Label {
    pub pick: Pick,
    pub at: [f64; 2],
    /// The dimension line: what the dimension is between, seen without hovering it (D243).
    pub line: Segments,
    pub text: String,
    /// What kind of dimension it is, by a sign before the text: the window's font has no ⌒,
    /// ↔, ↕ or ∠.
    pub sign: Option<Sign>,
}

/// A dimension's sign: an arc's length, a horizontal or vertical distance, an angle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sign {
    Arc,
    Horizontal,
    Vertical,
    Angle,
}

impl Sign {
    /// The sign of a dimension of type `kind`, if it has one.
    fn of(kind: &Json) -> Option<Sign> {
        match kind.as_str()? {
            "arc_length" => Some(Sign::Arc),
            "horizontal_distance" => Some(Sign::Horizontal),
            "vertical_distance" => Some(Sign::Vertical),
            "angle" | "arc_angle" => Some(Sign::Angle),
            _ => None,
        }
    }

    /// Draws the sign in the room `r` before a label's text, in `colour`.
    fn paint(self, painter: &egui::Painter, r: egui::Rect, colour: egui::Color32) {
        let stroke = egui::Stroke::new(1.2, colour);
        let (c, s) = (r.center(), r.width().min(r.height()) * 0.4);
        let line = |a: egui::Pos2, b: egui::Pos2| {
            painter.line_segment([a, b], stroke);
        };
        // A double arrow from `a` to `b`.
        let arrow = |a: egui::Pos2, b: egui::Pos2| {
            line(a, b);
            let u = (b - a).normalized() * (s * 0.6);
            let n = egui::vec2(-u.y, u.x) * 0.6;
            for (tip, back) in [(a, u), (b, -u)] {
                line(tip, tip + back + n);
                line(tip, tip + back - n);
            }
        };
        match self {
            Sign::Arc => {
                let centre = c + egui::vec2(0.0, s * 0.6);
                let pts = (0..=8).map(|k| {
                    let (sn, co) = libm::sincosf(std::f32::consts::PI * (0.15 + 0.7 * k as f32 / 8.0));
                    centre + egui::vec2(s * co, -s * sn)
                });
                painter.add(egui::Shape::line(pts.collect(), stroke));
            }
            Sign::Horizontal => arrow(c - egui::vec2(s, 0.0), c + egui::vec2(s, 0.0)),
            Sign::Vertical => arrow(c - egui::vec2(0.0, s), c + egui::vec2(0.0, s)),
            Sign::Angle => {
                let corner = c + egui::vec2(-s, s);
                line(corner, c + egui::vec2(s, s));
                line(corner, c + egui::vec2(s * 0.6, -s));
            }
        }
    }
}

/// The room for a dimension's sign before its text, in pixels.
const SIGN: f64 = 12.0;

impl SketchEdit {
    /// Starts editing feature `feature`, listed as `json`, viewed whole in a picture of width /
    /// height `aspect`; `scene` is the model's middle and size, for an empty sketch.
    pub fn new(feature: String, context: Context, json: Json, params: BTreeMap<String, f64>, scene: Option<(datum_math::Vec3, f64)>) -> Self {
        let camera = SketchCamera {
            frame: [
                datum_math::Vec3::ZERO,
                datum_math::Vec3::new(1.0, 0.0, 0.0),
                datum_math::Vec3::new(0.0, 1.0, 0.0),
                datum_math::Vec3::new(0.0, 0.0, 1.0),
            ],
            center: [0.0; 2],
            half_height: 50.0,
        };
        let mut s = Self {
            feature,
            context,
            json,
            params,
            placed: Err(String::new()),
            fill: Vec::new(),
            text_loops: Vec::new(),
            text_warnings: Vec::new(),
            dxf_opts: datum_ops::SketchDxfOptions { curves: datum_ops::DxfCurveMode::Arc, ..datum_ops::SketchDxfOptions::default() },
            camera,
            turned: None,
            hover: None,
            selected: Vec::new(),
            drag: None,
            frame: None,
            modes: Modes::default(),
            draft: Draft::default(),
            field: None,
            conflict: None,
            notice: None,
        };
        s.solve();
        // A new sketch shows what there is to project, however small it starts (D220).
        let new = s.drawn().is_empty() && s.projections().is_empty();
        s.fit(scene, new);
        s
    }

    /// Looks at the whole sketch, and with `around` at what it can project; at the model's middle
    /// when that is a point.
    pub fn fit(&mut self, scene: Option<(datum_math::Vec3, f64)>, around: bool) {
        let Ok(p) = &self.placed else { return };
        self.camera.frame = p.frame;
        // With `around`, what it can project too (the sketches and bodies before it, D220).
        let around = self.draft.projectable.iter().filter(|_| around).flat_map(|c| c.shape.polylines()).flatten();
        let pts: Vec<[f64; 2]> = p.solved.points.values().map(|v| [v.x, v.y]).chain(around).collect();
        let [o, x, y, _] = p.frame;
        let lo = pts.iter().fold([f64::INFINITY; 2], |m, p| [m[0].min(p[0]), m[1].min(p[1])]);
        let hi = pts.iter().fold([f64::NEG_INFINITY; 2], |m, p| [m[0].max(p[0]), m[1].max(p[1])]);
        let half = 0.5 * (hi[0] - lo[0]).max(hi[1] - lo[1]);
        match scene {
            // Nothing but a point: the scene around it.
            Some((middle, radius)) if half.is_nan() || half <= 0.0 => {
                self.camera.center = [(middle - o).dot(x), (middle - o).dot(y)];
                self.camera.half_height = radius.max(f64::MIN_POSITIVE);
            }
            _ => {
                self.camera.center = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5];
                self.camera.half_height = if half > 0.0 { half * 1.4 } else { 10.0 };
            }
        }
    }

    /// Whether it lies on a sheet's flat blank, edited in the flat pattern pane.
    pub fn on_blank(&self) -> bool {
        !self.json["flat"].is_null()
    }

    /// What P projects into a sketch on the blank (D222): the lines of the blank it lies on (its
    /// coordinates are the blank's), each by its name; the outline and the bend lines unless
    /// projected whole already.
    fn blank_projectable(&self, placed: &Placed) -> Vec<crate::draw::Projectable> {
        use crate::draw::{Flat, Projectable};
        let Some((first, body)) = self.context.inputs.first() else { return Vec::new() };
        let Some(Ok(blank)) = placed.k_factor.map(|k| body.unfold_sheet(self.json["flat"] == "back", k)) else { return Vec::new() };
        let whole = |group: &str| self.json["project"].as_object().is_some_and(|m| m.values().any(|p| p["blank"] == group));
        let take =
            |id: TopoId, shape: Flat| Projectable { from: first.clone(), entry: ("blank", format!("{id:?}")), shape, height: 0.0, world: Vec::new() };
        let pieces = blank.pieces.iter().zip(&blank.ids).enumerate().filter(|(i, _)| !(whole("outline") && blank.outer.contains(i)));
        let bends = blank.bend_geometry().filter(|_| !whole("bends"));
        let shape = |piece: &datum_ops::FlatPiece| match piece {
            datum_ops::FlatPiece::Line(a, b) => Flat::Line([a.x, a.y], [b.x, b.y]),
            datum_ops::FlatPiece::Arc { center, radius, start, end } => {
                let sweep = (end - start).rem_euclid(TAU);
                Flat::Arc { c: [center.x, center.y], r: *radius, start: *start, sweep: if sweep == 0.0 { TAU } else { sweep } }
            }
            datum_ops::FlatPiece::Circle { center, radius } => Flat::Arc { c: [center.x, center.y], r: *radius, start: 0.0, sweep: TAU },
            datum_ops::FlatPiece::Polyline(pts) => Flat::Polyline(pts.iter().map(|q| [q.x, q.y]).collect()),
            datum_ops::FlatPiece::Spline { degree, control_points, .. } => {
                Flat::Polyline(datum_ops::FlatPiece::sample_spline(*degree, control_points, 12).into_iter().map(|q| [q.x, q.y]).collect())
            }
        };
        pieces.map(|(_, (piece, &id))| take(id, shape(piece))).chain(bends.map(|(id, piece, _)| take(id, shape(&piece)))).collect()
    }

    /// Looks at the blank of `size`, its corner at the origin, in a picture of width / height `aspect`.
    pub fn fit_blank(&mut self, size: [f64; 2], aspect: f64) {
        self.camera.center = [size[0] * 0.5, size[1] * 0.5];
        self.camera.half_height = (size[1] * 0.5).max(size[0] * 0.5 / aspect.max(1e-6)).max(f64::MIN_POSITIVE) * 1.1;
    }

    /// Takes the feature as the model now has it, unless a point is being dragged.
    pub fn refresh(&mut self, context: Context, json: Json, params: BTreeMap<String, f64>) {
        if self.drag.is_some() {
            return;
        }
        // Other features to project from, or the same changed: what can be projected is found again.
        let same = |a: &[(String, ValueRef)], b: &[(String, ValueRef)]| {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.0 == y.0 && x.1.hash() == y.1.hash())
        };
        // On the blank, what is projected already (the outline, the bend lines) is offered no more.
        if !same(&self.context.sources, &context.sources)
            || (self.on_blank() && (self.json["project"] != json["project"] || self.json["k_factor"] != json["k_factor"]))
        {
            self.draft.projectable_on = None;
        }
        (self.context, self.json, self.params) = (context, json, params);
        self.solve();
    }

    /// The feature's operation, from its JSON.
    fn op(&self) -> Result<Op, String> {
        let mut fields = self.json.as_object().cloned().unwrap_or_default();
        // The editor keeps the inspected feature, while Op accepts only operation parameters.
        for key in ["name", "inputs", "title", "enabled", "metadata", "status", "warnings", "error"] {
            fields.remove(key);
        }
        serde_json::from_value(Json::Object(fields)).map_err(|e| e.to_string())
    }

    /// Solves and places the sketch as the model would.
    pub fn solve(&mut self) {
        self.set(self.placed_with(&[], false));
    }

    /// Takes a solution, and the regions its profiles bound: the model's own (the regions an
    /// extrusion would sweep), triangulated as a face of a body one unit thick.
    fn set(&mut self, placed: Result<Placed, String>) {
        self.fill = placed.as_ref().ok().and_then(|p| fill(self.context.id, p)).unwrap_or_default();
        self.text_loops.clear();
        self.text_warnings.clear();
        if let Ok(p) = &placed
            && let Ok(Op::Sketch { sketch, .. }) = self.op()
            && !sketch.texts.is_empty()
        {
            let lookup = |n: &str| self.params.get(n).copied().ok_or_else(|| datum_math::expr::ExprError::Unknown(n.to_string()));
            if let Ok(resolved) = sketch.resolve(&lookup) {
                for (name, text) in &resolved.texts {
                    let Some(&anchor) = p.solved.points.get(&text.at) else { continue };
                    match datum_sketch::text_outlines(text, anchor) {
                        Ok(out) => {
                            self.text_warnings.extend(out.warnings);
                            for lp in out.loops {
                                let mut pts = Vec::with_capacity(lp.len() * 4);
                                if let Some(first) = lp.first() {
                                    let s = first.start();
                                    pts.push([s.x, s.y]);
                                }
                                let mut buf = Vec::new();
                                for seg in lp {
                                    buf.clear();
                                    seg.flatten_into(10, &mut buf);
                                    for q in &buf {
                                        pts.push([q.x, q.y]);
                                    }
                                }
                                if pts.len() >= 2 {
                                    self.text_loops.push(pts);
                                }
                            }
                        }
                        Err(e) => self.text_warnings.push(format!("{name}: {e}")),
                    }
                }
            }
        }
        if let Ok(p) = &placed
            && self.draft.projectable_on != Some(p.frame)
        {
            self.draft.projectable =
                if self.on_blank() { self.blank_projectable(p) } else { projectable(&self.context.sources, p, self.turned.is_some()) };
            self.draft.projectable_on = Some(p.frame);
        }
        self.placed = placed;
    }

    /// Current text blocks in this sketch.
    pub fn texts(&self) -> BTreeMap<String, datum_sketch::Text> {
        match self.op() {
            Ok(Op::Sketch { sketch, .. }) => sketch.texts,
            _ => BTreeMap::new(),
        }
    }

    /// Add a new text block (anchored at the selected point, or a new point at camera center).
    pub fn add_text(&mut self) -> Json {
        let mut patch = serde_json::Map::new();
        let at = self
            .selected
            .iter()
            .find_map(|p| match p {
                Pick::Point(n) => Some(n.clone()),
                _ => None,
            })
            .unwrap_or_else(|| {
                let mut i = 1usize;
                let existing = self.json["sketch"]["points"].as_object();
                let name = loop {
                    let cand = format!("t{i}");
                    if existing.is_none_or(|m| !m.contains_key(&cand)) {
                        break cand;
                    }
                    i += 1;
                };
                let c = self.camera.center;
                patch.insert("points".into(), json!({ name.clone(): [c[0], c[1]] }));
                name
            });
        let mut i = 1usize;
        let existing_texts = self.json["sketch"]["texts"].as_object();
        let name = loop {
            let cand = format!("text{i}");
            if existing_texts.is_none_or(|m| !m.contains_key(&cand)) {
                break cand;
            }
            i += 1;
        };
        let default_font = datum_sketch::text::available_fonts().into_iter().next().unwrap_or_else(|| "GOST2.304-81TypeB-Regular".to_string());
        let text = datum_sketch::Text {
            at,
            text: "TEXT".to_string(),
            font: default_font,
            height: 5.0.into(),
            angle: 0.0.into(),
            align: datum_sketch::TextAlign::Center,
            valign: datum_sketch::TextVAlign::Middle,
            line_spacing: 1.35.into(),
            bridge_width: Some(1.0.into()),
            bridge_count: 1,
        };
        patch.insert("texts".into(), json!({ name: text }));
        self.apply(patch)
    }

    /// Replace an existing text block in the sketch.
    pub fn update_text(&mut self, name: &str, text: &datum_sketch::Text) -> Json {
        let mut patch = serde_json::Map::new();
        patch.insert("texts".into(), json!({ name: text }));
        self.apply(patch)
    }

    /// Remove a text block from the sketch.
    pub fn remove_text(&mut self, name: &str) -> Json {
        let mut patch = serde_json::Map::new();
        patch.insert("texts".into(), json!({ name: Json::Null }));
        self.apply(patch)
    }

    /// The view turned, or the sketch's own again: what can be projected is found anew, every
    /// edge when turned (D248).
    pub fn set_turned(&mut self, turned: Option<crate::turned::Turned>) {
        self.turned = turned;
        self.draft.projectable_on = None;
        self.solve();
    }

    /// Applies an `edit_sketch` patch drawn in the window at once, without waiting for the
    /// model, and returns it as the command's parameters.
    pub fn apply(&mut self, mut patch: serde_json::Map<String, Json>) -> Json {
        self.notice = None;
        if let Some(fields) = self.json.as_object_mut() {
            let _ = datum_model::patch_sketch(fields, &patch);
        }
        self.solve();
        patch.insert("name".into(), json!(self.feature));
        Json::Object(patch)
    }

    /// The sketch solved and placed, with points `pins` held where given (a drag); `quick`: a
    /// conflict not named, only found.
    fn placed_with(&self, pins: &[(String, [f64; 2])], quick: bool) -> Result<Placed, String> {
        let lookup = |n: &str| self.params.get(n).copied().ok_or_else(|| datum_math::expr::ExprError::Unknown(n.to_string()));
        let mut op = self.op()?;
        if let Op::Sketch { sketch, .. } = &mut op {
            sketch.quick = quick;
            for (n, at) in pins {
                sketch.constraints.push(datum_sketch::Constraint::Fix { point: n.clone(), at: Some(datum_math::Vec2::new(at[0], at[1])) });
            }
        }
        let op = op.resolve(&lookup)?;
        // Its inputs as the model will make them of its projections, drawn ahead of it.
        let now: Vec<String> = self.context.inputs.iter().map(|(n, _)| n.clone()).collect();
        let on_plane = self.context.inputs.first().is_some_and(|(_, v)| matches!(**v, Value::Plane(_)));
        let names = datum_model::sketch_inputs(&op, &now, on_plane);
        let value = |n: &str| self.context.inputs.iter().chain(&self.context.sources).find(|(m, _)| m == n).map(|(_, v)| v.as_ref());
        let inputs = names.iter().map(|n| value(n).ok_or_else(|| format!("no feature `{n}` to project from"))).collect::<Result<Vec<_>, _>>()?;
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        match op.eval_named(self.context.id, &inputs, &names).map_err(|e| e.to_string())? {
            Value::Sketch(p) => Ok(*p),
            _ => Err("not a sketch".into()),
        }
    }

    /// The sketch's own points (not projections'), by name, as drawn.
    fn drawn(&self) -> BTreeMap<String, [f64; 2]> {
        self.json["sketch"]["points"]
            .as_object()
            .map(|m| m.iter().filter_map(|(n, v)| Some((n.clone(), [v[0].as_f64()?, v[1].as_f64()?]))).collect())
            .unwrap_or_default()
    }

    /// What is projected already: the feature (none: the first input) and the edge, vertex,
    /// face or element of it, or `section`.
    pub(crate) fn projected(&self) -> BTreeSet<(String, String)> {
        let first = self.context.inputs.first().map(|(n, _)| n.clone()).unwrap_or_default();
        let entries = self.json["project"].as_object().into_iter().flat_map(|m| m.values());
        entries
            .filter_map(|p| {
                let what = p["id"]
                    .as_str()
                    .or(p["element"].as_str())
                    .or(p["face"].as_str())
                    .or(p["blank"].as_str())
                    .or((p["section"] == true).then_some("section"))?;
                Some((p["from"].as_str().map_or_else(|| first.clone(), String::from), what.to_string()))
            })
            .collect()
    }

    fn projections(&self) -> Vec<String> {
        self.json["project"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default()
    }

    /// The projection a name is of: the projection itself or one of its points.
    /// What dimension or constraint `pick` ties: its points and curves, as picks; nothing for
    /// any other pick.
    pub fn referred(&self, pick: &Pick) -> Vec<Pick> {
        let sketch = &self.json["sketch"];
        let c = match pick {
            Pick::Constraint(k) => &sketch["constraints"][*k],
            Pick::Measure(n) => &sketch["measures"][n],
            _ => return Vec::new(),
        };
        let mut out = Vec::new();
        for (key, point) in
            [("point", true), ("points", true), ("line", false), ("lines", false), ("arc", false), ("curve", false), ("curves", false)]
        {
            let names: Vec<&str> = match &c[key] {
                Json::String(n) => vec![n.as_str()],
                Json::Array(v) => v.iter().filter_map(Json::as_str).collect(),
                _ => continue,
            };
            for n in names {
                out.push(match self.projection_of(n) {
                    Some(p) => Pick::Projection(p),
                    None if point => Pick::Point(n.to_string()),
                    None => Pick::Curve(n.to_string()),
                });
            }
        }
        out
    }

    fn projection_of(&self, name: &str) -> Option<String> {
        self.projections().into_iter().find(|p| name == p || name.strip_prefix(p.as_str()).is_some_and(|r| r.starts_with('.')))
    }

    /// The groups, by name: the elements each holds.
    pub fn groups(&self) -> BTreeMap<String, Vec<String>> {
        serde_json::from_value(self.json["sketch"]["groups"].clone()).unwrap_or_default()
    }

    /// What group `g` holds, as picks: its points and curves.
    pub fn group_picks(&self, g: &str) -> Vec<Pick> {
        let points = &self.json["sketch"]["points"];
        let members = self.groups().remove(g).unwrap_or_default();
        members.into_iter().map(|n| if points.get(&n).is_some() { Pick::Point(n) } else { Pick::Curve(n) }).collect()
    }

    /// The copies of pattern `name`, as picks: what a click on its badge selects.
    pub fn pattern_copies(&self, name: &str) -> Vec<Pick> {
        let Ok(p) = &self.placed else { return Vec::new() };
        p.patterns
            .iter()
            .filter(|c| c.name == name)
            .flat_map(|c| c.at.iter().filter(|(k, _)| !(c.source && *k == [0, 0])).map(|(k, _)| Pick::Copy(c.name.clone(), *k)))
            .collect()
    }

    /// The group whose elements are exactly those selected, if one is.
    pub fn selected_group(&self) -> Option<String> {
        self.groups().into_keys().find(|g| {
            let held = self.group_picks(g);
            held.len() == self.selected.len() && held.iter().all(|p| self.selected.contains(p))
        })
    }

    /// `edit_sketch` parameters grouping the selected points and curves under a new name.
    pub fn group_selection(&mut self) -> Option<Json> {
        let members: Vec<&String> = self
            .selected
            .iter()
            .filter_map(|p| match p {
                Pick::Point(n) if n != datum_ops::ORIGIN => Some(n),
                Pick::Curve(n) => Some(n),
                _ => None,
            })
            .collect();
        if members.is_empty() {
            return None;
        }
        let mut patch = datum_model::SketchPatch::new(&self.json);
        let name = patch.fresh("g");
        patch.set("groups", &name, json!(members));
        Some(self.apply(patch.done()?))
    }

    /// `edit_sketch` parameters turning the selected curves into construction geometry, or back
    /// into profile geometry when all of them are construction already; none if no curve is
    /// selected. A projected curve too (D214): construction is its default, `false` puts it in
    /// the profile.
    pub fn toggle_construction(&mut self) -> Option<Json> {
        let sketch = &self.json["sketch"];
        let own: Vec<(&str, &String)> = self
            .selected
            .iter()
            .filter_map(|p| if let Pick::Curve(n) = p { Some(n) } else { None })
            .filter_map(|n| ["lines", "arcs", "circles"].into_iter().find(|k| sketch[*k].get(n).is_some()).map(|k| (k, n)))
            .collect();
        let placed = self.placed.as_ref().ok();
        let projected_construction = |n: &str| {
            placed.and_then(|p| {
                p.lines
                    .get(n)
                    .map(|l| l.construction)
                    .or(p.arcs.get(n).map(|a| a.construction))
                    .or(p.circles.get(n).map(|c| c.construction))
                    .or(p.ellipses.get(n).map(|e| e.construction))
            })
        };
        let projected: Vec<(&String, bool)> = self
            .selected
            .iter()
            .filter_map(|p| if let Pick::Projection(n) = p { Some(n) } else { None })
            .filter_map(|n| projected_construction(n).map(|c| (n, c)))
            .collect();
        if own.is_empty() && projected.is_empty() {
            return None;
        }
        let make = !(own.iter().all(|(k, n)| sketch[*k][n.as_str()]["construction"] == true) && projected.iter().all(|(_, c)| *c));
        let mut patch = serde_json::Map::new();
        for (k, n) in own {
            let mut curve = sketch[k][n.as_str()].clone();
            if let Some(fields) = curve.as_object_mut() {
                if make {
                    fields.insert("construction".into(), json!(true));
                } else {
                    fields.remove("construction");
                }
            }
            patch.entry(k).or_insert_with(|| json!({}))[n.as_str()] = curve;
        }
        for (n, _) in projected {
            let mut entry = self.json["project"][n.as_str()].clone();
            if let Some(fields) = entry.as_object_mut() {
                if make {
                    fields.remove("construction");
                } else {
                    fields.insert("construction".into(), json!(false));
                }
            }
            patch.entry("project").or_insert_with(|| json!({}))[n.as_str()] = entry;
        }
        Some(self.apply(patch))
    }

    /// `edit_sketch` parameters projecting the section of every body before the sketch that its
    /// plane crosses (D216, Inventor's Project Cut Edges), none projected yet; none if there is
    /// none, and why, if a body's section cannot be projected.
    pub fn project_sections(&mut self) -> Result<Option<Json>, String> {
        let Ok(placed) = &self.placed else { return Ok(None) };
        let frame = placed.frame;
        let done = self.projected();
        let mut patch = datum_model::SketchPatch::new(&self.json);
        let mut why = Vec::new();
        for (from, v) in &self.context.sources {
            let Some(body) = v.body().filter(|_| !done.contains(&(from.clone(), "section".into()))) else { continue };
            match datum_ops::crosses(body, &frame) {
                Ok(true) => {
                    let n = patch.fresh("cut");
                    patch.set("project", &n, json!({"from": from, "section": true}));
                }
                Ok(false) => {}
                Err(e) => why.push(format!("{from}: {e}")),
            }
        }
        match patch.done() {
            Some(p) => Ok(Some(self.apply(p))),
            None if why.is_empty() => Ok(None),
            None => Err(why.join("; ")),
        }
    }

    /// `edit_sketch` parameters taking group `g` apart: its elements stay.
    pub fn ungroup(&mut self, g: &str) -> Json {
        let mut patch = serde_json::Map::new();
        patch.insert("groups".into(), json!({ g: null }));
        self.apply(patch)
    }

    /// The sketch's own points of `picks`: the points, and the ends and centres of curves.
    fn points_of(&self, picks: &[Pick]) -> BTreeSet<String> {
        let sketch = &self.json["sketch"];
        let drawn = self.drawn();
        let mut out = BTreeSet::new();
        for p in picks {
            if let Pick::Group(g) = p {
                out.extend(self.points_of(&self.group_picks(g)));
                continue;
            }
            let names: Vec<&Json> = match p {
                Pick::Point(n) => {
                    out.insert(n.clone());
                    Vec::new()
                }
                Pick::Curve(n) => ["lines", "arcs", "circles"]
                    .iter()
                    .filter_map(|k| sketch[*k].get(n))
                    .flat_map(|c| ["from", "to", "center", "through"].map(|e| &c[e]))
                    .collect(),
                _ => Vec::new(),
            };
            out.extend(names.into_iter().filter_map(|n| n.as_str().map(String::from)));
        }
        out.retain(|n| drawn.contains_key(n));
        out
    }

    /// Starts a drag from sketch point `at`, as in Inventor: of the selection, if what is under
    /// the cursor is in it (all its points go together); else of the point or curve under the
    /// cursor. Not if nothing of it can move.
    pub fn start_drag(&mut self, at: [f64; 2]) -> bool {
        let Some(hover) = self.hover.clone() else { return false };
        let Ok(placed) = &self.placed else { return false };
        let names = if self.selected.len() > 1 && self.selected.contains(&hover) {
            self.points_of(&self.selected)
        } else {
            self.points_of(std::slice::from_ref(&hover))
        };
        if !names.iter().any(|n| placed.solved.free.contains_key(n)) {
            return false;
        }
        let points: Vec<(String, [f64; 2])> =
            names.into_iter().filter_map(|n| placed.solved.points.get(&n).map(|q| [q.x, q.y]).map(|q| (n, q))).collect();
        let grab = match (&hover, &points[..]) {
            (Pick::Point(_), [(_, q)]) => *q,
            _ => at,
        };
        self.drag = Some(Drag { points, grab, drawn: self.drawn(), onto: None, last: None, held: 0 });
        true
    }

    /// Moves what is dragged by the cursor's way to sketch point `p`: its points keep their
    /// places among themselves, the rest follow. One point goes under the cursor if the
    /// constraints let it; if not, as far along the direction it is free in (D89). Failing that,
    /// the solver places them as drawn there (what holds them does not move). A single point
    /// within `within` of another point (not one at the other end of its own curve) goes onto it.
    pub fn drag_to(&mut self, p: [f64; 2], within: f64) {
        let onto = self.onto(p, within);
        let Some(drag) = &mut self.drag else { return };
        drag.onto = onto.as_ref().map(|(j, _)| j.clone());
        let p = onto.map_or(p, |(_, q)| q);
        if drag.last == Some(p) {
            return;
        }
        let from = drag.last.unwrap_or(drag.grab);
        // A step that would turn a tangency over (a fillet inside out) or leave the sketch
        // unsolved is taken in smaller ones, each from the last; one that still would is not
        // taken: the drag stops short.
        if self.drag_frame(p) {
            return;
        }
        for k in 1..=DRAG_PARTS {
            let t = k as f64 / DRAG_PARTS as f64;
            if !self.drag_frame([from[0] + (p[0] - from[0]) * t, from[1] + (p[1] - from[1]) * t]) {
                break;
            }
        }
    }

    /// One frame of a drag, the cursor at `p`: false, and nothing changed, if it would turn a
    /// tangency over or leave the sketch unsolved.
    fn drag_frame(&mut self, p: [f64; 2]) -> bool {
        let Some(drag) = &self.drag else { return false };
        let (dx, dy) = (p[0] - drag.grab[0], p[1] - drag.grab[1]);
        let pins: Vec<(String, [f64; 2])> = drag.points.iter().map(|(n, q)| (n.clone(), [q[0] + dx, q[1] + dy])).collect();
        let before = self.json["sketch"]["points"].clone();
        for (n, q) in &pins {
            self.json["sketch"]["points"][n] = json!(q);
        }
        // The cursor's place first; while the dragged points cannot go there, only every few
        // frames: a place that cannot be had costs a solve that fails. Then the step along the
        // direction they are free in (D89): of a single point, from the sketch solved without a
        // pin (with one it would have none, and frames would alternate); of more, the first held
        // to one, as the last frame found it, if none is held fast. Last, the sketch solved from
        // where the cursor put them: nearest it.
        let mut placed = if drag.held % HELD_RETRY == 0 { self.placed_with(&pins, true) } else { Err(String::new()) };
        let under = placed.is_ok();
        if placed.is_err() {
            let single = (pins.len() == 1).then(|| self.placed_with(&[], false));
            let free = match &single {
                Some(Ok(pl)) => Some(pl),
                Some(Err(_)) => None,
                None => self.placed.as_ref().ok(),
            };
            // Only if every dragged point can move at all: a step of one held fast cannot be had.
            let along = free
                .filter(|pl| pins.iter().all(|(n, _)| pl.solved.free.contains_key(n)))
                .and_then(|pl| pins.iter().find_map(|(n, q)| Some((pl.solved.points.get(n).copied()?, pl.solved.free.get(n).copied()??, *q))));
            let now = |n: &str| self.placed.as_ref().ok().and_then(|pl| pl.solved.points.get(n).copied());
            if let Some((at, d, q)) = along {
                let t = (q[0] - at.x) * d.x + (q[1] - at.y) * d.y;
                let step: Option<Vec<(String, [f64; 2])>> = match &single {
                    Some(_) => Some(pins.iter().map(|(n, _)| (n.clone(), [at.x + d.x * t, at.y + d.y * t])).collect()),
                    None => pins.iter().map(|(n, _)| now(n).map(|c| (n.clone(), [c.x + d.x * t, c.y + d.y * t]))).collect(),
                };
                if let Some(step) = step {
                    placed = self.placed_with(&step, true);
                }
            }
            if placed.is_err() {
                placed = match single {
                    Some(plain) => plain,
                    None => self.placed_with(&[], true),
                };
            }
        }
        // A quick solve counts no freedom: a drag changes none, the last frame's stands.
        if let (Ok(new), Ok(old)) = (&mut placed, &self.placed) {
            new.solved.dof = old.solved.dof;
            new.solved.free = old.solved.free.clone();
        }
        let breaks = match (&placed, &self.placed) {
            (Ok(new), Ok(old)) => self.sides(new) != self.sides(old),
            (Err(_), Ok(_)) => true,
            _ => false,
        };
        if breaks {
            self.json["sketch"]["points"] = before;
            return false;
        }
        // The next frame starts where this one left the points, not where they were drawn: what
        // follows the drag (a fillet) goes with it step by step (D241). The dragged points
        // themselves start where the cursor puts them.
        if let (Ok(pl), Some(drag)) = (&placed, &mut self.drag) {
            drag.last = Some(p);
            drag.held = if under { 0 } else { drag.held + 1 };
            for n in drag.drawn.keys().filter(|n| !drag.points.iter().any(|(d, _)| d == *n)) {
                if let Some(q) = pl.solved.points.get(n) {
                    self.json["sketch"]["points"][n] = json!([q.x, q.y]);
                }
            }
        }
        self.set(placed);
        true
    }

    /// The side each tangency at a shared end is on (D241): of a line and an arc, which side of
    /// the line the arc's centre is; of two arcs, whether they touch inside or outside. The
    /// solver's equation there only makes the radius square to the line, either way round.
    fn sides(&self, p: &Placed) -> Vec<bool> {
        let at = |n: &str| p.solved.points.get(n).map(|v| [v.x, v.y]);
        let curve = |n: &str| match (p.lines.get(n), p.arcs.get(n)) {
            (Some(l), _) => Some(([l.from.as_str(), l.to.as_str()], None)),
            (_, Some(a)) => Some(([a.from.as_str(), a.to.as_str()], Some(a.center.as_str()))),
            _ => None,
        };
        let mut out = Vec::new();
        for c in self.json["sketch"]["constraints"].as_array().into_iter().flatten().filter(|c| c["type"] == "tangent") {
            let (Some(x), Some(y)) = (c["curves"][0].as_str().and_then(curve), c["curves"][1].as_str().and_then(curve)) else { continue };
            let Some(q) = x.0.iter().find(|e| y.0.contains(e)).and_then(|e| at(e)) else { continue };
            let side = match (x, y) {
                (([a, b], None), (_, Some(c))) | ((_, Some(c)), ([a, b], None)) => {
                    let (Some(a), Some(b), Some(c)) = (at(a), at(b), at(c)) else { continue };
                    (b[0] - a[0]) * (c[1] - q[1]) - (b[1] - a[1]) * (c[0] - q[0]) > 0.0
                }
                ((_, Some(c1)), (_, Some(c2))) => {
                    let (Some(c1), Some(c2)) = (at(c1), at(c2)) else { continue };
                    (c1[0] - q[0]) * (c2[0] - q[0]) + (c1[1] - q[1]) * (c2[1] - q[1]) > 0.0
                }
                _ => continue,
            };
            out.push(side);
        }
        out
    }

    /// What a single point dragged to `p` would go onto: the nearest point or middle of a line or
    /// an arc within `within`, but not itself, a point it shares a curve with, one standing there,
    /// or the middle of its own curve.
    fn onto(&self, p: [f64; 2], within: f64) -> Option<(Join, [f64; 2])> {
        let drag = self.drag.as_ref()?;
        let [(dragged, _)] = &drag.points[..] else { return None };
        let placed = self.placed.as_ref().ok()?;
        let sketch = &self.json["sketch"];
        let mates: BTreeSet<&str> = ["lines", "arcs", "circles"]
            .iter()
            .flat_map(|k| sketch[*k].as_object().into_iter().flat_map(|m| m.values()))
            .map(|c| [c["from"].as_str(), c["to"].as_str(), c["center"].as_str(), c["through"].as_str()])
            .filter(|ends| ends.contains(&Some(dragged.as_str())))
            .flat_map(|ends| ends.into_iter().flatten())
            .collect();
        // Nor a point standing where a mate does (the origin under a line's other end): joining
        // it would shrink the curve to nothing.
        let at_mate = |q: &datum_math::Vec2| {
            mates
                .iter()
                .filter_map(|m| placed.solved.points.get(*m))
                .any(|m| *m != placed.solved.points[dragged] && libm::hypot(q.x - m.x, q.y - m.y) <= within)
        };
        let points = placed
            .solved
            .points
            .iter()
            .filter(|(n, q)| !mates.contains(n.as_str()) && *n != dragged && !at_mate(q))
            .map(|(n, q)| (Join::Point(n.clone()), [q.x, q.y]));
        let own = |c: &Json| ["from", "to", "center", "through"].iter().any(|e| c[*e].as_str() == Some(dragged.as_str()));
        let middles = placed
            .lines
            .keys()
            .chain(placed.arcs.keys())
            .filter(|n| !["lines", "arcs"].iter().any(|k| sketch[*k].get(n.as_str()).is_some_and(own)))
            .filter_map(|n| Self::middle(placed, n).map(|m| (Join::Middle(n.clone()), m)));
        // Points first: of a tie, the point.
        points
            .chain(middles)
            .map(|(j, q)| (libm::hypot(q[0] - p[0], q[1] - p[1]), j, q))
            .filter(|(d, ..)| *d <= within)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, j, q)| (j, q))
    }

    /// Ends the drag: `edit_sketch` parameters writing every own point where it now stands, and
    /// joining a single point to the one it was dropped on; None if nothing changed. The window
    /// keeps showing the same until the model comes back.
    pub fn end_drag(&mut self) -> Option<Json> {
        // Let go where the dragged points could not go lately: the cursor's place tried once more
        // (D242), so they end under it if they can.
        if let Some(d) = &mut self.drag
            && d.held > 0
            && let Some(p) = d.last
        {
            d.held = 0;
            d.last = None;
            self.drag_frame(p);
        }
        let drag = self.drag.take()?;
        let Ok(placed) = &self.placed else { return None };
        let mut patch = serde_json::Map::new();
        for (n, d) in drag.drawn {
            if let Some(s) = placed.solved.points.get(&n)
                && [s.x, s.y] != d
            {
                patch.insert(n.clone(), json!([s.x, s.y]));
            }
        }
        let join = drag.onto.zip(drag.points.first().map(|(n, _)| n.clone())).map(|(onto, n)| match onto {
            Join::Point(q) => json!({"type": "coincident", "points": [q, n]}),
            Join::Middle(l) => json!({"type": "midpoint", "point": n, "line": l}),
        });
        if patch.is_empty() && join.is_none() {
            return None;
        }
        let mut params = serde_json::Map::new();
        if !patch.is_empty() {
            params.insert("points".into(), Json::Object(patch));
        }
        if let Some(c) = join {
            params.insert("add_constraints".into(), json!([c]));
        }
        Some(self.apply(params))
    }

    /// `edit_sketch` parameters removing what is selected, or None if nothing is.
    pub fn delete(&self) -> Option<Json> {
        let mut params = serde_json::Map::new();
        let mut remove = |key: &str, n: &str| {
            params.entry(key).or_insert_with(|| json!({}))[n] = Json::Null;
        };
        let mut constraints = Vec::new();
        let sketch = &self.json["sketch"];
        for p in &self.selected {
            match p {
                // The model's origin is no point of the sketch's to remove.
                Pick::Point(n) if n == datum_ops::ORIGIN => {}
                Pick::Point(n) => remove("points", n),
                Pick::Curve(n) => {
                    let key = ["lines", "arcs", "circles"].into_iter().find(|k| sketch[k].get(n).is_some()).unwrap_or("lines");
                    remove(key, n);
                }
                Pick::Measure(n) => remove("measures", n),
                Pick::Projection(n) => remove("project", n),
                Pick::Constraint(k) => constraints.extend(sketch["constraints"].get(*k).cloned()),
                Pick::Group(_) | Pick::Copy(..) | Pick::Pattern(_) => {}
            }
        }
        // Copies removed are left out of their patterns.
        let copies: Vec<(String, [i64; 2])> =
            self.selected.iter().filter_map(|p| if let Pick::Copy(n, k) = p { Some((n.clone(), *k)) } else { None }).collect();
        for (name, pattern) in self.patterns_changed(&copies, |p, k| {
            let skip = p["skip"].as_array_mut();
            match skip {
                Some(s) => s.push(json!(k)),
                None => p["skip"] = json!([k]),
            }
        }) {
            params.entry("patterns").or_insert_with(|| json!({}))[name] = pattern;
        }
        if !constraints.is_empty() {
            params.insert("remove_constraints".into(), json!(constraints));
        }
        if params.is_empty() {
            return None;
        }
        params.insert("name".into(), json!(self.feature));
        Some(Json::Object(params))
    }

    /// The mirror tool taken up on the selection: kept as it began, the axis clicked next (D244).
    pub fn start_mirror(&mut self) {
        let picked = self.selected.clone();
        self.draft.take_up(crate::draw::Tool::Mirror);
        self.draft.mirrored = picked;
    }

    /// The patterns `copies` are of, each as its JSON with `change` made for each of its copies.
    pub fn patterns_changed(&self, copies: &[(String, [i64; 2])], mut change: impl FnMut(&mut Json, [i64; 2])) -> BTreeMap<String, Json> {
        let mut out: BTreeMap<String, Json> = BTreeMap::new();
        for (name, k) in copies {
            let Some(p) = self.json["sketch"]["patterns"].get(name) else { continue };
            change(out.entry(name.clone()).or_insert_with(|| p.clone()), *k);
        }
        out
    }

    /// The copy of a pattern under pixel offset `(dx, dy)`: the cursor taken back into the
    /// cell's place, near one of its curves. Not the cell itself.
    pub fn copy_at(&self, dx: f64, dy: f64, height: f64) -> Option<Pick> {
        self.copy_curve_at(dx, dy, height).map(|(c, k, _, _)| Pick::Copy(c.name.clone(), k))
    }

    /// [`Self::copy_at`], with where the copy goes and the curve of its cell the cursor is near.
    fn copy_curve_at(&self, dx: f64, dy: f64, height: f64) -> Option<(&datum_ops::Copies, [i64; 2], &datum_ops::Place, &String)> {
        let p = self.placed.as_ref().ok()?;
        let q = self.camera.at(dx, dy, height);
        let near = NEAR_CURVE * self.camera.per_pixel(height);
        for c in &p.patterns {
            let curves: Vec<(&String, Vec<[f64; 2]>)> = c.cell.iter().filter_map(|n| Some((n, Self::curve_points(p, n)?))).collect();
            let pts = curves.iter().flat_map(|(_, v)| v);
            let lo = pts.clone().fold([f64::INFINITY; 2], |m, v| [m[0].min(v[0]), m[1].min(v[1])]);
            let hi = pts.fold([f64::NEG_INFINITY; 2], |m, v| [m[0].max(v[0]), m[1].max(v[1])]);
            for (k, place) in c.at.iter().rev() {
                if c.source && *k == [0, 0] {
                    continue;
                }
                let (u, t) = ([q[0] - place.by.x, q[1] - place.by.y], place.turn);
                let v = (t.x * u[0] + t.y * u[1], t.x * u[1] - t.y * u[0]);
                if v.0 < lo[0] - near || v.0 > hi[0] + near || v.1 < lo[1] - near || v.1 > hi[1] + near {
                    continue;
                }
                if let Some((n, _)) =
                    curves.iter().find(|(_, pts)| pts.windows(2).any(|w| segment_distance(v, (w[0][0], w[0][1]), (w[1][0], w[1][1])) <= near))
                {
                    return Some((c, *k, place, n));
                }
            }
        }
        None
    }

    /// What a click of the measure tool at pixel offset `(dx, dy)` takes (D177): a point, a
    /// curve, a copy's end or curve, or else the region around the cursor.
    pub fn measure_at(&self, dx: f64, dy: f64, height: f64) -> Option<Taken> {
        let p = self.placed.as_ref().ok()?;
        if let Some(n) = self.point_at(dx, dy, height) {
            let v = p.solved.points.get(&n)?;
            return Some(Taken::Shape(Shape::Point([v.x, v.y])));
        }
        if let Some(n) = self.curve_at(dx, dy, height) {
            return Self::shape(p, &n, None).map(Taken::Shape);
        }
        if let Some((_, _, place, n)) = self.copy_curve_at(dx, dy, height) {
            let shape = Self::shape(p, n, Some(place))?;
            let ends = match shape {
                Shape::Line(a, b) | Shape::Arc { from: a, to: b, .. } => vec![a, b],
                _ => Vec::new(),
            };
            let end = ends.into_iter().find(|e| {
                let (x, y) = self.camera.offset(*e, height);
                libm::hypot(x - dx, y - dy) <= NEAR_POINT
            });
            return Some(Taken::Shape(end.map_or(shape, Shape::Point)));
        }
        let mut regions = datum_ops::profile_regions(self.context.id, p).ok()?;
        let k = crate::measure::region_at(&regions, self.camera.at(dx, dy, height))?;
        Some(Taken::Region(regions.swap_remove(k)))
    }

    /// The curves of the contour around the point `dx, dy` from the view's centre, if any.
    pub fn contour_picks(&self, dx: f64, dy: f64, height: f64) -> Vec<Pick> {
        let Ok(p) = &self.placed else { return Vec::new() };
        let [x, y] = self.camera.at(dx, dy, height);
        datum_ops::contour_at(self.context.id, p, datum_math::Vec2::new(x, y)).unwrap_or_default().into_iter().map(Pick::Curve).collect()
    }

    /// Curve `name` of the placed sketch as a shape to measure, moved to a copy's `place`.
    fn shape(p: &Placed, name: &str, place: Option<&datum_ops::Place>) -> Option<Shape> {
        let at = |n: &str| {
            let v = *p.solved.points.get(n)?;
            let v = place.map_or(v, |pl| pl.apply(v));
            Some([v.x, v.y])
        };
        if let Some(l) = p.lines.get(name) {
            return Some(Shape::Line(at(&l.from)?, at(&l.to)?));
        }
        if let Some(a) = p.arcs.get(name) {
            return Some(Shape::Arc { center: at(&a.center)?, from: at(&a.from)?, to: at(&a.to)? });
        }
        let c = p.circles.get(name)?;
        Some(Shape::Circle { center: at(&c.center)?, radius: 0.5 * c.diameter.value()? })
    }

    /// The outline of copy `k` of pattern `c`: its cell's curves moved there.
    pub(crate) fn copy_outline(p: &Placed, c: &datum_ops::Copies, place: &datum_ops::Place) -> Vec<Vec<[f64; 2]>> {
        c.cell
            .iter()
            .filter_map(|n| Self::curve_points(p, n))
            .map(|pts| {
                pts.into_iter()
                    .map(|q| {
                        let v = place.apply(datum_math::Vec2::new(q[0], q[1]));
                        [v.x, v.y]
                    })
                    .collect()
            })
            .collect()
    }

    /// [`Self::curve_points`], for the pattern menu.
    pub fn curve_points_of(p: &Placed, name: &str) -> Option<Vec<[f64; 2]>> {
        Self::curve_points(p, name)
    }

    /// The points of a curve of the placed sketch, in order, as polyline points: a line its two
    /// ends, an arc or circle chords (64 a turn).
    pub(crate) fn curve_points(p: &Placed, name: &str) -> Option<Vec<[f64; 2]>> {
        let at = |n: &str| p.solved.points.get(n).map(|v| [v.x, v.y]);
        if let Some(l) = p.lines.get(name) {
            return Some(vec![at(&l.from)?, at(&l.to)?]);
        }
        if let Some(e) = p.ellipses.get(name) {
            let c = p.solved.points.get(&e.center)?;
            let (start, sweep) = match &e.ends {
                Some([f, t]) => {
                    let (f, t) = (e.parameter(*c, *p.solved.points.get(f)?), e.parameter(*c, *p.solved.points.get(t)?));
                    let sweep = (t - f).rem_euclid(TAU);
                    (f, if sweep == 0.0 { TAU } else { sweep })
                }
                None => (0.0, TAU),
            };
            let n = (sweep / TAU * 64.0).ceil().max(1.0) as usize;
            return Some((0..=n).map(|k| e.at(*c, start + sweep * k as f64 / n as f64)).map(|q| [q.x, q.y]).collect());
        }
        let (c, r, start, sweep) = if let Some(a) = p.arcs.get(name) {
            let (c, f, t) = (at(&a.center)?, at(&a.from)?, at(&a.to)?);
            let start = libm::atan2(f[1] - c[1], f[0] - c[0]);
            let sweep = (libm::atan2(t[1] - c[1], t[0] - c[0]) - start).rem_euclid(TAU);
            (c, libm::hypot(f[0] - c[0], f[1] - c[1]), start, if sweep == 0.0 { TAU } else { sweep })
        } else {
            let k = p.circles.get(name)?;
            (at(&k.center)?, 0.5 * k.diameter.value()?, 0.0, TAU)
        };
        let n = (sweep / TAU * 64.0).ceil().max(1.0) as usize;
        Some(
            (0..=n)
                .map(|k| {
                    let (sn, cs) = libm::sincos(start + sweep * k as f64 / n as f64);
                    [c[0] + r * cs, c[1] + r * sn]
                })
                .collect(),
        )
    }

    /// The middle of a curve: of a line between its ends, of an arc halfway round it (on its
    /// bisector, D210), of a circle on it.
    pub(crate) fn middle(p: &Placed, name: &str) -> Option<[f64; 2]> {
        if let Some(a) = p.arcs.get(name) {
            let at = |n: &str| p.solved.points.get(n).map(|v| [v.x, v.y]);
            let (c, f, t) = (at(&a.center)?, at(&a.from)?, at(&a.to)?);
            let start = libm::atan2(f[1] - c[1], f[0] - c[0]);
            let sweep = (libm::atan2(t[1] - c[1], t[0] - c[0]) - start).rem_euclid(TAU);
            let (sn, cs) = libm::sincos(start + 0.5 * sweep);
            let r = libm::hypot(f[0] - c[0], f[1] - c[1]);
            return Some([c[0] + r * cs, c[1] + r * sn]);
        }
        let v = Self::curve_points(p, name)?;
        Some(match v[..] {
            [a, b] => [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5],
            _ => v[v.len() / 2],
        })
    }

    /// The points a curve is drawn through: free if any of them is.
    fn curve_ends(p: &Placed, name: &str) -> Vec<String> {
        if let Some(l) = p.lines.get(name) {
            return vec![l.from.clone(), l.to.clone()];
        }
        if let Some(a) = p.arcs.get(name) {
            return vec![a.center.clone(), a.from.clone(), a.to.clone()];
        }
        if let Some(e) = p.ellipses.get(name) {
            return std::iter::once(e.center.clone()).chain(e.ends.iter().flatten().cloned()).collect();
        }
        p.circles.get(name).map(|c| std::iter::once(&c.center).chain(c.through.iter()).cloned().collect()).unwrap_or_default()
    }

    /// Where dimension `c` (a constraint or a reference dimension, as written) stands on placed
    /// sketch `p`: its label's place (by its points, its line, or its arc) and its dimension line
    /// (D243): from a point square to the line; between two points; a horizontal or vertical one
    /// level with the label, with extension lines from both points, as drawn. One place for the
    /// labels and the dimension being placed.
    pub(crate) fn place(&self, p: &Placed, c: &Json) -> Option<([f64; 2], Segments)> {
        let at = |n: &Json| n.as_str().and_then(|n| p.solved.points.get(n)).map(|v| [v.x, v.y]);
        let mid = |a: [f64; 2], b: [f64; 2]| [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
        let line = |n: &Json| n.as_str().and_then(|n| Self::curve_points(p, n)).filter(|v| v.len() == 2).map(|v| (v[0], v[1]));

        match c["type"].as_str()? {
            "distance" => {
                let (a, b) = (at(&c["points"][0])?, at(&c["points"][1])?);
                Some((mid(a, b), vec![[a, b]]))
            }
            kind @ ("horizontal_distance" | "vertical_distance") => {
                let (a, b) = (at(&c["points"][0])?, at(&c["points"][1])?);
                let m = mid(a, b);
                let k = usize::from(kind == "horizontal_distance");
                let on = |q: [f64; 2]| if k == 1 { [q[0], m[1]] } else { [m[0], q[1]] };
                Some((m, vec![[a, on(a)], [on(a), on(b)], [on(b), b]]))
            }
            "length" => c["line"].as_str().and_then(|n| Self::middle(p, n)).map(|m| (m, Vec::new())),
            "point_line" => {
                let (q, (a, b)) = (at(&c["point"])?, line(&c["line"])?);
                // Between parallel lines (the point an end of one, as the dimension tool
                // writes it): across a third of where they overlap, as drawings place them, not
                // down whatever side runs through the point; two such dimensions across a
                // rectangle then stand apart, and so do their labels.
                let (n, target) = (c["point"].as_str()?, c["line"].as_str()?);
                let side = p.lines.iter().filter(|(m, l)| m.as_str() != target && (l.from == n || l.to == n)).find_map(|(_, l)| {
                    let (f, t) = (at(&json!(l.from))?, at(&json!(l.to))?);
                    crate::draw::parallel([t[0] - f[0], t[1] - f[1]], [b[0] - a[0], b[1] - a[1]]).then_some((f, t))
                });
                match side {
                    Some((f, t)) => {
                        let u = [b[0] - a[0], b[1] - a[1]];
                        let along = |x: [f64; 2]| ((x[0] - a[0]) * u[0] + (x[1] - a[1]) * u[1]) / (u[0] * u[0] + u[1] * u[1]);
                        let (sf, st) = (along(f), along(t));
                        let (lo, hi) = (sf.min(st).max(0.0), sf.max(st).min(1.0));
                        let s = if lo <= hi { lo + (hi - lo) / 3.0 } else { sf + (st - sf) / 3.0 };
                        let on = [a[0] + u[0] * s, a[1] + u[1] * s];
                        let from = foot(on, f, t);
                        Some((mid(from, on), vec![[from, on]]))
                    }
                    None => {
                        let f = foot(q, a, b);
                        Some((mid(q, f), vec![[q, f]]))
                    }
                }
            }
            "angle" => Some((angle_spot(line(&c["lines"][0])?, line(&c["lines"][1])?), Vec::new())),
            "radius" | "arc_length" | "arc_angle" => c["arc"].as_str().and_then(|n| Self::middle(p, n)).map(|m| (m, Vec::new())),
            _ => None,
        }
    }

    /// Labels of the dimensions and reference dimensions, placed by what they measure.
    pub fn labels(&self) -> Vec<Label> {
        let Ok(p) = &self.placed else { return Vec::new() };
        let lookup = |n: &str| self.params.get(n).copied().ok_or_else(|| datum_math::expr::ExprError::Unknown(n.to_string()));
        let shown = |v: &Json| match v {
            Json::String(e) => {
                let value = serde_json::from_value::<datum_math::expr::Num>(v.clone()).ok().and_then(|n| n.resolve(&lookup).ok());
                value.map_or_else(|| e.clone(), |x| format!("{e} = {}", short(x)))
            }
            v => v.as_f64().map_or_else(String::new, short),
        };
        // An angle reads by its °: the window's font has no ∠.
        let prefix = |c: &Json| if c["type"] == "radius" { "R" } else { "" };
        let mut out = Vec::new();
        for (k, c) in self.json["sketch"]["constraints"].as_array().into_iter().flatten().enumerate() {
            let value = c.get("value").or_else(|| c.get("degrees"));
            if let (Some(v), Some((at, line))) = (value, self.place(p, c)) {
                out.push(Label {
                    pick: Pick::Constraint(k),
                    at,
                    line,
                    text: format!("{}{}{}", prefix(c), shown(v), if matches!(c["type"].as_str(), Some("angle" | "arc_angle")) { "°" } else { "" }),
                    sign: Sign::of(&c["type"]),
                });
            }
        }
        for (n, c) in self.json["sketch"]["measures"].as_object().into_iter().flatten() {
            if let (Some((at, line)), Some(v)) = (self.place(p, c), p.solved.measures.get(n)) {
                out.push(Label {
                    pick: Pick::Measure(n.clone()),
                    at,
                    line,
                    text: format!("({}{})", prefix(c), short(*v)),
                    sign: Sign::of(&c["type"]),
                });
            }
        }
        let followed = self.followed_circles();
        for (n, c) in p.circles.iter().filter(|(n, _)| !followed.contains_key(*n)) {
            if let Some(v) = Self::curve_points(p, n) {
                let d = self.json["sketch"]["circles"][n]["diameter"].clone();
                let text = if d.is_null() || c.through.is_some() { short(c.diameter.value().unwrap_or(0.0)) } else { shown(&d) };
                // Ø: the window's font has no ⌀.
                let text = if c.through.is_some() { format!("(Ø{text})") } else { format!("Ø{text}") };
                out.push(Label { pick: Pick::Curve(n.clone()), at: v[v.len() / 4], line: Vec::new(), text, sign: None });
            }
        }
        out
    }

    /// The circles equal to another, each by the one whose diameter it takes: they show no
    /// diameter of their own.
    pub fn followed_circles(&self) -> BTreeMap<String, String> {
        serde_json::from_value::<datum_sketch::Sketch>(self.json["sketch"].clone()).ok().and_then(|s| s.followed_circles().ok()).unwrap_or_default()
    }

    /// The labels as shown in a picture `height` tall: each at its pixel offset from the middle,
    /// with its size (`size` of its text, padded). One that would cover an earlier one moves
    /// down until it does not: two dimensions between the same points both read.
    pub fn laid_out(&self, height: f64, size: impl Fn(&str) -> (f64, f64)) -> Vec<Laid> {
        let mut placed: Vec<Laid> = Vec::new();
        if !self.modes.dimensions && self.draft.tool != crate::draw::Tool::Dimension {
            return placed;
        }
        for l in self.labels() {
            let (w, h) = size(&l.text);
            let w = if l.sign.is_some() { w + SIGN } else { w };
            let (x, mut y) = self.camera.offset(l.at, height);
            while placed.iter().any(|(_, (px, py), (pw, ph))| (x - px).abs() * 2.0 < w + pw && (y - py).abs() * 2.0 < h + ph) {
                y += h + 1.0;
            }
            placed.push((l, (x, y), (w, h)));
        }
        placed
    }

    /// What is under pixel offset `(dx, dy)` from the middle of a picture `height` tall: a point
    /// first, then a constraint's badge, then a label, then a curve.
    pub fn hit(&self, dx: f64, dy: f64, height: f64, label_size: impl Fn(&str) -> (f64, f64)) -> Option<Pick> {
        if let Some(b) = self.badges(height).into_iter().find(|b| (dx - b.at.0).abs() <= BADGE * 0.5 && (dy - b.at.1).abs() <= BADGE * 0.5) {
            return Some(b.pick);
        }
        // Labels over points: a dimension's text stands by a point, and the point's grab (its
        // own name's label on it) would take the click out of the digits (D287).
        for (l, (x, y), (w, h)) in self.laid_out(height, label_size) {
            if (dx - x).abs() <= w * 0.5 + NEAR_LABEL && (dy - y).abs() <= h * 0.5 + NEAR_LABEL {
                return Some(l.pick);
            }
        }
        if let Some(n) = self.point_at(dx, dy, height) {
            return Some(self.projection_of(&n).map_or(Pick::Point(n), Pick::Projection));
        }
        self.curve_at(dx, dy, height)
            .map(|n| self.projection_of(&n).map_or(Pick::Curve(n), Pick::Projection))
            .or_else(|| self.copy_at(dx, dy, height))
    }

    /// The point under pixel offset `(dx, dy)`, by its own name (a projection's too).
    pub fn point_at(&self, dx: f64, dy: f64, height: f64) -> Option<String> {
        let p = self.placed.as_ref().ok()?;
        p.solved
            .points
            .iter()
            .map(|(n, v)| {
                let (x, y) = self.camera.offset([v.x, v.y], height);
                (libm::hypot(x - dx, y - dy), n)
            })
            .filter(|(d, _)| *d <= NEAR_POINT)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, n)| n.clone())
    }

    /// The line, arc or circle under pixel offset `(dx, dy)`, by its own name.
    pub fn curve_at(&self, dx: f64, dy: f64, height: f64) -> Option<String> {
        let p = self.placed.as_ref().ok()?;
        let distance = |n: &String| {
            let pts = Self::curve_points(p, n)?;
            let screen: Vec<(f64, f64)> = pts.iter().map(|q| self.camera.offset(*q, height)).collect();
            screen.windows(2).map(|w| segment_distance((dx, dy), w[0], w[1])).min_by(f64::total_cmp)
        };
        p.lines
            .keys()
            .chain(p.arcs.keys())
            .chain(p.circles.keys())
            .chain(p.ellipses.keys())
            .filter_map(|n| Some((distance(n)?, n)))
            .filter(|(d, _)| *d <= NEAR_CURVE)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, n)| n.clone())
    }

    /// What frame `fr` selects in a picture `height` tall, as in Inventor: dragged to the
    /// right, what lies wholly inside it; to the left, whatever it touches. Points, curves and
    /// dimensions of this sketch; projections stay out.
    pub fn framed(&self, fr: SelectFrame, height: f64, label_size: impl Fn(&str) -> (f64, f64)) -> Vec<Pick> {
        let Ok(p) = &self.placed else { return Vec::new() };
        let (f, crossing) = (fr.ends, fr.crossing());
        let (lo, hi) = ((f[0].0.min(f[1].0), f[0].1.min(f[1].1)), (f[0].0.max(f[1].0), f[0].1.max(f[1].1)));
        let inside = |q: (f64, f64)| (lo.0..=hi.0).contains(&q.0) && (lo.1..=hi.1).contains(&q.1);
        let mut out = Vec::new();
        let drawn = self.drawn();
        for (n, v) in &p.solved.points {
            if drawn.contains_key(n) && inside(self.camera.offset([v.x, v.y], height)) {
                out.push(Pick::Point(n.clone()));
            }
        }
        for n in p.lines.keys().chain(p.arcs.keys()).chain(p.circles.keys()) {
            if self.projection_of(n).is_some() {
                continue;
            }
            let Some(pts) = Self::curve_points(p, n) else { continue };
            let screen: Vec<(f64, f64)> = pts.iter().map(|q| self.camera.offset(*q, height)).collect();
            let taken = if crossing {
                screen.iter().any(|q| inside(*q)) || screen.windows(2).any(|w| segment_meets_box(w[0], w[1], lo, hi))
            } else {
                screen.iter().all(|q| inside(*q))
            };
            if taken {
                out.push(Pick::Curve(n.clone()));
            }
        }
        // A frame takes a pattern's copies the way a click on its badge takes them (D285): each
        // copy's curves are the cell's, placed; crossing takes what it touches, inside what is
        // fully in. The source copy is the cell's own curves, taken above.
        for c in &p.patterns {
            let cell: Vec<Vec<[f64; 2]>> = c.cell.iter().filter_map(|n| Self::curve_points(p, n)).collect();
            if cell.is_empty() {
                continue;
            }
            for (k, place) in &c.at {
                if c.source && *k == [0, 0] {
                    continue;
                }
                let screen: Vec<(f64, f64)> = cell
                    .iter()
                    .flat_map(|pts| {
                        pts.iter().map(|q| {
                            let m = place.apply(datum_math::Vec2::new(q[0], q[1]));
                            self.camera.offset([m.x, m.y], height)
                        })
                    })
                    .collect();
                let taken = if crossing {
                    screen.iter().any(|q| inside(*q)) || screen.windows(2).any(|w| segment_meets_box(w[0], w[1], lo, hi))
                } else {
                    screen.iter().all(|q| inside(*q))
                };
                if taken {
                    out.push(Pick::Copy(c.name.clone(), *k));
                }
            }
        }
        for (l, (x, y), (w, h)) in self.laid_out(height, label_size) {
            if !matches!(l.pick, Pick::Constraint(_) | Pick::Measure(_)) {
                continue;
            }
            let (a, b) = ((x - w * 0.5, y - h * 0.5), (x + w * 0.5, y + h * 0.5));
            let taken = if crossing { a.0 <= hi.0 && b.0 >= lo.0 && a.1 <= hi.1 && b.1 >= lo.1 } else { inside(a) && inside(b) };
            if taken {
                out.push(l.pick);
            }
        }
        out
    }

    /// The badges of the geometric constraints in a picture `height` tall: by a line, off it a
    /// third of the way along, on its left; by a point, above and to its left (its name is
    /// below and to the right); by an arc or circle, off its middle. More on one element line
    /// up beside the first.
    ///
    /// A group's badge stands off the upper left corner of what it holds, shown with the
    /// constraints or without; one that would cover another moves right.
    pub fn badges(&self, height: f64) -> Vec<Badge> {
        let Ok(p) = &self.placed else { return Vec::new() };
        let px = |n: &str| p.solved.points.get(n).map(|v| self.camera.offset([v.x, v.y], height));
        let step = BADGE + 2.0;
        let mut out: Vec<Badge> = Vec::new();
        for g in self.groups().into_keys() {
            let corner = self
                .points_of(&[Pick::Group(g.clone())])
                .iter()
                .filter_map(|n| px(n))
                .fold(None, |c: Option<(f64, f64)>, q| Some(c.map_or(q, |c| (c.0.min(q.0), c.1.min(q.1)))));
            let Some((x, y)) = corner else { continue };
            let mut at = (x - 14.0, y - 14.0);
            while out.iter().any(|b| (b.at.0 - at.0).abs() < step && (b.at.1 - at.1).abs() < step) {
                at.0 += step;
            }
            out.push(Badge { pick: Pick::Group(g), glyph: Glyph::Group, at });
        }
        // A pattern's badge by the upper right of its cell.
        for c in &p.patterns {
            let cell: Vec<Pick> = c.cell.iter().map(|n| Pick::Curve(n.clone())).collect();
            let corner = self
                .points_of(&cell)
                .iter()
                .filter_map(|n| px(n))
                .fold(None, |c: Option<(f64, f64)>, q| Some(c.map_or(q, |c| (c.0.max(q.0), c.1.min(q.1)))));
            let Some((x, y)) = corner else { continue };
            let mut at = (x + 14.0, y - 14.0);
            while out.iter().any(|b| (b.at.0 - at.0).abs() < step && (b.at.1 - at.1).abs() < step) {
                at.0 += step;
            }
            out.push(Badge { pick: Pick::Pattern(c.name.clone()), glyph: Glyph::Pattern, at });
        }
        if !self.modes.badges {
            return out;
        }
        let mut taken: BTreeMap<String, f64> = BTreeMap::new();
        for (k, c) in self.json["sketch"]["constraints"].as_array().into_iter().flatten().enumerate() {
            let Some((glyph, on)) = glyph_of(c) else { continue };
            for n in on {
                let i = taken.entry(n.clone()).or_default();
                let shift = *i * step;
                *i += 1.0;
                let at = if let Some(l) = p.lines.get(&n) {
                    let (Some(a), Some(b)) = (px(&l.from), px(&l.to)) else { continue };
                    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                    let len = libm::hypot(dx, dy);
                    let (ux, uy) = if len > 0.0 { (dx / len, dy / len) } else { (1.0, 0.0) };
                    (a.0 + dx / 3.0 + uy * 12.0 + ux * shift, a.1 + dy / 3.0 - ux * 12.0 + uy * shift)
                } else if let Some(q) = px(&n) {
                    (q.0 - 14.0 - shift, q.1 - 14.0)
                } else if let Some(m) = Self::middle(p, &n) {
                    let q = self.camera.offset(m, height);
                    (q.0 + 14.0 + shift, q.1 - 14.0)
                } else {
                    continue;
                };
                out.push(Badge { pick: Pick::Constraint(k), glyph, at });
            }
        }
        out
    }

    /// Follows the frame being dragged to `offset`; when the drag has `stopped`, ends it and
    /// gives what it selects.
    pub fn frame_to(&mut self, offset: Option<(f64, f64)>, stopped: bool, height: f64, label_size: impl Fn(&str) -> (f64, f64)) -> Option<Vec<Pick>> {
        let f = self.frame.as_mut()?;
        if let Some(o) = offset {
            f.ends[1] = o;
        }
        if !stopped {
            return None;
        }
        let f = self.frame.take()?;
        Some(self.framed(f, height, label_size))
    }

    /// Draws the selection frame being dragged: solid when it takes what is inside, dashed when
    /// what it touches.
    /// What the measure tool took, lit, a dashed line between two shapes' centres or from a
    /// point to its foot on a line, and the values by the last click (D177).
    pub fn paint_measure(&self, painter: &egui::Painter, rect: egui::Rect, lines: &[String]) {
        let measured = &self.draft.measured;
        if measured.is_empty() {
            return;
        }
        let height = f64::from(rect.height());
        let screen = |q: [f64; 2]| {
            let (x, y) = self.camera.offset(q, height);
            rect.center() + egui::vec2(x as f32, y as f32)
        };
        let stroke = egui::Stroke::new(3.0, MEASURE);
        let ring = |c: [f64; 2], r: f64, start: f64, sweep: f64| -> Vec<egui::Pos2> {
            (0..=64)
                .map(|k| {
                    let (sn, cs) = libm::sincos(start + sweep * f64::from(k) / 64.0);
                    screen([c[0] + r * cs, c[1] + r * sn])
                })
                .collect()
        };
        for m in measured {
            match m {
                Taken::Shape(Shape::Point(q)) => {
                    painter.circle_stroke(screen(*q), 5.0, stroke);
                }
                Taken::Shape(Shape::Line(a, b)) => {
                    painter.line_segment([screen(*a), screen(*b)], stroke);
                }
                Taken::Shape(Shape::Arc { center: c, from: f, to: t }) => {
                    let start = libm::atan2(f[1] - c[1], f[0] - c[0]);
                    let sweep = (libm::atan2(t[1] - c[1], t[0] - c[0]) - start).rem_euclid(TAU);
                    painter.add(egui::Shape::line(ring(*c, libm::hypot(f[0] - c[0], f[1] - c[1]), start, sweep), stroke));
                }
                Taken::Shape(Shape::Circle { center, radius }) => {
                    painter.add(egui::Shape::line(ring(*center, *radius, 0.0, TAU), stroke));
                }
                Taken::Region(r) => {
                    for l in std::iter::once(&r.outer).chain(&r.holes) {
                        let n = l.points.len();
                        let mut pts = Vec::new();
                        for k in 0..n {
                            let (a, b) = (l.points[k], l.points[(k + 1) % n]);
                            match l.arc(k) {
                                Some(arc) => {
                                    let (c, start) = ([arc.center.x, arc.center.y], libm::atan2(a.y - arc.center.y, a.x - arc.center.x));
                                    pts.extend(ring(c, libm::hypot(a.x - c[0], a.y - c[1]), start, arc.turn(a, b)));
                                }
                                None => pts.push(screen([a.x, a.y])),
                            }
                        }
                        pts.extend(pts.first().copied());
                        painter.add(egui::Shape::line(pts, egui::Stroke::new(2.0, MEASURE)));
                    }
                }
            }
        }
        // Between two shapes: their centres joined, or a point dropped onto a line.
        let centre = |s: &Shape| match *s {
            Shape::Point(q) | Shape::Circle { center: q, .. } | Shape::Arc { center: q, .. } => Some(q),
            Shape::Line(..) => None,
        };
        if let [Taken::Shape(a), Taken::Shape(b)] = &measured[..] {
            let ends = match (centre(a), centre(b), a, b) {
                (Some(p), Some(q), _, _) => Some((p, q)),
                (Some(p), None, _, Shape::Line(l, m)) | (None, Some(p), Shape::Line(l, m), _) => Some((p, foot(p, *l, *m))),
                _ => None,
            };
            if let Some((p, q)) = ends {
                crate::draw::dashed(painter, &[screen(p), screen(q)], egui::Stroke::new(1.4, MEASURE), 6.0, 4.0);
            }
        }
        let galley = painter.layout_no_wrap(lines.join("\n"), LABEL, MEASURE);
        let r = egui::Rect::from_min_size(screen(self.draft.measured_at) + egui::vec2(14.0, 14.0), galley.size()).expand(4.0);
        painter.rect_filled(r, 3.0, egui::Color32::from_white_alpha(230));
        painter.rect_stroke(r, 3.0, egui::Stroke::new(1.0, MEASURE), egui::StrokeKind::Inside);
        painter.galley(r.min + egui::vec2(4.0, 4.0), galley, MEASURE);
    }

    pub fn paint_frame(&self, painter: &egui::Painter, rect: egui::Rect) {
        let Some(f) = self.frame else { return };
        let at = |q: (f64, f64)| rect.center() + egui::vec2(q.0 as f32, q.1 as f32);
        let r = egui::Rect::from_two_pos(at(f.ends[0]), at(f.ends[1]));
        let (fill, stroke) = if f.crossing() {
            (egui::Color32::from_rgba_unmultiplied(40, 160, 60, 30), egui::Stroke::new(1.0, egui::Color32::from_rgb(40, 140, 60)))
        } else {
            (egui::Color32::from_rgba_unmultiplied(40, 100, 220, 30), egui::Stroke::new(1.0, egui::Color32::from_rgb(40, 100, 220)))
        };
        painter.rect_filled(r, 0.0, fill);
        if f.crossing() {
            let c = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
            painter.extend(egui::Shape::dashed_line(&c, stroke, 6.0, 4.0));
        } else {
            painter.rect_stroke(r, 0.0, stroke, egui::StrokeKind::Inside);
        }
    }

    /// Draws the sketch over the view in `rect`.
    /// The insertion points of a selection being kept in the library, marked 1 and 2.
    pub fn paint_anchors(&self, painter: &egui::Painter, rect: egui::Rect, anchors: &[String]) {
        let Ok(p) = &self.placed else { return };
        let color = egui::Color32::from_rgb(230, 120, 20);
        for (k, n) in anchors.iter().enumerate() {
            let Some(q) = p.solved.points.get(n) else { continue };
            let (x, y) = self.camera.offset([q.x, q.y], f64::from(rect.height()));
            let at = rect.center() + egui::vec2(x as f32, y as f32);
            painter.circle_stroke(at, 9.0, egui::Stroke::new(2.0, color));
            painter.text(at + egui::vec2(10.0, -10.0), egui::Align2::LEFT_BOTTOM, format!("{}", k + 1), egui::FontId::proportional(14.0), color);
        }
    }

    pub fn paint(&self, painter: &egui::Painter, rect: egui::Rect) {
        let Ok(p) = &self.placed else { return };
        let height = f64::from(rect.height());
        let screen = |q: [f64; 2]| {
            let (x, y) = self.camera.offset(q, height);
            rect.center() + egui::vec2(x as f32, y as f32)
        };
        let mut held = match &self.hover {
            Some(Pick::Group(g)) => self.group_picks(g),
            // A pattern's badge: its copies, and the curves they copy.
            Some(Pick::Pattern(n)) => {
                let mut v = self.pattern_copies(n);
                v.extend(p.patterns.iter().filter(|c| &c.name == n).flat_map(|c| c.cell.iter().map(|m| Pick::Curve(m.clone()))));
                v
            }
            Some(p) => self.referred(p),
            None => Vec::new(),
        };
        // What a selected dimension or constraint ties shows with it, in its colour.
        let tied: Vec<Pick> = self.selected.iter().flat_map(|p| self.referred(p)).collect();
        held.extend(tied.iter().cloned());
        let marked = |pick: &Pick| self.selected.contains(pick) || self.hover.as_ref() == Some(pick) || held.contains(pick);
        let colour = |pick: &Pick, ends: &[String]| {
            if self.selected.contains(pick) || tied.contains(pick) {
                SELECTED
            } else if matches!(pick, Pick::Projection(_)) {
                PROJECTED
            } else if ends.iter().any(|e| p.solved.free.contains_key(e)) {
                FREE
            } else {
                DEFINED
            }
        };
        let mut regions = egui::Mesh::default();
        for t in &self.fill {
            let base = regions.vertices.len() as u32;
            for &q in t {
                regions.colored_vertex(screen(q), FILL);
            }
            regions.add_triangle(base, base + 1, base + 2);
        }
        painter.add(egui::Shape::mesh(regions));
        let laid = self.laid_out(height, |t| label_size(painter, t));
        let to_rect = |(x, y): (f64, f64), (w, h): (f64, f64)| {
            egui::Rect::from_center_size(rect.center() + egui::vec2(x as f32, y as f32), egui::vec2(w as f32, h as f32))
        };
        let taken: Vec<egui::Rect> = laid.iter().map(|(_, at, size)| to_rect(*at, *size)).collect();
        let construction = |n: &str| {
            p.lines
                .get(n)
                .map(|l| l.construction)
                .or_else(|| p.arcs.get(n).map(|a| a.construction))
                .or_else(|| p.circles.get(n).map(|c| c.construction))
                .or_else(|| p.ellipses.get(n).map(|e| e.construction))
                .unwrap_or(false)
        };
        for n in p.lines.keys().chain(p.arcs.keys()).chain(p.circles.keys()).chain(p.ellipses.keys()) {
            let Some(pts) = Self::curve_points(p, n) else { continue };
            let pick = self.projection_of(n).map_or(Pick::Curve(n.clone()), Pick::Projection);
            let width = if marked(&pick) { 3.0 } else { 1.6 };
            let stroke = egui::Stroke::new(width, colour(&pick, &Self::curve_ends(p, n)));
            let pts: Vec<egui::Pos2> = pts.into_iter().map(screen).collect();
            if construction(n) {
                crate::draw::dashed(painter, &pts, stroke, 6.0, 4.0);
            } else {
                painter.add(egui::Shape::line(pts, stroke));
            }
            // A name beside the middle of its curve, off to its left: the middle is a dimension's.
            if self.modes.names
                && let (Some(m), Some(v)) = (Self::middle(p, n), Self::curve_points(p, n))
            {
                // Beside a line; outside an arc's middle, or a circle at the upper right.
                let centre = p.arcs.get(n).map(|a| &a.center).or_else(|| p.circles.get(n).map(|c| &c.center)).and_then(|c| p.solved.points.get(c));
                let (m, side) = match centre {
                    Some(c) => {
                        let m = if p.circles.contains_key(n) { v[v.len() / 8] } else { m };
                        (m, (screen(m) - screen([c.x, c.y])).normalized())
                    }
                    None => {
                        let d = screen(v[v.len() - 1]) - screen(v[0]);
                        (m, egui::vec2(d.y, -d.x).normalized())
                    }
                };
                let galley = painter.layout_no_wrap(n.clone(), egui::FontId::proportional(11.0), NAME);
                // Clear of the line by its half size that way, and more; on the other side if a
                // dimension's label is there, left out if both are taken: the dimension matters more.
                let reach = 10.0 + (side.x.abs() * galley.size().x + side.y.abs() * galley.size().y) * 0.5;
                let at = [side, -side]
                    .into_iter()
                    .map(|s| egui::Rect::from_center_size(screen(m) + s * reach, galley.size()))
                    .find(|r| !taken.iter().any(|t| t.intersects(*r)));
                if let Some(r) = at {
                    painter.galley(r.min, galley, NAME);
                }
            }
        }
        // Text outlines (with stencil bridges applied when configured).
        if !self.text_loops.is_empty() {
            let stroke = egui::Stroke::new(1.4, DEFINED);
            for lp in &self.text_loops {
                let pts: Vec<egui::Pos2> = lp.iter().copied().map(screen).collect();
                painter.add(egui::Shape::line(pts, stroke));
            }
        }
        // The copies of patterns: each one's outline while few, the selected and the one under
        // the cursor always; many are seen by the regions they open.
        for c in &p.patterns {
            for copy in &c.chains {
                painter.add(egui::Shape::line(copy.outline().into_iter().map(screen).collect(), egui::Stroke::new(1.0, COPY)));
            }
            let few = c.at.len() <= 2000;
            for (k, place) in &c.at {
                let pick = Pick::Copy(c.name.clone(), *k);
                let lit = marked(&pick);
                if (c.source && *k == [0, 0]) || !(few || lit) {
                    continue;
                }
                let stroke = egui::Stroke::new(if lit { 2.5 } else { 1.0 }, if self.selected.contains(&pick) { SELECTED } else { COPY });
                for pts in Self::copy_outline(p, c, place) {
                    painter.add(egui::Shape::line(pts.into_iter().map(screen).collect(), stroke));
                }
            }
        }
        // The model's origin: its axes, faint, to the edges of the view.
        if let Some(o) = p.solved.points.get(datum_ops::ORIGIN) {
            let at = screen([o.x, o.y]);
            let faint = egui::Stroke::new(1.0, egui::Color32::from_rgba_unmultiplied(40, 40, 50, 70));
            painter.line_segment([egui::pos2(rect.left(), at.y), egui::pos2(rect.right(), at.y)], faint);
            painter.line_segment([egui::pos2(at.x, rect.top()), egui::pos2(at.x, rect.bottom())], faint);
        }
        for (n, v) in &p.solved.points {
            let pick = self.projection_of(n).map_or(Pick::Point(n.clone()), Pick::Projection);
            let c = colour(&pick, std::slice::from_ref(n));
            let r = if marked(&pick) { 4.5 } else { 3.0 };
            let at = screen([v.x, v.y]);
            painter.rect_filled(egui::Rect::from_center_size(at, egui::vec2(2.0 * r, 2.0 * r)), 0.0, c);
            if self.modes.names && self.drawn().contains_key(n) {
                painter.text(at + egui::vec2(5.0, 5.0), egui::Align2::LEFT_TOP, n, egui::FontId::proportional(11.0), NAME);
            }
        }
        for b in self.badges(height) {
            let c = if marked(&b.pick) { SELECTED } else { NAME };
            let r = egui::Rect::from_center_size(rect.center() + egui::vec2(b.at.0 as f32, b.at.1 as f32), egui::vec2(BADGE as f32, BADGE as f32));
            painter.rect_filled(r, 2.0, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 220));
            painter.rect_stroke(r, 2.0, egui::Stroke::new(1.0, c), egui::StrokeKind::Inside);
            paint_glyph(painter, r.center(), b.glyph, c);
            if let (Pick::Group(g) | Pick::Pattern(g), true) = (&b.pick, self.modes.names) {
                painter.text(r.right_center() + egui::vec2(3.0, 0.0), egui::Align2::LEFT_CENTER, g, egui::FontId::proportional(11.0), c);
            }
        }
        // Dimension lines under all the labels.
        for (l, _, _) in &laid {
            let c = if self.selected.contains(&l.pick) { SELECTED } else { DIMENSION };
            for [a, b] in &l.line {
                crate::draw::dashed(painter, &[screen(*a), screen(*b)], egui::Stroke::new(1.0, c), 5.0, 3.0);
            }
        }
        for (l, at, size) in laid {
            let c = if self.selected.contains(&l.pick) { SELECTED } else { DIMENSION };
            let r = to_rect(at, size);
            painter.rect_filled(r, 2.0, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 220));
            if marked(&l.pick) {
                painter.rect_stroke(r, 2.0, egui::Stroke::new(1.0, c), egui::StrokeKind::Inside);
            }
            let room = if l.sign.is_some() { SIGN as f32 } else { 0.0 };
            if let Some(s) = l.sign {
                s.paint(painter, egui::Rect::from_min_size(r.min + egui::vec2(2.0, 0.0), egui::vec2(room, r.height())), c);
            }
            painter.galley(r.min + egui::vec2(2.0 + room, 1.0), painter.layout_no_wrap(l.text, LABEL, c), c);
        }
    }
}

/// Triangles of the regions `p`'s profiles bound, in its coordinates; None when the profiles
/// bound none (open, branching or touching loops).
fn fill(feature: TopoId, p: &Placed) -> Option<Vec<[[f64; 2]; 3]>> {
    let regions = datum_ops::profile_regions(feature, p).ok()?;
    let body = datum_brep::extrude(&regions, 0.0, 1.0).ok()?;
    let chord = if body.has_curves() { body.chord() } else { 0.0 };
    let mut out = Vec::new();
    for f in (0..body.faces().len()).filter(|&f| body.faces()[f].surface.plane().is_some_and(|q| q.normal.z > 0.0)) {
        let m = datum_brep::face_mesh(&body, f as datum_brep::Ix, false, chord).ok()?;
        out.extend(m.triangles.iter().map(|t| t.map(|k| [m.points[k as usize].x, m.points[k as usize].y])));
    }
    Some(out)
}

/// The foot of the perpendicular from `p` to the line through `a` and `b` (`a` if they meet).
fn foot(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    let d = [b[0] - a[0], b[1] - a[1]];
    let len2 = d[0] * d[0] + d[1] * d[1];
    if len2 == 0.0 {
        return a;
    }
    let t = ((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / len2;
    [a[0] + t * d[0], a[1] + t * d[1]]
}

/// The font of dimension labels.
const LABEL: egui::FontId = egui::FontId::proportional(13.0);

/// A label's size in pixels as drawn: its text, padded.
pub fn label_size(painter: &egui::Painter, text: &str) -> (f64, f64) {
    let g = painter.layout_no_wrap(text.to_string(), LABEL, egui::Color32::BLACK);
    (f64::from(g.size().x) + 4.0, f64::from(g.size().y) + 2.0)
}

/// A number as short as it reads: up to six decimals, no trailing zeros.
fn short(x: f64) -> String {
    let s = format!("{:.6}", x);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

/// Where an angle's label stands: inside the angle, off the point where the two lines meet,
/// along the bisector toward their middles; between their middles if they are parallel.
fn angle_spot(l: ([f64; 2], [f64; 2]), m: ([f64; 2], [f64; 2])) -> [f64; 2] {
    let mid = |(a, b): ([f64; 2], [f64; 2])| [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
    let (ml, mm) = (mid(l), mid(m));
    let (d, e) = ([l.1[0] - l.0[0], l.1[1] - l.0[1]], [m.1[0] - m.0[0], m.1[1] - m.0[1]]);
    let det = d[0] * e[1] - d[1] * e[0];
    if det == 0.0 {
        return mid((ml, mm));
    }
    let t = ((m.0[0] - l.0[0]) * e[1] - (m.0[1] - l.0[1]) * e[0]) / det;
    let x = [l.0[0] + d[0] * t, l.0[1] + d[1] * t];
    // Unit rays from the vertex toward each line's middle; their sum is the bisector.
    let ray = |q: [f64; 2]| {
        let v = [q[0] - x[0], q[1] - x[1]];
        let n = libm::hypot(v[0], v[1]);
        if n > 0.0 { [v[0] / n, v[1] / n] } else { [0.0, 0.0] }
    };
    let (u, w) = (ray(ml), ray(mm));
    let b = [u[0] + w[0], u[1] + w[1]];
    let n = libm::hypot(b[0], b[1]);
    if n == 0.0 {
        return x;
    }
    // A quarter of the shorter line off the vertex.
    let r = 0.25 * libm::hypot(d[0], d[1]).min(libm::hypot(e[0], e[1]));
    [x[0] + b[0] / n * r, x[1] + b[1] / n * r]
}

/// Whether segment `a`–`b` meets the box `lo`–`hi` (Liang–Barsky clipping): what a frame
/// dragged to the left touches.
fn segment_meets_box(a: (f64, f64), b: (f64, f64), lo: (f64, f64), hi: (f64, f64)) -> bool {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let (mut t0, mut t1) = (0.0_f64, 1.0_f64);
    for (q, r) in [(-dx, a.0 - lo.0), (dx, hi.0 - a.0), (-dy, a.1 - lo.1), (dy, hi.1 - a.1)] {
        if q == 0.0 {
            if r < 0.0 {
                return false;
            }
        } else {
            let t = r / q;
            if q < 0.0 {
                t0 = t0.max(t);
            } else {
                t1 = t1.min(t);
            }
        }
    }
    t0 <= t1
}

/// Distance from `p` to the segment `a`–`b`.
fn segment_distance(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
    libm::hypot(p.0 - a.0 - t * dx, p.1 - a.1 - t * dy)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn numbers_read_short() {
        assert_eq!([short(12.0), short(11.999_999_999_999_998), short(2.5), short(-0.000_000_1)], ["12", "12", "2.5", "0"]);
    }

    /// A rectangle with its width given and its height free, as `inspect` lists it.
    fn edit() -> SketchEdit {
        let json = json!({"name": "outline", "op": "sketch", "inputs": [], "sketch": {
            "points": {"a": [0, 0], "b": [12, 0], "c": [12, 4], "d": [0, 4]},
            "lines": {"bottom": {"from": "a", "to": "b"}, "right": {"from": "b", "to": "c"}, "top": {"from": "c", "to": "d"}, "left": {"from": "d", "to": "a"}},
            "constraints": [{"type": "fix", "point": "a"}, {"type": "horizontal", "line": "bottom"}, {"type": "vertical", "line": "right"},
                            {"type": "horizontal", "line": "top"}, {"type": "vertical", "line": "left"}, {"type": "length", "line": "bottom", "value": "w"}],
            "measures": {"height": {"type": "length", "line": "left"}}}});
        let id = TopoId::derive("feature").tag("outline").finish();
        SketchEdit::new("outline".into(), Context { id, inputs: Vec::new(), sources: Vec::new() }, json, BTreeMap::from([("w".into(), 12.0)]), None)
    }

    #[test]
    fn solves_as_the_model_does() {
        let e = edit();
        let p = e.placed.as_ref().unwrap();
        assert!((p.solved.points["b"].x - 12.0).abs() < 1e-9);
        // Only the height is free: the top corners slide up and down.
        assert_eq!(p.solved.free.keys().collect::<Vec<_>>(), ["c", "d"]);
        let texts: Vec<String> = e.labels().into_iter().map(|l| l.text).collect();
        assert_eq!(texts, ["w = 12", "(4)"]);
    }

    /// The selected curves turn into construction geometry, and back when all of them are; nothing
    /// selected, nothing to send.
    #[test]
    fn construction_toggles_the_selected_curves() {
        let mut e = edit();
        assert!(e.toggle_construction().is_none());
        e.selected = vec![Pick::Curve("left".into()), Pick::Point("a".into())];
        let p = e.toggle_construction().unwrap();
        assert_eq!(p["lines"]["left"], json!({"from": "d", "to": "a", "construction": true}));
        assert_eq!(e.json["sketch"]["lines"]["left"]["construction"], json!(true));
        // With one plain curve among them, all become construction; all construction, all plain.
        e.selected.push(Pick::Curve("top".into()));
        assert_eq!(e.toggle_construction().unwrap()["lines"]["top"]["construction"], json!(true));
        let p = e.toggle_construction().unwrap();
        assert_eq!((p["lines"]["left"].get("construction"), p["lines"]["top"].get("construction")), (None, None));
    }

    /// Dragging the free top corner writes the corners where they stand, nothing else.
    #[test]
    fn a_drag_writes_what_it_shows() {
        let mut e = edit();
        let (dx, dy) = e.camera.offset([12.0, 4.0], 600.0);
        e.hover = e.hit(dx, dy, 600.0, |_| (0.0, 0.0));
        assert_eq!(e.hover, Some(Pick::Point("c".into())));
        assert!(e.start_drag([12.0, 4.0]));
        e.drag_to([13.0, 7.0], 0.0);
        let patch = e.end_drag().unwrap();
        // The corner keeps the width and the right angles: it rises to 7, its neighbour with it.
        let near = |v: &Json, want: f64| (v.as_f64().unwrap() - want).abs() < 1e-9;
        assert!(near(&patch["points"]["c"][0], 12.0) && near(&patch["points"]["c"][1], 7.0), "{patch}");
        assert!(near(&patch["points"]["d"][1], 7.0), "{patch}");
        assert!(patch["points"].get("a").is_none(), "{patch}");
        // Let go, the height is free again: the cursor's pin is gone.
        assert_eq!(e.placed.as_ref().map(|p| p.solved.dof), Ok(1));
        // A defined point does not drag.
        e.hover = Some(Pick::Point("b".into()));
        assert!(!e.start_drag([12.0, 0.0]));
        e.hover = Some(Pick::Curve("bottom".into()));
        assert!(!e.start_drag([6.0, 0.0]), "nor a line of defined points");
    }

    /// Two corners of the open outline: dragged onto a point that is not its mate, a free corner
    /// joins it; its own line's other end, or a drag with no tolerance, does not join.
    fn open_outline() -> SketchEdit {
        let json = json!({"name": "s", "op": "sketch", "inputs": [],
            "plane": {"origin": [-1000, -1000, 0], "x_axis": [1, 0, 0], "normal": [0, 0, 1]}, "sketch": {
            "points": {"p1": [0, 0], "p2": [10, 0], "q": [20, 5]},
            "lines": {"l1": {"from": "p1", "to": "p2"}}}});
        let id = TopoId::derive("feature").tag("s").finish();
        SketchEdit::new("s".into(), Context { id, inputs: Vec::new(), sources: Vec::new() }, json, BTreeMap::new(), None)
    }

    #[test]
    fn feature_metadata_does_not_prevent_opening_a_sketch() {
        let outline = open_outline();
        let mut feature = outline.json;
        feature["metadata"] = json!({"stamp.cut": "tool"});
        feature["title"] = json!("Stamp section");
        feature["sketch"]["metadata"] = json!({"l1": {"stamp.role": "transition"}});
        let editing = SketchEdit::new(outline.feature, outline.context, feature, BTreeMap::new(), None);

        assert!(editing.placed.is_ok(), "{:?}", editing.placed.as_ref().err());
        assert_eq!(editing.json["metadata"]["stamp.cut"], "tool");
        let Op::Sketch { sketch, .. } = editing.op().unwrap() else { panic!("expected sketch") };
        assert_eq!(sketch.metadata["l1"]["stamp.role"], "transition");
    }

    #[test]
    fn a_dragged_point_joins_one_near_it() {
        let mut e = open_outline();
        e.hover = Some(Pick::Point("p2".into()));
        assert!(e.start_drag([10.0, 0.0]));
        e.drag_to([19.8, 5.1], 0.5);
        let patch = e.end_drag().unwrap();
        assert_eq!(patch["points"]["p2"], json!([20.0, 5.0]), "{patch}");
        assert_eq!(patch["add_constraints"], json!([{"type": "coincident", "points": ["q", "p2"]}]), "{patch}");
    }

    #[test]
    fn a_dragged_point_does_not_join_its_own_line() {
        let mut e = open_outline();
        e.hover = Some(Pick::Point("p2".into()));
        assert!(e.start_drag([10.0, 0.0]));
        e.drag_to([1.0, 1.0], 2.0);
        let patch = e.end_drag().unwrap();
        assert!(patch.get("add_constraints").is_none(), "{patch}");
        assert_eq!(patch["points"]["p2"], json!([1.0, 1.0]), "{patch}");
    }

    /// A lone point dragged near the middle of a line goes onto it and is held there.
    #[test]
    fn a_dragged_point_joins_the_middle_of_a_line() {
        let mut e = open_outline();
        e.hover = Some(Pick::Point("q".into()));
        assert!(e.start_drag([20.0, 5.0]));
        e.drag_to([5.2, 0.1], 0.5);
        let patch = e.end_drag().unwrap();
        assert_eq!(patch["add_constraints"], json!([{"type": "midpoint", "point": "q", "line": "l1"}]), "{patch}");
        assert_eq!(patch["points"]["q"], json!([5.0, 0.0]), "{patch}");
    }

    /// A point dragged near the top of a half circle goes halfway round it (D210).
    #[test]
    fn a_dragged_point_joins_the_middle_of_an_arc() {
        let json = json!({"name": "s", "op": "sketch", "inputs": [],
            "plane": {"origin": [-1000, -1000, 0], "x_axis": [1, 0, 0], "normal": [0, 0, 1]}, "sketch": {
            "points": {"c": [0, 0], "f": [5, 0], "t": [-5, 0], "q": [3, 9]},
            "arcs": {"a": {"center": "c", "from": "f", "to": "t"}}}});
        let id = TopoId::derive("feature").tag("s").finish();
        let mut e = SketchEdit::new("s".into(), Context { id, inputs: Vec::new(), sources: Vec::new() }, json, BTreeMap::new(), None);
        e.hover = Some(Pick::Point("q".into()));
        assert!(e.start_drag([3.0, 9.0]));
        e.drag_to([0.2, 5.1], 0.5);
        let patch = e.end_drag().unwrap();
        assert_eq!(patch["add_constraints"], json!([{"type": "midpoint", "point": "q", "line": "a"}]), "{patch}");
        let q = patch["points"]["q"].as_array().unwrap();
        assert!(q[0].as_f64().unwrap().abs() < 1e-12 && (q[1].as_f64().unwrap() - 5.0).abs() < 1e-12, "{patch}");
    }

    /// A line from the origin: its free end is not joined to the origin, which stands under its
    /// other end (the line would shrink to nothing).
    #[test]
    fn a_dragged_point_does_not_join_the_origin_under_its_line() {
        let json = json!({"name": "s", "op": "sketch", "inputs": [], "sketch": {
            "points": {"p1": [0, 0], "p2": [10, 0]}, "lines": {"l1": {"from": "p1", "to": "p2"}}}});
        let id = TopoId::derive("feature").tag("s").finish();
        let mut e = SketchEdit::new("s".into(), Context { id, inputs: Vec::new(), sources: Vec::new() }, json, BTreeMap::new(), None);
        assert!(e.placed.as_ref().unwrap().solved.points.contains_key(datum_ops::ORIGIN));
        e.hover = Some(Pick::Point("p2".into()));
        assert!(e.start_drag([10.0, 0.0]));
        e.drag_to([1.0, 1.0], 2.0);
        let patch = e.end_drag().unwrap();
        assert!(patch.get("add_constraints").is_none(), "{patch}");
    }

    #[test]
    fn no_tolerance_no_join() {
        let mut e = open_outline();
        e.hover = Some(Pick::Point("p2".into()));
        assert!(e.start_drag([10.0, 0.0]));
        e.drag_to([19.8, 5.1], 0.0);
        let patch = e.end_drag().unwrap();
        assert!(patch.get("add_constraints").is_none(), "{patch}");
        assert_eq!(patch["points"]["p2"], json!([19.8, 5.1]), "{patch}");
    }

    /// A line dragged by its middle moves with the cursor, its ends together; the width given
    /// and the corner fixed keep the rest where it is (issue #57).
    #[test]
    fn a_line_drags_whole() {
        let mut e = edit();
        e.hover = Some(Pick::Curve("top".into()));
        assert!(e.start_drag([6.0, 4.0]));
        e.drag_to([6.5, 6.0], 0.0);
        let patch = e.end_drag().unwrap();
        let near = |v: &Json, want: f64| (v.as_f64().unwrap() - want).abs() < 1e-9;
        assert!(near(&patch["points"]["c"][1], 6.0) && near(&patch["points"]["d"][1], 6.0), "{patch}");
        assert!(near(&patch["points"]["c"][0], 12.0) && near(&patch["points"]["d"][0], 0.0), "the sides stay vertical: {patch}");
    }

    /// Two lines selected and dragged by one of them go together, keeping their shape; what is
    /// not selected stays.
    #[test]
    fn the_selection_drags_together() {
        let json = json!({"name": "s", "op": "sketch", "inputs": [], "sketch": {
            "points": {"p1": [0, 0], "p2": [1, 4], "p3": [6, 6], "q": [20, 0]},
            "lines": {"l1": {"from": "p1", "to": "p2"}, "l2": {"from": "p2", "to": "p3"}},
            "circles": {"c": {"center": "q", "diameter": 3}}}});
        let id = TopoId::derive("feature").tag("s").finish();
        let mut e = SketchEdit::new("s".into(), Context { id, inputs: Vec::new(), sources: Vec::new() }, json, BTreeMap::new(), None);
        e.selected = vec![Pick::Curve("l1".into()), Pick::Curve("l2".into())];
        e.hover = Some(Pick::Curve("l2".into()));
        assert!(e.start_drag([3.5, 5.0]));
        e.drag_to([5.5, 2.0], 0.0);
        let patch = e.end_drag().unwrap();
        assert_eq!(patch["points"], json!({"p1": [2.0, -3.0], "p2": [3.0, 1.0], "p3": [8.0, 3.0]}));
    }

    /// The selection as a group: named past `g<k>`, with a badge; selected again, it is that
    /// group (Ungroup); dragged by the badge, all of it moves; taken apart, its elements stay.
    #[test]
    fn groups_from_the_selection() {
        let json = json!({"name": "s", "op": "sketch", "inputs": [], "sketch": {
            "points": {"p1": [0, 0], "p2": [1, 4], "p3": [6, 6], "q": [20, 0]},
            "lines": {"l1": {"from": "p1", "to": "p2"}, "l2": {"from": "p2", "to": "p3"}},
            "circles": {"c": {"center": "q", "diameter": 3}}}});
        let id = TopoId::derive("feature").tag("s").finish();
        let mut e = SketchEdit::new("s".into(), Context { id, inputs: Vec::new(), sources: Vec::new() }, json, BTreeMap::new(), None);
        e.selected = vec![Pick::Curve("l1".into()), Pick::Curve("l2".into()), Pick::Constraint(0)];
        let sent = e.group_selection().unwrap();
        assert_eq!(sent["groups"], json!({"g1": ["l1", "l2"]}), "elements only");
        assert_eq!(e.selected_group(), None, "a dimension is selected too");
        e.selected = e.group_picks("g1");
        assert_eq!(e.selected_group().as_deref(), Some("g1"));
        let badge = e.badges(600.0).into_iter().find(|b| b.pick == Pick::Group("g1".into())).expect("a badge");
        assert_eq!(e.hit(badge.at.0, badge.at.1, 600.0, |_| (0.0, 0.0)), Some(Pick::Group("g1".into())));
        e.selected.clear();
        // `DATUM_GROUP_SHOT=file.png` saves a picture with the cursor on the badge.
        if let Some(path) = std::env::var_os("DATUM_GROUP_SHOT") {
            e.hover = Some(Pick::Group("g1".into()));
            let mut h = egui_kittest::Harness::builder().with_size([600.0, 600.0]).wgpu().build_ui(|ui| {
                let rect = ui.max_rect();
                ui.painter().rect_filled(rect, 0.0, egui::Color32::from_rgb(235, 238, 242));
                e.paint(ui.painter(), rect);
            });
            h.run();
            h.render().unwrap().save(path).unwrap();
        }
        e.hover = Some(Pick::Group("g1".into()));
        assert!(e.start_drag([0.0, 0.0]));
        e.drag_to([1.0, 1.0], 0.0);
        let moved = e.end_drag().unwrap();
        assert_eq!(moved["points"], json!({"p1": [1.0, 1.0], "p2": [2.0, 5.0], "p3": [7.0, 7.0]}), "the circle stays");
        let sent = e.ungroup("g1");
        assert_eq!(sent["groups"], json!({"g1": null}));
        assert!(e.groups().is_empty() && e.json["sketch"]["lines"].get("l1").is_some());
    }

    /// Dragged where it cannot go, frame after frame, a point stays put: no flicker between the
    /// pinned and the projected placement.
    #[test]
    fn a_drag_is_steady() {
        let mut e = edit();
        e.hover = Some(Pick::Point("c".into()));
        assert!(e.start_drag([12.0, 4.0]));
        let at = |e: &SketchEdit| e.placed.as_ref().map(|p| p.solved.points["c"]).unwrap();
        e.drag_to([15.0, 7.0], 0.0);
        let first = at(&e);
        for _ in 0..4 {
            e.drag_to([15.0, 7.0], 0.0);
            assert_eq!(at(&e), first);
        }
        // The width is given: the corner slides up its side to the cursor's height.
        assert!((first.x - 12.0).abs() < 1e-9 && (first.y - 7.0).abs() < 1e-9, "{first:?}");
    }

    /// The plate's region is filled with its holes open; pushed out of the outline, a hole is
    /// a region of its own.
    #[test]
    fn regions_are_filled_holes_open() {
        let area = |e: &SketchEdit| {
            e.fill.iter().map(|t| 0.5 * ((t[1][0] - t[0][0]) * (t[2][1] - t[0][1]) - (t[2][0] - t[0][0]) * (t[1][1] - t[0][1])).abs()).sum::<f64>()
        };
        let mut e = edit();
        assert!((area(&e) - 48.0).abs() < 1e-9, "{}", area(&e));
        e.json["sketch"]["points"]["h"] = json!([6, 2]);
        e.json["sketch"]["circles"] = json!({"hole": {"center": "h", "diameter": 2}});
        e.solve();
        assert!(area(&e) < 48.0 - 3.0, "the hole is open: {}", area(&e));
        e.json["sketch"]["points"]["h"] = json!([30, 2]);
        e.solve();
        assert!(area(&e) > 48.0 + 3.0, "outside, a disc: {}", area(&e));
    }

    /// A dimension tells what it ties, to be shown with it: a point and a line, an arc; a
    /// measure too. An arc's length takes room for its sign.
    #[test]
    fn dimensions_tell_what_they_tie() {
        let mut e = edit();
        e.json["sketch"]["points"]["o"] = json!([20, 0]);
        e.json["sketch"]["points"]["s"] = json!([25, 0]);
        e.json["sketch"]["points"]["t"] = json!([20, 5]);
        e.json["sketch"]["arcs"] = json!({"bend": {"center": "o", "from": "s", "to": "t"}});
        e.json["sketch"]["constraints"].as_array_mut().unwrap().extend([
            json!({"type": "point_line", "point": "c", "line": "bottom", "value": 4}),
            json!({"type": "arc_length", "arc": "bend", "value": 7.85}),
            json!({"type": "arc_angle", "arc": "bend", "degrees": 90}),
            json!({"type": "angle", "lines": ["bottom", "left"], "degrees": 270}),
            json!({"type": "vertical_distance", "points": ["b", "t"], "value": 5}),
        ]);
        e.solve();
        assert_eq!(e.referred(&Pick::Constraint(6)), [Pick::Point("c".into()), Pick::Curve("bottom".into())]);
        assert_eq!(e.referred(&Pick::Constraint(7)), [Pick::Curve("bend".into())]);
        let signs: Vec<Option<Sign>> = e.labels().iter().map(|l| l.sign).collect();
        assert_eq!(signs, [None, None, Some(Sign::Arc), Some(Sign::Angle), Some(Sign::Angle), Some(Sign::Vertical), None]);
        assert_eq!(e.referred(&Pick::Measure("height".into())), [Pick::Curve("left".into())]);
        assert!(e.referred(&Pick::Curve("top".into())).is_empty());
        let laid = e.laid_out(600.0, |_| (40.0, 14.0));
        let width = |sign| laid.iter().find(|(l, ..)| l.sign == sign).map(|(.., (w, _))| *w);
        assert_eq!((width(Some(Sign::Arc)), width(None)), (Some(40.0 + SIGN), Some(40.0)));
        // `DATUM_TIE_SHOT=file.png` saves a picture: the arc's length selected, the point's
        // distance under the cursor.
        if let Some(path) = std::env::var_os("DATUM_TIE_SHOT") {
            e.selected = vec![Pick::Constraint(7)];
            e.hover = Some(Pick::Constraint(6));
            e.camera.center = [13.0, 2.5];
            e.camera.half_height = 6.0;
            let mut h = egui_kittest::Harness::builder().with_size([700.0, 400.0]).wgpu().build_ui(|ui| {
                let rect = ui.max_rect();
                ui.painter().rect_filled(rect, 0.0, egui::Color32::from_rgb(235, 238, 242));
                e.paint(ui.painter(), rect);
            });
            h.run();
            h.render().unwrap().save(path).unwrap();
        }
    }

    #[test]
    fn deleting_the_selection() {
        let mut e = edit();
        e.selected = vec![Pick::Curve("top".into()), Pick::Constraint(5), Pick::Measure("height".into())];
        let d = e.delete().unwrap();
        assert_eq!(d["lines"], json!({"top": null}));
        assert_eq!(d["measures"], json!({"height": null}));
        assert_eq!(d["remove_constraints"], json!([{"type": "length", "line": "bottom", "value": "w"}]));
        e.selected.clear();
        assert!(e.delete().is_none());
    }

    /// The sketch as it is drawn over the view; `DATUM_SKETCH_SHOT=file.png` saves a picture.
    #[test]
    fn draws_over_the_view() {
        let mut e = edit();
        e.selected = vec![Pick::Curve("top".into())];
        e.hover = Some(Pick::Constraint(5));
        let shot = std::env::var_os("DATUM_SKETCH_SHOT");
        let builder = egui_kittest::Harness::builder().with_size([600.0, 400.0]);
        let builder = if shot.is_some() { builder.wgpu() } else { builder };
        let mut h = builder.build_ui(|ui| {
            let (rect, _) = ui.allocate_exact_size(ui.available_size(), egui::Sense::hover());
            ui.painter().rect_filled(rect, 0.0, egui::Color32::from_rgb(235, 238, 242));
            e.paint(&ui.painter().with_clip_rect(rect), rect);
        });
        h.run();
        if let Some(path) = shot {
            h.render().unwrap().save(path).unwrap();
        }
    }

    /// A dimension's label standing by a point (a point_line's between the point and its foot):
    /// the click between its digits takes the label, not the point whose grab reaches under
    /// the text (D287).
    #[test]
    fn a_label_stands_over_its_point() {
        let json = json!({"name": "outline", "op": "sketch", "inputs": [], "sketch": {
            "points": {"a": [0, 0], "b": [20, 0], "q": [5, 1]},
            "lines": {"ab": {"from": "a", "to": "b"}},
            "constraints": [{"type": "fix", "point": "a"}, {"type": "horizontal", "line": "ab"},
                            {"type": "fix", "point": "q", "at": [5, 0.5]},
                            {"type": "point_line", "point": "q", "line": "ab", "value": 0.5}]}});
        let id = TopoId::derive("feature").tag("outline").finish();
        let e = SketchEdit::new("outline".into(), Context { id, inputs: Vec::new(), sources: Vec::new() }, json, BTreeMap::new(), None);
        let size = |_: &str| (100.0, 18.0);
        let (k, (x, y), _) =
            e.laid_out(600.0, size).into_iter().find(|(l, _, _)| matches!(l.pick, Pick::Constraint(_))).expect("the distance's label");
        let _ = k;
        // Between the digits: inside the label, and the point's grab reaches here too.
        let (dx, dy) = (x + 3.0, y);
        // The point's grab reaches under the text.
        assert!(e.point_at(dx, dy, 600.0).is_some(), "the point is under the label's text: {:?}", e.point_at(dx, dy, 600.0));
        assert!(
            matches!(e.hit(dx, dy, 600.0, size), Some(Pick::Constraint(_))),
            "the label takes it, not the point: {:?}",
            e.hit(dx, dy, 600.0, size)
        );
        // Off the label, the line still takes.
        assert!(e.hit(x + 120.0, y, 600.0, size).is_some(), "nearby still takes");
    }

    /// The plate of `symmetric_plate.json`: no two labels cover each other, even the two between
    /// the same points. `DATUM_PLATE_SHOT=file.png` saves a picture.
    #[test]
    fn labels_do_not_cover_each_other() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        let model: Json = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let params = model["parameters"].as_object().unwrap().iter().map(|(n, v)| (n.clone(), v.as_f64().unwrap())).collect();
        let id = TopoId::derive("feature").tag("outline").finish();
        let mut e =
            SketchEdit::new("outline".into(), Context { id, inputs: Vec::new(), sources: Vec::new() }, model["features"][0].clone(), params, None);
        e.camera.half_height = 30.0;
        let shot = std::env::var_os("DATUM_PLATE_SHOT");
        let builder = egui_kittest::Harness::builder().with_size([1100.0, 630.0]);
        let builder = if shot.is_some() { builder.wgpu() } else { builder };
        let mut laid = Vec::new();
        let mut h = builder.build_ui(|ui| {
            let (rect, _) = ui.allocate_exact_size(ui.available_size(), egui::Sense::hover());
            ui.painter().rect_filled(rect, 0.0, egui::Color32::from_rgb(235, 238, 242));
            e.paint(&ui.painter().with_clip_rect(rect), rect);
            laid =
                e.laid_out(f64::from(rect.height()), |t| label_size(ui.painter(), t)).into_iter().map(|(l, at, size)| (l.text, at, size)).collect();
        });
        h.run();
        if let Some(path) = shot {
            h.render().unwrap().save(path).unwrap();
        }
        drop(h);
        assert!(laid.iter().any(|(t, ..)| t == "Øhole = 9"), "{:?}", laid.iter().map(|l| &l.0).collect::<Vec<_>>());
        for (i, (a, pa, sa)) in laid.iter().enumerate() {
            for (b, pb, sb) in &laid[i + 1..] {
                let apart = (pa.0 - pb.0).abs() * 2.0 >= sa.0 + sb.0 || (pa.1 - pb.1).abs() * 2.0 >= sa.1 + sb.1;
                assert!(apart, "`{a}` covers `{b}`");
            }
        }
    }

    #[test]
    fn labels_and_curves_are_hit() {
        let e = edit();
        let label = e.labels().into_iter().find(|l| l.pick == Pick::Constraint(5)).unwrap();
        let (x, y) = e.camera.offset(label.at, 600.0);
        assert_eq!(e.hit(x + 3.0, y, 600.0, |_| (40.0, 14.0)), Some(Pick::Constraint(5)));
        let (x, y) = e.camera.offset([12.0, 2.0], 600.0);
        assert_eq!(e.hit(x + 2.0, y, 600.0, |_| (0.0, 0.0)), Some(Pick::Curve("right".into())));
        assert_eq!(e.hit(x + 40.0, y, 600.0, |_| (0.0, 0.0)), None);
    }

    /// A frame dragged to the right takes what is wholly inside; to the left, what it touches.
    #[test]
    fn frames_select_inside_or_touched() {
        let e = edit();
        let at = |q: [f64; 2]| e.camera.offset(q, 600.0);
        let size = |_: &str| (0.0, 0.0);
        // Around the bottom edge only, to the right: the bottom and its corners.
        let (a, b) = (at([-1.0, -1.0]), at([13.0, 1.0]));
        let frame = |a, b| SelectFrame { ends: [a, b], touching: false };
        let mut got = e.framed(frame(a, b), 600.0, size);
        got.retain(|p| !matches!(p, Pick::Constraint(_) | Pick::Measure(_)));
        assert_eq!(got, [Pick::Point("a".into()), Pick::Point("b".into()), Pick::Curve("bottom".into())]);
        // A thin frame across the middle, to the left: the two sides it cuts, no corner, and
        // the height's label on the left side.
        let (a, b) = (at([13.0, 1.5]), at([-1.0, 2.5]));
        let got = e.framed(frame(a, b), 600.0, size);
        assert_eq!(got, [Pick::Curve("left".into()), Pick::Curve("right".into()), Pick::Measure("height".into())]);
        // The same frame to the right: nothing lies wholly inside it.
        assert!(e.framed(frame(b, a), 600.0, size).iter().all(|p| matches!(p, Pick::Constraint(_) | Pick::Measure(_))));
        // The dimension tool's frame takes what it touches either way.
        assert_eq!(e.framed(SelectFrame { ends: [b, a], touching: true }, 600.0, size), e.framed(frame(a, b), 600.0, size));
    }

    /// A frame takes a pattern's copies the way a click on its badge does (D285): inside what
    /// lies wholly in, crossing what it touches; the cell's own curves stay plain curves.
    #[test]
    fn frames_take_a_patterns_copies() {
        let e = sketch_of(json!({
            "points": {"a": [0, 0], "b": [4, 0], "c": [4, 2], "d": [0, 2]},
            "lines": {"ab": {"from": "a", "to": "b"}, "bc": {"from": "b", "to": "c"}, "cd": {"from": "c", "to": "d"}, "da": {"from": "d", "to": "a"}},
            "constraints": [
                {"type": "fix", "point": "a", "at": [0, 0]}, {"type": "fix", "point": "b", "at": [4, 0]},
                {"type": "fix", "point": "c", "at": [4, 2]}, {"type": "fix", "point": "d", "at": [0, 2]},
            ],
            "groups": {"cell": ["ab", "bc", "cd", "da"]},
            "patterns": {"holes": {"of": "cell", "step": [[6, 0], [0, 0]], "count": [3, 1]}}
        }));
        if let Err(err) = &e.placed {
            panic!("not solved: {err:?}");
        }
        let at = |q: [f64; 2]| e.camera.offset(q, 600.0);
        let size = |_: &str| (0.0, 0.0);
        let frame = |a, b| SelectFrame { ends: [a, b], touching: false };
        // Around the copy at x = 12: only that copy; the cell at 0 stays out.
        let got = e.framed(frame(at([11.0, -1.0]), at([17.0, 3.0])), 600.0, size);
        assert_eq!(got, [Pick::Copy("holes".into(), [2, 0])], "{got:?}");
        // Around the cell itself: the curves and points, no copy for the source.
        let got = e.framed(frame(at([-1.0, -1.0]), at([5.0, 3.0])), 600.0, size);
        assert!(got.contains(&Pick::Curve("ab".into())) && !got.iter().any(|p| matches!(p, Pick::Copy(..))), "{got:?}");
        // Both copies the frame covers, in one go.
        let got = e.framed(frame(at([5.0, -1.0]), at([17.0, 3.0])), 600.0, size);
        assert_eq!(got, [Pick::Copy("holes".into(), [1, 0]), Pick::Copy("holes".into(), [2, 0])], "{got:?}");
        // A crossing frame takes the copy it touches.
        let (a, b) = (at([13.0, 0.0]), at([15.0, 5.0]));
        let got = e.framed(SelectFrame { ends: [a, b], touching: true }, 600.0, size);
        assert_eq!(got, [Pick::Copy("holes".into(), [2, 0])], "{got:?}");
        // Nothing where the frame is: no copy.
        assert!(e.framed(frame(at([20.0, -1.0]), at([24.0, 3.0])), 600.0, size).is_empty());
    }

    /// An angle's label stands inside the angle, by the point where its lines meet.
    #[test]
    fn angle_labels_stand_by_the_vertex() {
        // Lines meeting at (10, 0): one toward (0, 0), one toward (10, 8).
        let at = angle_spot(([0.0, 0.0], [10.0, 0.0]), ([10.0, 0.0], [10.0, 8.0]));
        assert!((at[0] - (10.0 - 2.0 * libm::sqrt(0.5))).abs() < 1e-9 && (at[1] - 2.0 * libm::sqrt(0.5)).abs() < 1e-9, "{at:?}");
        assert_eq!(angle_spot(([0.0, 0.0], [4.0, 0.0]), ([0.0, 2.0], [4.0, 2.0])), [2.0, 1.0]);
    }

    /// Geometric constraints have badges by what they tie; a click on one picks the constraint.
    #[test]
    fn constraints_have_badges() {
        let e = edit();
        let glyphs: Vec<(Pick, Glyph)> = e.badges(600.0).into_iter().map(|b| (b.pick, b.glyph)).collect();
        assert_eq!(
            glyphs,
            [
                (Pick::Constraint(0), Glyph::Fix),
                (Pick::Constraint(1), Glyph::Horizontal),
                (Pick::Constraint(2), Glyph::Vertical),
                (Pick::Constraint(3), Glyph::Horizontal),
                (Pick::Constraint(4), Glyph::Vertical),
            ]
        );
        let b = &e.badges(600.0)[2];
        assert_eq!(e.hit(b.at.0 + 3.0, b.at.1, 600.0, |_| (0.0, 0.0)), Some(Pick::Constraint(2)));
    }

    /// A sketch from its JSON, solved with no parameters.
    fn sketch_of(sketch: Json) -> SketchEdit {
        let json = json!({"name": "s", "op": "sketch", "inputs": [], "sketch": sketch});
        let id = TopoId::derive("feature").tag("s").finish();
        SketchEdit::new("s".into(), Context { id, inputs: Vec::new(), sources: Vec::new() }, json, BTreeMap::new(), None)
    }

    fn solved(e: &SketchEdit, n: &str) -> [f64; 2] {
        let p = &e.placed.as_ref().unwrap().solved.points[n];
        [p.x, p.y]
    }

    /// The dimension line of the label picked by `pick`, rounded to 1e-9.
    fn dimension_line(e: &SketchEdit, pick: Pick) -> Segments {
        let r = |v: f64| (v * 1e9).round() / 1e9 + 0.0;
        let l = e.labels().into_iter().find(|l| l.pick == pick).unwrap();
        l.line.iter().map(|[a, b]| [[r(a[0]), r(a[1])], [r(b[0]), r(b[1])]]).collect()
    }

    /// A point's distance to a line shows a dashed segment from the point square to the line,
    /// the line extended where the foot falls past its end.
    #[test]
    fn point_line_dimension_runs_from_the_point_to_the_line() {
        let e = sketch_of(json!({
            "points": {"a": [0, 0], "b": [30, 0], "c": [5, 12], "d": [35, 12], "e": [40, 0], "f": [50, 20], "q": [20, 25]},
            "lines": {"low": {"from": "a", "to": "b"}, "high": {"from": "c", "to": "d"}, "slant": {"from": "e", "to": "f"}},
            "constraints": [{"type": "point_line", "point": "c", "line": "low", "value": 12},
                            {"type": "point_line", "point": "q", "line": "slant", "value": 18}]}));
        // `c` ends `high`, parallel to `low`: the distance between the lines, a third into the
        // stretch they share (5 to 30).
        let x = (40.0_f64 / 3.0 * 1e9).round() / 1e9;
        assert_eq!(dimension_line(&e, Pick::Constraint(0)), [[[x, 12.0], [x, 0.0]]]);
        let (q, f0, f1) = (solved(&e, "q"), solved(&e, "e"), solved(&e, "f"));
        let l = e.labels().into_iter().find(|l| l.pick == Pick::Constraint(1)).unwrap();
        assert_eq!(l.line.len(), 1);
        let [from, foot] = l.line[0];
        assert!((from[0] - q[0]).abs() < 1e-9 && (from[1] - q[1]).abs() < 1e-9, "{from:?}");
        let (d, w) = ([f1[0] - f0[0], f1[1] - f0[1]], [foot[0] - q[0], foot[1] - q[1]]);
        assert!((d[0] * w[0] + d[1] * w[1]).abs() < 1e-9, "not square to the line");
        assert!(((foot[0] - f0[0]) * d[1] - (foot[1] - f0[1]) * d[0]).abs() < 1e-9, "foot off the line");
    }

    /// A distance between parallel lines, written from a corner of a rectangle to the far side,
    /// stands across a third of the two, not down the side through the corner (sketch_test3).
    #[test]
    fn a_distance_between_parallel_lines_stands_between_them() {
        let e = sketch_of(json!({
            "points": {"p1": [0, 0], "p2": [10, 0], "p3": [10, 8], "p4": [0, 8]},
            "lines": {"l1": {"from": "p1", "to": "p2"}, "l2": {"from": "p4", "to": "p1"}, "l3": {"from": "p2", "to": "p3"}, "l4": {"from": "p3", "to": "p4"}},
            "constraints": [{"type": "point_line", "point": "p1", "line": "l4", "value": 8}]}));
        let third = |x: f64| (x * 1e9).round() / 1e9;
        // A third along `l4` from its start `p3` (10, 8), the label halfway up.
        assert_eq!(dimension_line(&e, Pick::Constraint(0)), [[[third(20.0 / 3.0), 0.0], [third(20.0 / 3.0), 8.0]]]);
        let label = e.labels().into_iter().find(|l| l.pick == Pick::Constraint(0)).unwrap();
        assert_eq!(label.at.map(third), [third(20.0 / 3.0), 4.0]);
        // Shifted lines: a third into the stretch they share, 6 to 10 along `low`.
        let e = sketch_of(json!({
            "points": {"a": [0, 0], "b": [10, 0], "c": [6, 5], "d": [20, 5]},
            "lines": {"low": {"from": "a", "to": "b"}, "high": {"from": "c", "to": "d"}},
            "constraints": [{"type": "point_line", "point": "c", "line": "low", "value": 5}]}));
        assert_eq!(dimension_line(&e, Pick::Constraint(0)), [[[third(22.0 / 3.0), 5.0], [third(22.0 / 3.0), 0.0]]]);
    }

    /// A distance between two points is one segment between them.
    #[test]
    fn distance_dimension_joins_its_points() {
        let e = sketch_of(json!({"points": {"a": [0, 0], "b": [30, 40]},
            "constraints": [{"type": "distance", "points": ["a", "b"], "value": 50}]}));
        assert_eq!(dimension_line(&e, Pick::Constraint(0)), [[[0.0, 0.0], [30.0, 40.0]]]);
    }

    /// A horizontal distance has extension lines up to a dimension line level with its label, and
    /// a vertical one the same, sideways.
    #[test]
    fn horizontal_and_vertical_dimensions_have_extension_lines() {
        let e = sketch_of(json!({"points": {"a": [0, 0], "b": [20, 10], "c": [0, 0], "d": [20, 10]},
            "constraints": [{"type": "horizontal_distance", "points": ["a", "b"], "value": 20},
                            {"type": "vertical_distance", "points": ["c", "d"], "value": 10}]}));
        assert_eq!(dimension_line(&e, Pick::Constraint(0)), [[[0.0, 0.0], [0.0, 5.0]], [[0.0, 5.0], [20.0, 5.0]], [[20.0, 5.0], [20.0, 10.0]]]);
        assert_eq!(dimension_line(&e, Pick::Constraint(1)), [[[0.0, 0.0], [10.0, 0.0]], [[10.0, 0.0], [10.0, 10.0]], [[10.0, 10.0], [20.0, 10.0]]]);
    }

    /// A reference dimension is drawn with the same line as a driving one.
    #[test]
    fn a_reference_dimension_has_its_line() {
        let e = sketch_of(json!({
            "points": {"a": [0, 0], "b": [30, 0], "c": [5, 12]},
            "lines": {"low": {"from": "a", "to": "b"}},
            "measures": {"gap": {"type": "point_line", "point": "c", "line": "low"}}}));
        assert_eq!(dimension_line(&e, Pick::Measure("gap".into())), [[[5.0, 12.0], [5.0, 0.0]]]);
    }

    /// A length, a radius and a diameter label stand alone: no line under them.
    #[test]
    fn lengths_radii_and_diameters_have_no_line() {
        let e = sketch_of(json!({
            "points": {"a": [0, 0], "b": [10, 0], "o": [20, 0], "s": [25, 0], "t": [20, 5], "h": [40, 0]},
            "lines": {"base": {"from": "a", "to": "b"}},
            "arcs": {"bend": {"center": "o", "from": "s", "to": "t"}},
            "circles": {"hole": {"center": "h", "diameter": 4}},
            "constraints": [{"type": "length", "line": "base", "value": 10}, {"type": "radius", "arc": "bend", "value": 5}]}));
        let labels = e.labels();
        for pick in [Pick::Constraint(0), Pick::Constraint(1), Pick::Curve("hole".into())] {
            let l = labels.iter().find(|l| l.pick == pick).unwrap_or_else(|| panic!("no label for {pick:?}"));
            assert!(l.line.is_empty(), "{pick:?}");
        }
    }
}
