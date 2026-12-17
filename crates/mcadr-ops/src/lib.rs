//! Datum operations: pure functions from parameters and input values (bodies, sketches) to a
//! new value.

mod bend;
mod bent;
mod boolean;
mod bounded;
mod bounds;
mod branch;
mod component;
mod copies;
mod cut;
mod edge_finish;
mod flange;
mod loft;
mod mirror;
mod mirror_cuts;
mod mirror_flange;
mod pattern;
mod revolve;
mod rib;
mod sheet;
mod sketch;
mod trim;
mod unfold;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::RangeInclusive;

pub use bend::{BendBlank, BendDims, BendImprint, BendPanel, BendRim, BendStrip, BendStrips, bend_blank, bend_imprint, bend_panels, bend_strips};
pub use bent::NearBend;
pub use boolean::{BooleanKind, boolean};
pub use bounded::ChainCopy;
pub use component::strip_body; // TEMPORARY: the strip's step, before its placement into the sheet
pub use component::{Forming, PartDef, PartFeature, PartParameter, Roles, SectionSide, Tool, tool};
pub use copies::{Copies, Place};
use cut::{Reach, from_face, through_walls};
pub use edge_finish::{Chamfer, EdgeMode, edge_finish_cap_edges, edge_finish_caps, edge_finish_face, edge_finish_targets};
pub use flange::{
    BendPosition, BendRelief, Closing, Extent, FaceTarget, FlangeDims, FlangeLoop, FlangePath, Limit, Notch, PathFlange, Relief, WallTo, Width,
    flange_edges, flange_ends, flange_face_near, flange_loops, flange_path, flange_profile, flanges,
};
pub use loft::{DEFAULT_LOFT_GAP, LoftDims, loft};
use mcadr_brep::{Body, BrepError, Grid, TopoId, prism, terrain};
use mcadr_math::expr::{ExprError, Num};
use mcadr_math::{Rigid, Vec2, Vec3};
pub use mirror::TurnAxis;
pub use pattern::pattern_grid;
use revolve::{RollDims, Span};
pub use rib::{Formed, Imprint};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
pub use sheet::{Sheet, Side, path_ends, path_name, paths, sheet};
pub use sketch::{ChainPiece, within_rounding};
pub use sketch::{
    Developed, FlatSide, ORIGIN, OriginPlane, Placed, Projection, SketchPlane, Source, chosen, contour_at, crosses, depth_to, extrude_sketch,
    face_plane, open_curves, parallel, place, profile_curves, profile_regions,
};
pub use unfold::{
    BendCenter, BendDirection, DxfCurveMode, Flat, FlatPiece, LineCut, POLYLINE_DEVIATION, SketchDxf, SketchDxfOptions, dxf_from_layers,
    dxf_from_pieces, sheet_sides, sketch_dxf, sketch_dxf_with, unfold, unfold_side,
};

/// Live source data resolved by the graph before evaluating a sheet pattern.
#[derive(Clone, Debug, PartialEq)]
pub enum PatternSource {
    Extrude { profiles: Vec<String>, grow: bool },
    Mirror { before: usize },
}

/// In JSON the kind is the `"op"` field: `{"op": "prism", "polygon": [[0, 0], …], "z0": 0, "z1": 3}`.
/// Orientation of a drawing sheet node (`Op::DrawingSheet`, D378).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DrawingOrientation {
    Portrait,
    Landscape,
}

/// Evaluated value of a drawing sheet node in the document graph (D378, D379).
#[derive(Clone, Debug, PartialEq)]
pub struct DrawingSheetValue {
    pub standard: String,
    pub format: String,
    pub orientation: Option<DrawingOrientation>,
    pub title_block: Option<String>,
    pub gap_mm: Option<f64>,
    pub properties: BTreeMap<String, String>,
    pub hash: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Op {
    /// A drawing sheet in the document graph (D378, D379): references a JSON standard template
    /// (`standard`, e.g. `"ESKD"`), format (`"A4"`, `"A3"`, `"A4x3"`, …), optional orientation,
    /// title block form (`"form1"`, `"form2"`, `"form2a"`, or `""` for none), optional chain gap
    /// on the X canvas, and per-sheet property overrides. The previous sheet in the horizontal
    /// chain and an unfold to display are both optional. If both are used, the sheet comes first.
    DrawingSheet {
        standard: String,
        format: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        orientation: Option<DrawingOrientation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title_block: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap_mm: Option<f64>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        properties: BTreeMap<String, String>,
    },
    /// A named selection of features, or edges of its sole input body.
    FeatureGroup {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        edges: Vec<String>,
    },
    /// The first input, a body, across a plane (D247): the origin plane `base`, the work plane
    /// that is the second input, or plane face `face` of the second input (none: of the first).
    /// `turn`: not reflected but the same part half a turn about that axis of the plane, through
    /// its origin. Either way the body mirrored stays. Reflected, it is a new part; turned, a live
    /// copy to see and to take geometry from, which only sketches and work planes may take.
    Mirror {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<OriginPlane>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        face: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<TurnAxis>,
    },
    /// Mirror cuts into the first input. Each source contributes the cut result, its prior
    /// body, and its sketch, in that order. An external plane or face holder is last.
    MirrorCuts {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<OriginPlane>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        face: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        external_plane: bool,
    },
    /// Reflect one flange and its selected holes onto another edge of the same sheet.
    MirrorFlange {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<OriginPlane>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        face: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        external_plane: bool,
        #[serde(skip)]
        flange: Option<Box<Op>>,
    },
    /// Repeat selected sheet profiles on a grid or about an axis. The current sheet is
    /// followed by source/sketch pairs, then the axis support when circular.
    PatternCuts {
        #[serde(default = "zero")]
        count_x: Num,
        #[serde(default = "zero")]
        count_y: Num,
        #[serde(default = "zero")]
        step_x: Num,
        #[serde(default = "zero")]
        step_y: Num,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grow_x: Option<Num>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grow_y: Option<Num>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        circular: Option<CircularPattern>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        instances: Vec<PatternInstance>,
        /// The evaluator reads the live selections from the source cuts.
        #[serde(skip)]
        profiles: Vec<(TopoId, PatternSource)>,
    },
    /// A polygon in the XY plane extruded from `z0` to `z1`. No inputs.
    Prism { polygon: Vec<Vec2>, z0: Num, z1: Num },
    /// Round or bevel selected corners of a part's cross-section. Face selections add their
    /// corners; `exclude_edges` removes corners from the combined selection.
    EdgeFinish {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        edge: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        edges: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        faces: Vec<String>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        face: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        exclude_edges: Vec<String>,
        size: Num,
        /// Second setback along the other face. Mutually exclusive with angle_deg.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        second: Option<Num>,
        /// Angle at the end of the first setback, in degrees.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        angle_deg: Option<Num>,
        /// For each asymmetric chamfer, edge ID to the adjacent face carrying size.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        base_faces: BTreeMap<String, String>,
        #[serde(default)]
        mode: EdgeMode,
    },
    /// Rotation by `angle_deg` about `axis` through the origin, then translation. One input.
    /// Defaults: no translation, Z axis, no rotation.
    Transform {
        #[serde(default = "zero3")]
        translate: [Num; 3],
        #[serde(default = "z_axis")]
        axis: Vec3,
        #[serde(default = "zero")]
        angle_deg: Num,
    },
    /// The first input (target) combined with every further input (tools) in one pass. Tools
    /// must not touch each other; faces of different bodies must not be coplanar where they meet.
    /// With `through`, every tool is first stretched along that direction past the target on both
    /// sides: holes stay through when the target changes.
    Boolean {
        kind: BooleanKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        through: Option<Vec3>,
    },
    /// `count[0] × count[1]` copies of the input, copy `(i, j)` moved by `i·step[0] + j·step[1]`,
    /// as one body. Copies must not touch. One input.
    PatternGrid { count: [Num; 2], step: [[Num; 3]; 2] },
    /// Ground under a regular grid of heights down to the level `base`: node `(i, j)` stands at
    /// `origin + (i·step[0], j·step[1])` with height `heights[j·count[0] + i]`. No inputs.
    Terrain { origin: Vec2, step: [f64; 2], count: [u32; 2], heights: Vec<f64>, base: f64 },
    /// A sketch (points, lines, constraints), solved and placed: on the XY plane, on `plane`, or
    /// on the face with ID `face` of the input body. On a cylinder face of a rolled sheet, the
    /// sketch lies in the sheet's development, lengths along its neutral layer at `k_factor` of
    /// the thickness from the inside (0.5: the middle): coordinates of the flat blank; on a plane
    /// face of sheet metal, the K-factor a cut across its bends goes on through the blank at (D197). `project`
    /// names geometry projected into the sketch as fixed curves and points to dimension from (see
    /// [`Projection`]): edges and vertices of a body by `id`, elements of another sketch by
    /// `element`, from the input named `from` (none: the first). Inputs: a work plane or the body
    /// holding the face first, if it lies on one; then the bodies and sketches it projects from.
    /// `flat`: the sketch lies on the flat blank of its first input, a sheet body, seen from
    /// that side (D222): its coordinates are the blank's, `k_factor` (required) the K-factor the
    /// bends are laid flat at; not with `plane` or `face`. A cut from it is the sheet cut at that
    /// place on the blank. `project` also takes the blank's outline and bend lines (`blank`).
    Sketch {
        sketch: mcadr_sketch::Sketch,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plane: Option<SketchPlane>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        face: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        k_factor: Option<Num>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        flat: Option<FlatSide>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        project: BTreeMap<String, Projection>,
    },
    /// The closed profiles of the input sketch swept from `z0` to `z1` along its normal (either
    /// may be the larger); a loop inside another is a hole. `symmetric`: `z1` deep, half on each
    /// side of the sketch. Up to a plane (D150): the work plane as the last input instead of
    /// `z1`, parallel to the sketch. `mode` (D185, D187): a new body (the default), or added to
    /// (`join`), cut from (`cut`) or intersected with (`intersect`) the target body, the first
    /// input. From a face of the target the depth's sign is geometry: out of the body positive,
    /// into it negative; a boss is a join out of the face, a pocket a cut into it. `through`: a
    /// cut from a face of the target through to the opposite face, without `z1`. `profiles`
    /// (D191): curves of the sketch, each choosing the closed loop it is on with its holes; none:
    /// every closed loop; open chains are left out. Inputs: the target unless new, the sketch,
    /// then the plane if any.
    Extrude {
        #[serde(default = "zero")]
        z0: Num,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        z1: Option<Num>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        symmetric: bool,
        #[serde(default, skip_serializing_if = "Mode::is_new")]
        mode: Mode,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        through: bool,
        /// Through one wall only, the one the sketch lies on: sheet metal's cut, as the blank is
        /// punched (D196); with `join`, metal added to an edge of the blank, the wall going on in
        /// its plane (D222). With `through`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        wall: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        profiles: Vec<String>,
        /// A cut of sheet metal on its blank only (D226): the body stays as it is, its blank and
        /// DXF take the cut (see [`blank_cut`]). With `wall`, `mode: cut`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        blank_only: bool,
        /// How wide the laser cuts, from the part's sheet rule: with `wall`, `mode: cut`, an open line
        /// of the sketch is a cut this wide in the part and one line in the DXF (D235).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kerf: Option<Num>,
    },
    /// A work plane (D150), `offset` along its normal from the origin plane `base` (XY when not
    /// given), from the input work plane, from plane face `face` of the input body, or through
    /// three `points` (D204): its origin the first, its X toward the second, its normal by the
    /// right hand from the second to the third. Sketches lie on it (as their input), extrusions go
    /// up to it. With `line`, a line of the sketch that is its one input, the plane goes through that
    /// line, square to the sketch; its origin the line's start, its X along the line. No input, the
    /// plane, the body, the sketch, or what the points are of (up to three).
    Plane {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<OriginPlane>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        face: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        points: Vec<Spot>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        line: Option<LineOf>,
        #[serde(default = "zero")]
        offset: Num,
    },
    /// A work axis with one input, a body's cylinder face or a point in a planar sketch.
    Axis { support: AxisSupport },
    /// Bend a flat sheet along the named line of a face sketch (D312). Inputs: sheet, sketch.
    Bend {
        line: String,
        #[serde(default = "right_angle")]
        angle: Num,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left: Option<bool>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        flip: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<Num>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thickness: Option<Num>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        k_factor: Option<Num>,
    },
    /// Flanges (M8, D205) on edges `edges` of the input sheet metal: an end's long edge, or a
    /// wall's edge on the sheet's side face (along the wall, outward). A bend of inner `radius`
    /// (the part's rule's, put here when the model is built) turning by `angle` degrees (an end:
    /// toward the sheet's front side; a wall: outward; `flip`: the other way), and a wall beyond
    /// it, `height` from the outer surface of the sheet square to it, up to the flange's highest
    /// point (D229). At 180°, `height` is the straight return length from the second tangency.
    /// `height_along`: along the flange from where its outer surface meets the
    /// sheet's, D205). The input: the sheet, then the work planes named in `to`.
    Flange {
        /// The inputs are the sheet, an edge group of that sheet and an optional profile sketch.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        path: bool,
        #[serde(default)]
        edges: Vec<String>,
        /// The wall's height (D205): square to the sheet, up to its highest point. With `to_face`
        /// (D305) it is still this height; a non-right angle there makes the wall's length along
        /// the flange follow from it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<Num>,
        /// The height along the flange (D205), not square to the sheet (D229).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        height_along: bool,
        #[serde(default = "right_angle")]
        angle: Num,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<Num>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        flip: bool,
        /// The relief where flanges meet at a corner (D229): square, or round, a circle of
        /// `relief_diameter` about where their bend lines meet, cut through the blank laid at
        /// `k_factor`. Both the part's sheet rule's, put here when the model is built.
        #[serde(default, skip_serializing_if = "Relief::is_square")]
        relief: Relief,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relief_diameter: Option<Num>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        k_factor: Option<Num>,
        /// How walls of flanges meeting at a corner close it (D229), `corner_gap` apart (the
        /// part's sheet rule's).
        #[serde(default, skip_serializing_if = "Closing::is_open")]
        corner: Closing,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        corner_gap: Option<Num>,
        /// In a mitre with a neighbour of another angle (D238): the lower wall goes up to the top
        /// of the higher.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        level_walls: bool,
        /// How much of each edge a flange takes (D229): all of it by default.
        #[serde(default, skip_serializing_if = "Extent::is_edge")]
        extent: Extent<Num>,
        /// The relief cut into the sheet beside the bend of a flange narrower than its edge (D229),
        /// `bend_relief_width` along the edge and `bend_relief_depth` into the sheet: the rule's.
        #[serde(default, skip_serializing_if = "BendRelief::is_none")]
        bend_relief: BendRelief,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bend_relief_width: Option<Num>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bend_relief_depth: Option<Num>,
        /// Where the bend lies against the edge (D229): beyond it (default) or flush.
        #[serde(default, skip_serializing_if = "BendPosition::is_outside")]
        bend_position: BendPosition,
        /// The work planes the wall's sides and free edge go to (D229), a gap short of them: the
        /// wall grows or is cut square to itself, the bend stays. The free edge's plane takes the
        /// place of `height`. Each plane an input of the flange, so that two parts may meet at one
        /// joint plane, not knowing of each other.
        #[serde(default, skip_serializing_if = "WallTo::is_empty")]
        to: WallTo<PlaneTo>,
        /// The flange reaches a flat face of another body (D305): the wall's outer surface lies
        /// parallel to it, `gap` from it — absolutely, `gap` zero when they touch — and the angle
        /// and the wall's cross place (the bend's set-back) are derived from it. The body is an
        /// input of the flange, as a work plane of `to` is: parts meet without knowing of each
        /// other. Takes `height` (the usual D205 height, square to the sheet; a non-right angle
        /// there makes the wall's length along the flange follow from it), one edge, no
        /// `height_along`, no `angle` but a right one. `flip` reverses the wall's direction along
        /// the selected face. On the side edge of a flat sheet, where the face's plane meets the sheet's
        /// outer surface past it, the sheet is lengthened by a strip to the bend, square to the edge
        /// at both ends (D311).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_face: Option<FaceTo>,
    },
    /// Sheet metal from the input sketch's path: its lines and arcs (an open chain, from point
    /// `start` or else from its end named first) given `thickness` on `side` of the path (looking
    /// along it), bent at every corner of two lines with inner `radius`, rolled along every arc
    /// (tangent to its neighbours by the sketch's constraints, D200), and extruded from `z0` to `z1`
    /// along the sketch's normal. One input: a sketch. The thickness and the radius are the part's sheet rule's
    /// (D193), put here when the model is built; a file has its own only from before rules.
    Sheet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thickness: Option<Num>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<Num>,
        side: Side,
        z0: Num,
        z1: Num,
        /// A curve of the open chain to take, or the group of the sketch whose lines and arcs are
        /// it (one open chain: its name outlives a rebuild of the group); none: the sketch's only
        /// one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<String>,
    },
    /// A loft flange from two sketch profiles (D264). Curved profiles are faceted to `tolerance`.
    /// The sheet rule sets the thickness and bend dimensions. A closed transition opens by `gap`.
    Loft {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thickness: Option<Num>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<Num>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        k_factor: Option<Num>,
        side: Side,
        tolerance: Num,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap: Option<Num>,
    },
    /// A face of sheet metal (D195): the closed profiles of the input sketch (curves `profiles`
    /// choose them, D191; none: every one) as a plate of `thickness`, on the sketch's front
    /// (`flip`: its back; `symmetric`: half each way). The thickness is the part's sheet rule's,
    /// put here when the model is built (D193). One input: a sketch.
    Plate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thickness: Option<Num>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        flip: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        symmetric: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        profiles: Vec<String>,
    },
    /// The closed profile of the input sketch (curves `profiles` choose it, D191) turned about
    /// the sketch's line `axis` by `angle` degrees (360, the default: a full turn), a new body
    /// (D206). Seen from the axis line's end `to`, the turn is counterclockwise. An edge parallel
    /// to the axis turns into a cylinder, an oblique one into a cone, one square to it into a
    /// plane, an arc into a torus or, centred on the axis, a sphere; an oblique edge reaching the
    /// axis (a cone to a point) is refused. One input: a sketch.
    Revolve {
        axis: String,
        #[serde(default = "full_turn")]
        angle: Num,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        profiles: Vec<String>,
    },
    /// Rolled sheet metal (D207): line `path` of the input sketch (none: its only line other than
    /// the axis and construction lines) turned about the sketch's line `axis`: parallel to it, a
    /// shell; oblique, a cone. The sheet lies on `side` of the line looking along it, its ends
    /// square to it. `angle` degrees (360, the default: a whole turn) it goes round: a whole
    /// turn leaves `gap` millimetres open at the seam, along the neutral layer at the larger end,
    /// half each side of the sketch's plane (none or 0 is refused: the sheet would close and not
    /// unroll); a piece starts at the sketch's plane and turns as `revolve` does, `gap` unused
    /// (D213). The thickness and K-factor are the part's sheet rule's, put here when the
    /// model is built. One input: a sketch.
    Rolled {
        axis: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        side: Side,
        #[serde(default = "full_turn")]
        angle: Num,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap: Option<Num>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thickness: Option<Num>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        k_factor: Option<Num>,
    },
    /// Rolled sheet metal (a shell) trimmed by a work plane (D211): what lies on the side the
    /// plane's normal points to goes (`flip`: the other side). The cut follows where the plane
    /// meets the neutral layer at `k_factor` (the part's rule's, put here when the model is
    /// built), its wall square to the sheet. Inputs: the body, then the work plane.
    Trim {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        flip: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        k_factor: Option<Num>,
    },
    /// The end of a branch pipe cut to sit on a main one (D227): where the branch's neutral layer
    /// at `k_factor` (its part's rule's, put here when the model is built) meets the main pipe's
    /// outer cylinder, the end beyond it gone, the wall square to the sheet. Both are rolled
    /// shells. Inputs: the branch, then the main pipe.
    Saddle {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        k_factor: Option<Num>,
    },
    /// The hole in a main pipe for a branch set on it (D227): where the branch's bore meets the
    /// main pipe's outer cylinder, cut square to the sheet; laid in the blank at the main pipe's
    /// `k_factor`. Both are rolled shells. Inputs: the main pipe, then the branch.
    BranchHole {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        k_factor: Option<Num>,
    },
    /// Ribs rolled along the open chains of a sketch on a flat wall of sheet metal (D250): by the
    /// tool `tool` of the library (its `diameter`, `depth`, `shoulder` and `min_length` put here
    /// when the model is built). The rib rises out of the sketch's face, or into it (`flip`). The
    /// sheet's blank does not change. Inputs: the sheet, then the sketch.
    Rib {
        tool: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        flip: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diameter: Option<Num>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        depth: Option<Num>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shoulder: Option<Num>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_length: Option<Num>,
    },
    /// A library part placed in the part (D260, D261): `part` is the tool's definition, written
    /// into the model — its features build its body, the `cut` role's extrusion cuts the sheet
    /// with its sketch's profile. `params` give the definition's parameters other values;
    /// `library` and `group` say which library element it came from (to update it from the
    /// library later), the model is built without the library. A `line` placement turns the
    /// tool's `axis` along a line of the input sketch and feeds the line's length to the
    /// parameter `fit`; a `point` placement puts it at a point of the sketch, its axis unturned.
    /// The profile, laid on the wall the placement's sketch lies on, punches one wall through as
    /// a press punch does (D196); the sheet and its blank take the cut, nothing else does. A
    /// part whose `form` role is set forms the sheet instead, along each line placement (D261):
    /// the `form` role's section, extruded, is the die's working curve; the wall's material in
    /// the forming zone is laid along it, a thickness `thickness` off, and the zone's contour is
    /// cut into the blank (its DXF). `thickness` and `radius` come from the part's sheet rule
    /// when the model is built: the forming transitions are arcs of `radius` tangent to the
    /// sheet's faces. Inputs: the sheet, then the sketch the placements name. Refused: a
    /// parameter the part has not, no placements, a line or a point the sketch has not, a line
    /// placement of a part without an `axis`, a `cut` role that is no extrusion of a sketch, a
    /// profile off the wall's plane; a legacy tool that forms at a point, a `form` role that is no
    /// extrusion of a sketch or whose section is no chain of lines and arcs, a sheet thickness
    /// outside the part's range, a die the transitions do not reach; a part with both roles, or
    /// with a `hinge`, comes next. A `forming` definition (D288) takes two named sketches and
    /// builds a straight tongue at a point on a flat plate, with its pre-cut on the blank.
    Component {
        part: PartDef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        library: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        params: BTreeMap<String, Num>,
        placements: Vec<Placement>,
        /// The sheet's thickness, from the part's sheet rule: put here when the model is built.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thickness: Option<Num>,
        /// The sheet's bend radius, from the part's sheet rule: the forming transitions' radius.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<Num>,
        /// The neutral layer for developing a rounded stamp (D294).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        k_factor: Option<Num>,
    },
    /// The flat blank of sheet metal (a rolled sheet, a sheet from a path): the sheet's faces on
    /// the side of face `face`, plane and bent, laid flat with every cut; bends by their neutral
    /// layer at `k_factor` of the thickness (the K-factor cuts on bends were sketched with). Seen
    /// from that face's side, its corner at the origin. Exported as DXF. One input: the body.
    Unfold { face: String, k_factor: Num },
}

/// Said when sheet metal is built with no rule giving its thickness.
const NO_SHEET_RULE: &str = "sheet metal takes its thickness and bend radius from the part's sheet rule: give the part one";
const NO_SHEET_THICKNESS: &str = "loft takes its thickness from the part's sheet rule: give the part one";

/// Said when rolled sheet metal is built with no rule giving its thickness and K-factor.
const NO_ROLL_RULE: &str =
    "rolled sheet metal takes its thickness and K-factor (for the gap at its seam) from the part's sheet rule: give the part one with both";

/// Said when a library part forms a sheet built with no rule giving its thickness and bend radius.
const NO_FORM_RULE: &str = "a placed part forms the sheet by its thickness and bend radius, from the part's sheet rule: give the part one with both";

/// What an extrusion does with its target body (D185).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    New,
    Join,
    Cut,
    Intersect,
}

impl Mode {
    fn is_new(&self) -> bool {
        *self == Self::New
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Join => "join",
            Self::Cut => "cut",
            Self::Intersect => "intersect",
        }
    }
}

fn optional_num(value: &Option<Num>) -> Result<f64, BrepError> {
    value.as_ref().map_or(Ok(0.0), num)
}

fn zero() -> Num {
    Num::Value(0.0)
}

fn right_angle() -> Num {
    Num::Value(90.0)
}

fn zero3() -> [Num; 3] {
    [zero(), zero(), zero()]
}

/// A work plane an edge of a flange's wall goes to (D229), `gap` short of it: its name among the
/// flange's inputs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PlaneTo {
    pub plane: String,
    #[serde(default = "zero")]
    pub gap: Num,
}

/// A flat face another body a flange reaches (D305): the face's ID (hex), the body it is of, named
/// among the flange's inputs, and the gap from it, zero when they touch. The wall's outer surface
/// lies parallel to the face, `gap` from it; the angle and the wall's cross place are derived from
/// the face, `height` stays the wall's own D205 height, square to the sheet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FaceTo {
    /// The face's ID, as a sketch names it.
    pub face: String,
    /// The input body the face is of.
    pub from: String,
    pub gap: Num,
}

/// A number of a resolved operation (see [`Op::resolve`]).
/// A sketch feature's value (see [`Op::Sketch`]). Its first input is what it lies on, if it lies
/// on a work plane or on a face (`face`); every other input is one its projections take
/// geometry from, by name (`from`, D214); a projection without `from` takes the first.
#[allow(clippy::too_many_arguments)]
fn sketch_value(
    sketch: &mcadr_sketch::Sketch,
    plane: Option<&SketchPlane>,
    face: Option<&str>,
    k_factor: Option<&Num>,
    flat: Option<FlatSide>,
    project: &BTreeMap<String, Projection>,
    values: &[&Value],
    names: &[&str],
) -> Result<Placed, BrepError> {
    // What it lies on, and whether the first input is that.
    let (on, host, lies_on) = match values.first() {
        Some(Value::Plane(p)) => {
            if plane.is_some() || face.is_some() || k_factor.is_some() || flat.is_some() {
                return Err(BrepError::Sketch("a sketch on a work plane takes no `plane`, `face`, `k_factor` or `flat`".into()));
            }
            (Some(p), None, 1)
        }
        Some(v) if face.is_some() || flat.is_some() => {
            let host = if flat.is_some() { v.blank() } else { v.body() };
            (plane, Some(host.ok_or_else(|| BrepError::Sketch("a sketch on a face or the blank takes the body as its first input".into()))?), 1)
        }
        _ => (plane, None, 0),
    };
    // The sheet's blank, if the sketch lies on it.
    let blank = match (flat, host) {
        (Some(side), Some(_)) => {
            if plane.is_some() || face.is_some() {
                return Err(BrepError::Sketch("a sketch on the blank takes no plane or face".into()));
            }
            let k = k_factor.ok_or_else(|| BrepError::Sketch("a sketch on the blank needs the sheet's k_factor".into()))?;
            Some(values[0].with_stamp_cuts(values[0].unfold_sheet(side == FlatSide::Back, num(k)?)?)?)
        }
        _ => None,
    };
    let input = |from: Option<&str>| match from {
        None => Ok(0),
        Some(n) => names.iter().position(|m| *m == n).ok_or_else(|| BrepError::Sketch(format!("a projection is `from` `{n}`, not an input"))),
    };
    for k in lies_on..values.len() {
        if !project.values().any(|p| input(p.from.as_deref()).is_ok_and(|i| i == k)) {
            return Err(BrepError::Sketch(format!(
                "input {} of a sketch is neither what it lies on (a work plane, a body with `face`) nor projected from (`project`)",
                k + 1
            )));
        }
    }
    let source = |from: Option<&str>| {
        let index = input(from)?;
        match values.get(index) {
            Some(v) if index == 0 && flat.is_some() => {
                v.blank().map(Source::Body).ok_or_else(|| BrepError::Sketch("a projection on the blank takes a sheet".into()))
            }
            Some(Value::Body(b)) => Ok(Source::Body(b)),
            Some(Value::Formed(f)) => Ok(Source::Body(&f.body)),
            Some(Value::PathFlange(f)) => Ok(Source::Body(&f.body)),
            Some(Value::Sketch(s)) => Ok(Source::Sketch(s)),
            Some(Value::Plane(_)) => {
                Err(BrepError::Sketch("a projection names the input it takes geometry from (`from`), not the work plane".into()))
            }
            Some(_) => Err(BrepError::Sketch("a projection takes geometry from a body or a sketch".into())),
            None => Err(BrepError::Sketch("a projection takes geometry from an input of the sketch".into())),
        }
    };
    place(sketch, on, host, face, k_factor.map(num).transpose()?, project, &source, blank.as_ref())
}

fn num(n: &Num) -> Result<f64, BrepError> {
    n.value().ok_or_else(|| BrepError::Invalid(format!("`{n}` is not evaluated: resolve the operation's parameters first")))
}

fn vec3(v: &[Num; 3]) -> Result<Vec3, BrepError> {
    Ok(Vec3::new(num(&v[0])?, num(&v[1])?, num(&v[2])?))
}

/// A count: a whole number, not negative.
fn count(n: &Num) -> Result<u32, BrepError> {
    let v = num(n)?;
    if v >= 0.0 && v <= f64::from(u32::MAX) && v.fract() == 0.0 {
        Ok(v as u32)
    } else {
        Err(BrepError::Degenerate(format!("a count must be a whole number, got {v}")))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AxisSupport {
    Face(String),
    Point(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CircularPattern {
    pub count: Num,
    pub angle: Num,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub face: Option<String>,
}

/// An adjustment to a rectangular sheet pattern cell, indexed from the source.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PatternInstance {
    pub cell: [u32; 2],
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suppressed: bool,
    #[serde(default)]
    pub offset: [f64; 2],
}

/// A resolved element of an advanced group. The dependencies are the source operation's own inputs.
pub struct SheetGroupSource<'a> {
    pub id: TopoId,
    pub op: &'a Op,
    pub before: &'a Value,
    pub sketch: Option<&'a Value>,
}

struct GroupFinish {
    source: TopoId,
    /// For an asymmetric chamfer the pair follows the half-edge of its reference face.
    edges: Vec<[TopoId; 2]>,
    size: f64,
    mode: EdgeMode,
    second: Option<edge_finish::Second>,
}

fn resolve_circular_axis(spec: &CircularPattern, support: &Value) -> Result<WorkAxis, BrepError> {
    match (&spec.edge, &spec.face, support) {
        (None, None, Value::Axis(axis)) => Some(*axis),
        (None, Some(face), support) => {
            let body = support.body().ok_or_else(|| BrepError::Invalid("a face axis needs a body".into()))?;
            Some(WorkAxis::from_face(body, face)?)
        }
        (Some(edge), None, support) => support.body().and_then(|body| {
            let id = TopoId::parse(edge)?;
            let index = body.edges().binary_search_by_key(&id, |edge| edge.id).ok()?;
            WorkAxis::from_edge(body, &body.edges()[index])
        }),
        _ => None,
    }
    .ok_or_else(|| BrepError::LostReference("choose a work axis, straight edge or cylindrical face for the circular pattern".into()))
}

fn repeat_stamps(feature: TopoId, op: &Op, target: &Value, support: Option<&Value>, sources: &[SheetGroupSource<'_>]) -> Result<Value, BrepError> {
    let body = target.body().ok_or_else(|| BrepError::Sketch("a sheet pattern needs a body".into()))?;
    let blank = target.blank().ok_or_else(|| BrepError::Sketch("a sheet pattern needs a sheet body".into()))?;
    let layout = match op {
        Op::PatternCuts { count_x, count_y, step_x, step_y, grow_x, grow_y, instances, circular: None, .. } => {
            let [nx, ny] = [count(count_x)?, count(count_y)?];
            let step = Vec2::new(num(step_x)?, num(step_y)?);
            let growth = Vec2::new(optional_num(grow_x)?, optional_num(grow_y)?);
            let valid_step = |n, d: f64| d.is_finite() && (n == 1 || d != 0.0);
            if nx == 0 || ny == 0 || !valid_step(nx, step.x) || !valid_step(ny, step.y) || !growth.x.is_finite() || !growth.y.is_finite() {
                return Err(BrepError::Invalid("a sheet pattern needs positive counts and finite non-zero steps".into()));
            }
            validate_pattern_instances(instances)?;
            bent::PatternLayout::Grid([nx, ny], step, growth, instances)
        }
        Op::PatternCuts { circular: Some(spec), instances, grow_x, grow_y, .. } => {
            if !instances.is_empty() || grow_x.is_some() || grow_y.is_some() {
                return Err(BrepError::Invalid("instance adjustments and step growth require a rectangular sheet pattern".into()));
            }
            let support = support.ok_or_else(|| BrepError::Invalid("a circular pattern needs an axis input".into()))?;
            let axis = resolve_circular_axis(spec, support)?;
            let count = count(&spec.count)?;
            let angle = num(&spec.angle)?;
            if count == 0 || !angle.is_finite() || (count > 1 && angle == 0.0) {
                return Err(BrepError::Invalid("a circular pattern needs a positive count and a non-zero angle".into()));
            }
            bent::PatternLayout::Circular { axis, count, angle }
        }
        Op::MirrorCuts { base, face, .. } => bent::PatternLayout::Reflected(mirror_plane(body, *base, face.as_deref(), support)?),
        _ => return Err(BrepError::Unsupported("stamps can be repeated by a sheet pattern or mirror".into())),
    };
    let mut current = target.clone();
    for source in sources {
        let Op::Component { part, params, placements, thickness, radius, k_factor, .. } = source.op else {
            return Err(BrepError::Unsupported("repeat stamps separately from cuts and edge finishes".into()));
        };
        let Some(forming) = &part.forming else {
            return Err(BrepError::Unsupported("only formed stamps can be repeated".into()));
        };
        let sketch = source.sketch.ok_or_else(|| BrepError::Sketch("a stamp source needs a placement sketch".into()))?;
        let base = component::stamp_placement(part, placements, &[source.before, sketch])?;
        let rule = [thickness.as_ref(), radius.as_ref(), k_factor.as_ref()];
        match layout {
            bent::PatternLayout::Grid([nx, ny], step, growth, instances) => {
                let [gx, gy] = bent::grid_axes(blank, base.face, base.normal)?;
                for ix in 0..nx {
                    for iy in 0..ny {
                        if ix == 0 && iy == 0 {
                            continue;
                        }
                        let instance = instances.iter().find(|entry| entry.cell == [ix, iy]);
                        if instance.is_some_and(|entry| entry.suppressed) {
                            continue;
                        }
                        let delta = bent::cell_delta([ix, iy], step, growth, instance);
                        let placement = component::StampPlacement {
                            face: base.face,
                            origin: base.origin + gx * delta.x + gy * delta.y,
                            x: base.x,
                            y: base.y,
                            normal: base.normal,
                            mirrored: base.mirrored,
                        };
                        let copy = TopoId::derive("pattern_stamp").id(feature).id(source.id).index(u64::from(ix)).index(u64::from(iy)).finish();
                        current = component::form_stamp_at(copy, part, forming, params, rule, &current, &placement)?;
                    }
                }
            }
            bent::PatternLayout::Circular { axis, count, angle } => {
                if !self::sketch::nearly_parallel(axis.direction, base.normal) {
                    return Err(BrepError::Unsupported("circular stamp pattern requires an axis perpendicular to the stamp face".into()));
                }
                if count <= 1 {
                    continue;
                }
                let intervals = if angle.abs() == 360.0 { count } else { count - 1 };
                let pitch = angle.to_radians() * axis.direction.dot(base.normal).signum() / f64::from(intervals);
                let center = axis.origin + base.normal * (base.origin - axis.origin).dot(base.normal);
                let z = base.normal;
                for k in 1..count {
                    let theta = pitch * f64::from(k);
                    let (s, c) = (libm::sin(theta), libm::cos(theta));
                    let rot = |v: Vec3| v * c + z.cross(v) * s + z * z.dot(v) * (1.0 - c);
                    let placement = component::StampPlacement {
                        face: base.face,
                        origin: center + rot(base.origin - center),
                        x: rot(base.x),
                        y: rot(base.y),
                        normal: base.normal,
                        mirrored: base.mirrored,
                    };
                    let copy = TopoId::derive("pattern_stamp.circular").id(feature).id(source.id).index(u64::from(k)).finish();
                    current = component::form_stamp_at(copy, part, forming, params, rule, &current, &placement)?;
                }
            }
            bent::PatternLayout::Reflected(plane) => {
                let pn = plane.normal;
                let pn_len2 = pn.dot(pn);
                if pn_len2 == 0.0 || pn.dot(base.normal).abs() > 1e-6 * libm::sqrt(pn_len2) {
                    return Err(BrepError::Unsupported("mirror plane must be perpendicular to the stamp face".into()));
                }
                let reflect_dir = |v: Vec3| v - pn * (2.0 * v.dot(pn) / pn_len2);
                let reflect_pt = |p: Vec3| plane.origin + reflect_dir(p - plane.origin);
                let placement = component::StampPlacement {
                    face: base.face,
                    origin: reflect_pt(base.origin),
                    x: reflect_dir(base.x),
                    y: -reflect_dir(base.y),
                    normal: base.normal,
                    mirrored: !base.mirrored,
                };
                let copy = TopoId::derive("mirror_stamp").id(feature).id(source.id).finish();
                current = component::form_stamp_at(copy, part, forming, params, rule, &current, &placement)?;
            }
        }
    }
    Ok(current)
}

/// Repeat a group's profile effects, then resolve its edge finishes on each copy.
pub fn repeat_sheet_group(
    feature: TopoId,
    op: &Op,
    target: &Value,
    support: Option<&Value>,
    sources: &[SheetGroupSource<'_>],
) -> Result<Value, BrepError> {
    if sources.iter().any(|s| matches!(s.op, Op::Component { .. })) {
        return repeat_stamps(feature, op, target, support, sources);
    }
    let body = target.body().ok_or_else(|| BrepError::Sketch("a sheet group needs a body".into()))?;
    let layout = match op {
        Op::PatternCuts { count_x, count_y, step_x, step_y, grow_x, grow_y, instances, circular: None, .. } => bent::PatternLayout::Grid(
            [count(count_x)?, count(count_y)?],
            Vec2::new(num(step_x)?, num(step_y)?),
            Vec2::new(optional_num(grow_x)?, optional_num(grow_y)?),
            instances,
        ),
        Op::MirrorCuts { base, face, .. } => bent::PatternLayout::Reflected(mirror_plane(body, *base, face.as_deref(), support)?),
        _ => return Err(BrepError::Unsupported("these sheet groups need a rectangular array or an explicit mirror plane".into())),
    };
    let mut profiles = Vec::new();
    let mut vertices = std::collections::BTreeMap::new();
    let mut finishes = Vec::new();
    for source in sources {
        match source.op {
            Op::Extrude { mode: mode @ (Mode::Cut | Mode::Join), through: true, wall: true, blank_only: false, profiles: selection, .. }
                if finishes.is_empty() =>
            {
                let sketch = source.sketch.and_then(Value::sketch).ok_or_else(|| BrepError::Sketch("a sheet group profile needs a sketch".into()))?;
                let selected = chosen(source.id, sketch, selection)?;
                let copy = TopoId::derive("cut_grid.source").id(feature).id(source.id).finish();
                let rings: Vec<_> = self::sketch::profile_loops(copy, &selected)?.into_iter().map(|found| found.ring).collect();
                for (original, ring) in self::sketch::profile_loops(source.id, &selected)?.into_iter().zip(&rings) {
                    vertices.extend(original.ring.vertices.into_iter().flatten().zip(ring.vertices.iter().flatten().copied()));
                }
                profiles.push(bent::PatternProfile { sketch, rings, grow: *mode == Mode::Join });
            }
            Op::EdgeFinish { edge, edges, face, faces, exclude_edges, size, mode, second, angle_deg, base_faces } => {
                let before = source.before.body().ok_or_else(|| BrepError::Sketch("a sheet group finish needs a body".into()))?;
                let targets = edge_finish::edge_finish_targets(before, edge, edges, face, faces, exclude_edges)?;
                let extra = edge_finish::asymmetric(
                    *mode,
                    second.as_ref().map(num).transpose()?,
                    angle_deg.as_ref().map(num).transpose()?,
                    base_faces,
                    &targets,
                )?;
                let edges = targets
                    .into_iter()
                    .map(|id| {
                        let lost = || BrepError::LostReference(format!("sheet group: edge {id:?} must come from a selected profile"));
                        let mut sides = bent::edge_sides(before, id).ok_or_else(lost)?;
                        if let Some((_, bases)) = &extra {
                            let base = bases[&id];
                            if sides[1].1 == base {
                                sides.swap(0, 1);
                            } else if sides[0].1 != base {
                                return Err(BrepError::LostReference(format!("sheet group: face {base:?} is not adjacent to edge {id:?}")));
                            }
                        }
                        let vertex = |id| vertices.get(&id).copied().ok_or_else(lost);
                        Ok([vertex(sides[0].0)?, vertex(sides[1].0)?])
                    })
                    .collect::<Result<_, BrepError>>()?;
                finishes.push(GroupFinish { source: source.id, edges, size: num(size)?, mode: *mode, second: extra.map(|(second, _)| second) });
            }
            _ => return Err(BrepError::Unsupported("a sheet group repeats through profiles followed by edge finishes".into())),
        }
    }
    let result = bent::pattern_group(feature, body, &profiles, layout, &finishes)?;
    #[cfg(debug_assertions)]
    result.validate()?;
    Ok(Value::Body(result))
}

/// A selectable profile outline on the folded sheet.
#[derive(Debug)]
pub struct PatternContour {
    pub cell: [u32; 2],
    pub suppressed: bool,
    pub segments: Vec<[Vec3; 2]>,
}

pub fn validate_pattern_instances(instances: &[PatternInstance]) -> Result<(), BrepError> {
    let mut cells = std::collections::BTreeSet::new();
    for instance in instances {
        if instance.cell == [0, 0] || !cells.insert(instance.cell) || instance.offset.iter().any(|d| !d.is_finite()) {
            return Err(BrepError::Invalid("sheet pattern adjustments need unique non-source cells and finite offsets".into()));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorkAxis {
    pub origin: Vec3,
    pub direction: Vec3,
}

impl WorkAxis {
    pub fn from_face(body: &Body, face: &str) -> Result<Self, BrepError> {
        let (index, _) = sketch::find_face(body, face)?;
        let mcadr_brep::Surface::Cylinder(cylinder) = body.faces()[index].surface else {
            return Err(BrepError::Unsupported("an axis requires a cylindrical face".into()));
        };
        Ok(Self { origin: cylinder.origin, direction: cylinder.axis })
    }

    pub fn from_edge(body: &Body, edge: &mcadr_brep::Edge) -> Option<Self> {
        if edge.curve.is_some() {
            return None;
        }
        let half = &body.half_edges()[edge.half as usize];
        let origin = body.vertices()[half.origin as usize].point;
        let end = body.vertices()[body.half_edges()[half.twin as usize].origin as usize].point;
        let delta = end - origin;
        (delta.dot(delta) > 0.0).then(|| Self { origin, direction: delta * (1.0 / delta.dot(delta).sqrt()) })
    }
}

/// What a feature produces.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// A drawing sheet node (D378, D379). Boxed to keep `Value` compact.
    DrawingSheet(Box<DrawingSheetValue>),
    FeatureGroup,
    EdgeGroup(Vec<TopoId>),
    Body(Body),
    PathFlange(Box<PathFlange>),
    /// Boxed: a placed sketch is much larger than the rest.
    Sketch(Box<Placed>),
    /// Boxed, as a sketch: a blank is larger than a body.
    Flat(Box<Flat>),
    /// Sheet metal with ribs (D250). Boxed, as it holds two bodies.
    Formed(Box<rib::Formed>),
    /// A work plane: its origin, X axis and normal, as a sketch plane.
    Plane(SketchPlane),
    Axis(WorkAxis),
}

impl Value {
    /// Content hash: equal values hash equal (a body's Merkle hash, a sketch's placed geometry).
    pub fn hash(&self) -> [u8; 32] {
        match self {
            Self::DrawingSheet(s) => s.hash,
            Self::FeatureGroup => *blake3::hash(b"feature_group").as_bytes(),
            Self::EdgeGroup(edges) => {
                let mut h = blake3::Hasher::new();
                h.update(b"edge_group");
                for id in edges {
                    h.update(&id.0.to_le_bytes());
                }
                *h.finalize().as_bytes()
            }
            Self::Body(b) => b.hash(),
            Self::PathFlange(f) => f.body.hash(),
            Self::Formed(f) => f.body.hash(),
            Self::Sketch(s) => s.hash,
            Self::Flat(f) => f.hash,
            Self::Axis(a) => {
                let mut h = blake3::Hasher::new();
                h.update(b"axis");
                for x in [a.origin, a.direction].iter().flat_map(|v| v.to_array()) {
                    h.update(&x.to_bits().to_le_bytes());
                }
                *h.finalize().as_bytes()
            }
            Self::Plane(p) => {
                let mut h = blake3::Hasher::new();
                for x in [p.origin, p.x_axis, p.normal].iter().flat_map(|v| v.to_array()) {
                    h.update(&x.to_bits().to_le_bytes());
                }
                *h.finalize().as_bytes()
            }
        }
    }

    pub fn body(&self) -> Option<&Body> {
        match self {
            Self::Body(b) => Some(b),
            Self::PathFlange(f) => Some(&f.body),
            Self::Formed(f) => Some(&f.body),
            _ => None,
        }
    }

    /// The body sheet metal is laid flat from, before local forming (D250, D290).
    pub fn blank(&self) -> Option<&Body> {
        match self {
            Self::Formed(f) => Some(&f.blank),
            _ => self.body(),
        }
    }

    /// Lay out either side of a sheet, using the path flange's neutral trace when present.
    pub fn unfold_sheet(&self, back: bool, k: f64) -> Result<Flat, BrepError> {
        match self {
            Self::PathFlange(f) => f.unfold(None, back, k),
            _ => unfold_side(self.blank().ok_or_else(|| BrepError::Sketch("unfold takes a sheet".into()))?, back, k),
        }
    }

    pub fn has_stamp(&self) -> bool {
        // Two-sketch stamps have no rib imprints to replay on an edited blank.
        matches!(self, Self::Formed(f) if f.imprints.is_empty())
    }

    /// Add the stamp's open cuts on the sheet blank.
    pub fn with_stamp_cuts(&self, flat: Flat) -> Result<Flat, BrepError> {
        match self {
            Self::Formed(f) if !f.stamp_cuts.is_empty() => flat.with_stamp_cuts(&f.stamp_cuts),
            _ => Ok(flat),
        }
    }

    pub fn sketch(&self) -> Option<&Placed> {
        match self {
            Self::Sketch(s) => Some(s),
            _ => None,
        }
    }

    pub fn flat(&self) -> Option<&Flat> {
        match self {
            Self::Flat(f) => Some(f),
            _ => None,
        }
    }

    pub fn plane(&self) -> Option<&SketchPlane> {
        match self {
            Self::Plane(p) => Some(p),
            _ => None,
        }
    }
}

fn full_turn() -> Num {
    Num::Value(360.0)
}

fn z_axis() -> Vec3 {
    Vec3::new(0.0, 0.0, 1.0)
}

impl Op {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::DrawingSheet { .. } => "drawing_sheet",
            Self::FeatureGroup { .. } => "feature_group",
            Self::Mirror { .. } => "mirror",
            Self::MirrorCuts { .. } => "mirror_cuts",
            Self::MirrorFlange { .. } => "mirror_flange",
            Self::PatternCuts { .. } => "pattern_cuts",
            Self::Prism { .. } => "prism",
            Self::EdgeFinish { .. } => "edge_finish",
            Self::Transform { .. } => "transform",
            Self::Boolean { .. } => "boolean",
            Self::PatternGrid { .. } => "pattern_grid",
            Self::Terrain { .. } => "terrain",
            Self::Sketch { .. } => "sketch",
            Self::Extrude { .. } => "extrude",
            Self::Revolve { .. } => "revolve",
            Self::Rolled { .. } => "rolled",
            Self::Trim { .. } => "trim",
            Self::Saddle { .. } => "saddle",
            Self::BranchHole { .. } => "branch_hole",
            Self::Unfold { .. } => "unfold",
            Self::Rib { .. } => "rib",
            Self::Component { .. } => "component",
            Self::Sheet { .. } => "sheet",
            Self::Loft { .. } => "loft",
            Self::Plate { .. } => "plate",
            Self::Flange { .. } => "flange",
            Self::Bend { .. } => "bend",
            Self::Plane { .. } => "plane",
            Self::Axis { .. } => "axis",
        }
    }

    /// Whether it makes a turned copy of a part (D247), which only sketches and work planes take.
    pub fn is_turned_copy(&self) -> bool {
        matches!(self, Self::Mirror { turn: Some(_), .. })
    }

    /// Whether it may take a turned copy as an input.
    pub fn takes_turned_copy(&self) -> bool {
        matches!(self, Self::Sketch { .. } | Self::Plane { .. } | Self::Axis { .. })
    }

    /// Allowed numbers of inputs.
    pub fn arity(&self) -> RangeInclusive<usize> {
        match self {
            Self::DrawingSheet { .. } => 0..=2,
            Self::Prism { .. } | Self::Terrain { .. } => 0..=0,
            Self::Sketch { .. } => 0..=usize::MAX,
            Self::FeatureGroup { edges } if !edges.is_empty() => 1..=1,
            Self::FeatureGroup { .. } => 1..=usize::MAX,
            Self::Plane { .. } => 0..=3,
            Self::Extrude { .. } => 1..=3,
            Self::Mirror { .. } => 1..=2,
            Self::MirrorCuts { external_plane, .. } => (2 + usize::from(*external_plane))..=usize::MAX,
            Self::MirrorFlange { external_plane, .. } => (2 + usize::from(*external_plane))..=usize::MAX,
            Self::PatternCuts { circular, .. } => (2 + usize::from(circular.is_some()))..=usize::MAX,
            Self::Transform { .. }
            | Self::Axis { .. }
            | Self::EdgeFinish { .. }
            | Self::PatternGrid { .. }
            | Self::Unfold { .. }
            | Self::Sheet { .. }
            | Self::Plate { .. }
            | Self::Revolve { .. }
            | Self::Rolled { .. } => 1..=1,
            Self::Loft { .. } | Self::Bend { .. } => 2..=2,
            Self::Flange { path: true, .. } => 2..=3,
            Self::Flange { .. } => 1..=4,
            Self::Boolean { .. } => 2..=usize::MAX,
            Self::Trim { .. } | Self::Saddle { .. } | Self::BranchHole { .. } | Self::Rib { .. } | Self::Component { .. } => 2..=2,
        }
    }

    /// Whether the operation works on sheet metal without its ribs (D250): the blank is laid
    /// from it, and a flange or a cut changes it, the ribs laid again after.
    fn reads_blank(&self) -> bool {
        matches!(
            self,
            Self::Flange { .. }
                | Self::Bend { .. }
                | Self::Extrude { .. }
                | Self::Trim { .. }
                | Self::Saddle { .. }
                | Self::BranchHole { .. }
                | Self::Unfold { .. }
        )
    }

    /// The operation with every number evaluated, parameter values coming from `lookup` (D57).
    /// An error names the field and says what is wrong with its expression.
    pub fn resolve(&self, lookup: &impl Fn(&str) -> Result<f64, ExprError>) -> Result<Cow<'_, Op>, String> {
        let r = |n: &Num, field: &str| n.resolve(lookup).map(Num::Value).map_err(|e| format!("`{field}`: {e}"));
        let r3 = |v: &[Num; 3], field: &str| -> Result<[Num; 3], String> { Ok([r(&v[0], field)?, r(&v[1], field)?, r(&v[2], field)?]) };
        Ok(Cow::Owned(match self {
            Self::Mirror { .. } | Self::MirrorCuts { .. } | Self::MirrorFlange { .. } => self.clone(),
            Self::PatternCuts { count_x, count_y, step_x, step_y, grow_x, grow_y, circular, instances, profiles } => Self::PatternCuts {
                count_x: r(count_x, "count_x")?,
                count_y: r(count_y, "count_y")?,
                step_x: r(step_x, "step_x")?,
                step_y: r(step_y, "step_y")?,
                grow_x: grow_x.as_ref().map(|v| r(v, "grow_x")).transpose()?,
                grow_y: grow_y.as_ref().map(|v| r(v, "grow_y")).transpose()?,
                circular: circular
                    .as_ref()
                    .map(|spec| {
                        Ok::<_, String>(CircularPattern {
                            count: r(&spec.count, "count")?,
                            angle: r(&spec.angle, "angle")?,
                            edge: spec.edge.clone(),
                            face: spec.face.clone(),
                        })
                    })
                    .transpose()?,
                instances: instances.clone(),
                profiles: profiles.clone(),
            },
            Self::Prism { polygon, z0, z1 } => Self::Prism { polygon: polygon.clone(), z0: r(z0, "z0")?, z1: r(z1, "z1")? },
            Self::Transform { translate, axis, angle_deg } => {
                Self::Transform { translate: r3(translate, "translate")?, axis: *axis, angle_deg: r(angle_deg, "angle_deg")? }
            }
            Self::PatternGrid { count, step } => {
                Self::PatternGrid { count: [r(&count[0], "count")?, r(&count[1], "count")?], step: [r3(&step[0], "step")?, r3(&step[1], "step")?] }
            }
            Self::Sketch { sketch, plane, face, k_factor, flat, project } => Self::Sketch {
                sketch: sketch.resolve(lookup)?,
                plane: *plane,
                face: face.clone(),
                k_factor: k_factor.as_ref().map(|k| r(k, "k_factor")).transpose()?,
                flat: *flat,
                project: project.clone(),
            },
            Self::Extrude { z0, z1, symmetric, mode, through, wall, profiles, blank_only, kerf } => Self::Extrude {
                z0: r(z0, "z0")?,
                z1: z1.as_ref().map(|z| r(z, "z1")).transpose()?,
                symmetric: *symmetric,
                mode: *mode,
                through: *through,
                wall: *wall,
                profiles: profiles.clone(),
                blank_only: *blank_only,
                kerf: kerf.as_ref().map(|n| r(n, "kerf")).transpose()?,
            },
            Self::Plane { base, face, points, line, offset } => {
                Self::Plane { base: *base, face: face.clone(), points: points.clone(), line: line.clone(), offset: r(offset, "offset")? }
            }
            Self::Unfold { face, k_factor } => Self::Unfold { face: face.clone(), k_factor: r(k_factor, "k_factor")? },
            Self::Rib { tool, flip, diameter, depth, shoulder, min_length } => {
                let opt = |n: &Option<Num>, field: &str| n.as_ref().map(|n| r(n, field)).transpose();
                Self::Rib {
                    tool: tool.clone(),
                    flip: *flip,
                    diameter: opt(diameter, "diameter")?,
                    depth: opt(depth, "depth")?,
                    shoulder: opt(shoulder, "shoulder")?,
                    min_length: opt(min_length, "min_length")?,
                }
            }
            Self::Trim { flip, k_factor } => Self::Trim { flip: *flip, k_factor: k_factor.as_ref().map(|k| r(k, "k_factor")).transpose()? },
            Self::Saddle { k_factor } => Self::Saddle { k_factor: k_factor.as_ref().map(|k| r(k, "k_factor")).transpose()? },
            Self::BranchHole { k_factor } => Self::BranchHole { k_factor: k_factor.as_ref().map(|k| r(k, "k_factor")).transpose()? },
            Self::Revolve { axis, angle, profiles } => Self::Revolve { axis: axis.clone(), angle: r(angle, "angle")?, profiles: profiles.clone() },
            Self::Rolled { axis, path, side, angle, gap, thickness, k_factor } => Self::Rolled {
                axis: axis.clone(),
                path: path.clone(),
                side: *side,
                angle: r(angle, "angle")?,
                gap: gap.as_ref().map(|g| r(g, "gap")).transpose()?,
                thickness: thickness.as_ref().map(|n| r(n, "thickness")).transpose()?,
                k_factor: k_factor.as_ref().map(|n| r(n, "k_factor")).transpose()?,
            },
            Self::Plate { thickness, flip, symmetric, profiles } => Self::Plate {
                thickness: thickness.as_ref().map(|n| r(n, "thickness")).transpose()?,
                flip: *flip,
                symmetric: *symmetric,
                profiles: profiles.clone(),
            },
            Self::EdgeFinish { edge, edges, faces, face, exclude_edges, size, mode, second, angle_deg, base_faces } => Self::EdgeFinish {
                edge: edge.clone(),
                edges: edges.clone(),
                faces: faces.clone(),
                face: face.clone(),
                exclude_edges: exclude_edges.clone(),
                second: second.as_ref().map(|v| r(v, "second")).transpose()?,
                angle_deg: angle_deg.as_ref().map(|v| r(v, "angle_deg")).transpose()?,
                base_faces: base_faces.clone(),
                size: r(size, "size")?,
                mode: *mode,
            },
            Self::Sheet { thickness, radius, side, z0, z1, path, start } => Self::Sheet {
                thickness: thickness.as_ref().map(|n| r(n, "thickness")).transpose()?,
                radius: radius.as_ref().map(|n| r(n, "radius")).transpose()?,
                side: *side,
                z0: r(z0, "z0")?,
                z1: r(z1, "z1")?,
                path: path.clone(),
                start: start.clone(),
            },
            Self::Loft { thickness, radius, k_factor, side, tolerance, gap } => Self::Loft {
                thickness: thickness.as_ref().map(|n| r(n, "thickness")).transpose()?,
                radius: radius.as_ref().map(|n| r(n, "radius")).transpose()?,
                k_factor: k_factor.as_ref().map(|n| r(n, "k_factor")).transpose()?,
                side: *side,
                tolerance: r(tolerance, "tolerance")?,
                gap: gap.as_ref().map(|g| r(g, "gap")).transpose()?,
            },
            Self::Bend { line, angle, left, flip, radius, thickness, k_factor } => Self::Bend {
                line: line.clone(),
                angle: r(angle, "angle")?,
                left: *left,
                flip: *flip,
                radius: radius.as_ref().map(|n| r(n, "radius")).transpose()?,
                thickness: thickness.as_ref().map(|n| r(n, "thickness")).transpose()?,
                k_factor: k_factor.as_ref().map(|n| r(n, "k_factor")).transpose()?,
            },
            Self::Flange {
                path,
                edges,
                height,
                height_along,
                angle,
                radius,
                flip,
                relief,
                relief_diameter,
                k_factor,
                corner,
                corner_gap,
                level_walls,
                extent,
                bend_relief,
                bend_relief_width,
                bend_relief_depth,
                bend_position,
                to,
                to_face,
            } => Self::Flange {
                path: *path,
                edges: edges.clone(),
                height: height.as_ref().map(|n| r(n, "height")).transpose()?,
                height_along: *height_along,
                angle: r(angle, "angle")?,
                radius: radius.as_ref().map(|n| r(n, "radius")).transpose()?,
                flip: *flip,
                relief: *relief,
                relief_diameter: relief_diameter.as_ref().map(|n| r(n, "relief_diameter")).transpose()?,
                k_factor: k_factor.as_ref().map(|n| r(n, "k_factor")).transpose()?,
                corner: *corner,
                corner_gap: corner_gap.as_ref().map(|n| r(n, "corner_gap")).transpose()?,
                level_walls: *level_walls,
                extent: extent.map(|n, field| r(n, field))?,
                bend_relief: *bend_relief,
                bend_relief_width: bend_relief_width.as_ref().map(|n| r(n, "bend_relief_width")).transpose()?,
                bend_relief_depth: bend_relief_depth.as_ref().map(|n| r(n, "bend_relief_depth")).transpose()?,
                bend_position: *bend_position,
                to: to.map(|p| Ok::<_, String>(PlaneTo { plane: p.plane.clone(), gap: r(&p.gap, "to: gap")? }))?,
                to_face: to_face
                    .as_ref()
                    .map(|f| Ok::<_, String>(FaceTo { face: f.face.clone(), from: f.from.clone(), gap: r(&f.gap, "to_face: gap")? }))
                    .transpose()?,
            },
            // The definition keeps its own numbers: they resolve inside the tool, against its
            // parameters (D260). What the occurrence gives them, and where it is placed, are the
            // model's numbers, as everywhere else.
            Self::Component { part, library, group, params, placements, thickness, radius, k_factor } => Self::Component {
                part: part.clone(),
                library: library.clone(),
                group: group.clone(),
                params: params.iter().map(|(name, n)| Ok((name.clone(), r(n, name)?))).collect::<Result<_, String>>()?,
                placements: placements.iter().map(|p| p.resolved(lookup)).collect::<Result<_, String>>()?,
                thickness: thickness.as_ref().map(|n| r(n, "thickness")).transpose()?,
                radius: radius.as_ref().map(|n| r(n, "radius")).transpose()?,
                k_factor: k_factor.as_ref().map(|n| r(n, "k_factor")).transpose()?,
            },
            Self::Boolean { .. } | Self::Terrain { .. } | Self::Axis { .. } | Self::FeatureGroup { .. } | Self::DrawingSheet { .. } => {
                return Ok(Cow::Borrowed(self));
            }
        }))
    }

    /// Feeds the kind and parameters of a resolved operation into a cache key. `f64` values go
    /// in by their bits.
    pub fn hash_params(&self, h: &mut blake3::Hasher) {
        h.update(self.kind().as_bytes());
        let mut num = |x: f64| {
            h.update(&x.to_bits().to_le_bytes());
        };
        let value = |n: &Num| n.value().unwrap_or(f64::NAN);
        match self {
            Self::DrawingSheet { standard, format, orientation, title_block, gap_mm, properties } => {
                h.update(standard.as_bytes());
                h.update(&[0]);
                h.update(format.as_bytes());
                h.update(&[0]);
                h.update(&[match orientation {
                    None => 0,
                    Some(DrawingOrientation::Portrait) => 1,
                    Some(DrawingOrientation::Landscape) => 2,
                }]);
                if let Some(tb) = title_block {
                    h.update(&[1]);
                    h.update(tb.as_bytes());
                } else {
                    h.update(&[0]);
                }
                if let Some(gap) = gap_mm {
                    h.update(&[1]);
                    h.update(&gap.to_bits().to_le_bytes());
                } else {
                    h.update(&[0]);
                }
                h.update(&(properties.len() as u64).to_le_bytes());
                for (k, v) in properties {
                    h.update(&(k.len() as u64).to_le_bytes());
                    h.update(k.as_bytes());
                    h.update(&(v.len() as u64).to_le_bytes());
                    h.update(v.as_bytes());
                }
            }
            Self::FeatureGroup { edges } => {
                if !edges.is_empty() {
                    h.update(format!("{edges:?}").as_bytes());
                }
            }
            Self::Prism { polygon, z0, z1 } => {
                [polygon.len() as f64, value(z0), value(z1)].into_iter().for_each(&mut num);
                polygon.iter().flat_map(|p| [p.x, p.y]).for_each(num);
            }
            Self::Transform { translate, axis, angle_deg } => {
                translate.iter().map(value).chain(axis.to_array()).chain([value(angle_deg)]).for_each(num);
            }
            Self::Boolean { kind, through } => {
                through.iter().flat_map(|d| d.to_array()).for_each(num);
                h.update(kind.name().as_bytes());
            }
            Self::PatternGrid { count, step } => {
                count.iter().chain(step.iter().flatten()).map(value).for_each(num);
            }
            Self::Terrain { origin, step, count, heights, base } => {
                // The same bytes as feeding the numbers one by one, in one call: a million heights.
                let values = [origin.x, origin.y, step[0], step[1], f64::from(count[0]), f64::from(count[1]), *base, heights.len() as f64];
                let bytes: Vec<u8> = values.iter().chain(heights).flat_map(|x| x.to_bits().to_le_bytes()).collect();
                h.update(&bytes);
            }
            // `Debug` spells every field and every `f64` exactly (shortest round-trip form), the
            // same on every platform: a faithful key without a second description of the sketch.
            Self::Sketch { .. } => {
                h.update(format!("{self:?}").as_bytes());
            }
            // `Debug` spells every field exactly, as for a sketch.
            Self::Extrude { .. } | Self::Plane { .. } => {
                h.update(format!("{self:?}").as_bytes());
            }
            Self::Unfold { face, k_factor } => {
                num(value(k_factor));
                h.update(face.as_bytes());
            }
            Self::Component { part, .. } => {
                h.update(format!("{self:?}").as_bytes());
                // Sketch geometry's Debug leaves metadata out. Forming reads just the roles
                // on its boundary; other properties and legacy punches need no such key.
                if let Some(forming) = &part.forming
                    && let Some(Self::Sketch { sketch, .. }) = part.features.iter().find(|f| f.name == forming.boundary).map(|f| &f.op)
                {
                    for (name, props) in &sketch.metadata {
                        if let Some(role) = props.get(component::STAMP_ROLE) {
                            h.update(format!("{name:?}{role:?}").as_bytes());
                        }
                    }
                }
            }
            // `Debug` spells every field exactly, as for a sketch.
            Self::Mirror { .. }
            | Self::MirrorCuts { .. }
            | Self::MirrorFlange { .. }
            | Self::PatternCuts { .. }
            | Self::EdgeFinish { .. }
            | Self::Sheet { .. }
            | Self::Loft { .. }
            | Self::Plate { .. }
            | Self::Flange { .. }
            | Self::Bend { .. }
            | Self::Revolve { .. }
            | Self::Rolled { .. }
            | Self::Trim { .. }
            | Self::Saddle { .. }
            | Self::BranchHole { .. }
            | Self::Axis { .. }
            | Self::Rib { .. } => {
                h.update(format!("{self:?}").as_bytes());
            }
        }
    }

    /// Keeps each sketch's `metadata` about its own primitives: an element's map goes
    /// once the element does, and maps of no properties go; an empty property name is an error. A
    /// component's part holds sketches too, so they are checked as well.
    pub fn normalize_metadata(&mut self) -> Result<(), String> {
        match self {
            Self::Sketch { sketch, .. } => sketch.normalize_metadata(),
            Self::Component { part, .. } => {
                for feature in &mut part.features {
                    feature.op.normalize_metadata().map_err(|e| format!("feature `{}`: {e}", feature.name))?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn sheet_pattern_sources<'a>(
        feature: TopoId,
        values: &[&'a Value],
        profiles: &[(TopoId, PatternSource)],
    ) -> Result<(&'a Body, Vec<bent::PatternProfile<'a>>), BrepError> {
        let target = values.first().and_then(|value| value.body()).ok_or_else(|| BrepError::Sketch("a pattern of cuts takes a sheet".into()))?;
        let sources = profiles
            .iter()
            .enumerate()
            .map(|(i, (id, source))| {
                let sketch = values
                    .get(2 + 2 * i)
                    .and_then(|v| v.sketch())
                    .ok_or_else(|| BrepError::Invalid("a sheet pattern needs a sketch for every source".into()))?;
                let id = TopoId::derive("cut_grid.source").id(feature).id(*id).finish();
                let (rings, grow) = match source {
                    PatternSource::Extrude { profiles, grow } => {
                        if !self::sketch::open_chains(sketch)?.is_empty() {
                            return Err(BrepError::Unsupported("a sheet pattern source must use closed profiles".into()));
                        }
                        let selected = chosen(id, sketch, profiles)?;
                        let rings = self::sketch::profile_loops(id, &selected)?.into_iter().map(|found| found.ring).collect();
                        (rings, *grow)
                    }
                    PatternSource::Mirror { before } => {
                        let body_at = |ix| {
                            values
                                .get(ix)
                                .and_then(|v: &&Value| v.body())
                                .ok_or_else(|| BrepError::Invalid("a mirrored pattern source needs its before and after bodies".into()))
                        };
                        let mut rings = mirror_cuts::added_holes(target, body_at(*before)?, body_at(1 + 2 * i)?, sketch)?;
                        let derive = |tag, topo| TopoId::derive(tag).id(id).id(topo).finish();
                        for ring in &mut rings {
                            ring.vertices.iter_mut().for_each(|v| *v = [derive("grid.entry", v[0]), derive("grid.exit", v[0])]);
                            ring.sides.iter_mut().for_each(|v| *v = derive("grid.wall", *v));
                        }
                        (rings, false)
                    }
                };
                Ok(bent::PatternProfile { sketch, rings, grow })
            })
            .collect::<Result<Vec<_>, BrepError>>()?;
        Ok((target, sources))
    }

    /// Folded display contours for each copy of a resolved rectangular sheet pattern.
    pub fn sheet_pattern_contours(&self, feature: TopoId, values: &[&Value]) -> Result<Vec<PatternContour>, BrepError> {
        let Self::PatternCuts { count_x, count_y, step_x, step_y, grow_x, grow_y, circular: None, instances, profiles } = self else {
            return Ok(Vec::new());
        };
        let (target, sources) = Self::sheet_pattern_sources(feature, values, profiles)?;
        bent::pattern_contours(
            feature,
            target,
            &sources,
            (
                [count(count_x)?, count(count_y)?],
                Vec2::new(num(step_x)?, num(step_y)?),
                Vec2::new(optional_num(grow_x)?, optional_num(grow_y)?),
                instances,
            ),
        )
    }

    /// Evaluates the operation for the feature with ID `feature`. In debug builds the result is
    /// validated here, once for every operation.
    pub fn eval(&self, feature: TopoId, values: &[&Value]) -> Result<Value, BrepError> {
        self.eval_named(feature, values, &[])
    }

    /// [`Op::eval`] with the inputs' names, which a sketch's projections take their geometry
    /// from by (`from`, D214).
    pub fn eval_named(&self, feature: TopoId, values: &[&Value], names: &[&str]) -> Result<Value, BrepError> {
        if !self.arity().contains(&values.len()) {
            return Err(BrepError::Invalid(format!("{} takes {} input(s), got {}", self.kind(), describe_arity(self.arity()), values.len())));
        }
        if let Self::DrawingSheet { standard, format, orientation, title_block, gap_mm, properties } = self {
            if standard.trim().is_empty() {
                return Err(BrepError::Invalid("drawing sheet `standard` must not be empty".into()));
            }
            if format.trim().is_empty() {
                return Err(BrepError::Invalid("drawing sheet `format` must not be empty".into()));
            }
            if let Some(gap) = gap_mm
                && (!gap.is_finite() || *gap < 0.0)
            {
                return Err(BrepError::Invalid("drawing sheet `gap_mm` must be non-negative".into()));
            }
            let source = match values {
                [Value::DrawingSheet(_), source] | [source] if !matches!(source, Value::DrawingSheet(_)) => Some(source),
                [] | [Value::DrawingSheet(_)] => None,
                _ => {
                    return Err(BrepError::Invalid("a drawing sheet takes an optional previous sheet followed by an optional body or unfold".into()));
                }
            };
            if source.is_some_and(|value| !matches!(value, Value::Flat(_)) && value.body().is_none()) {
                return Err(BrepError::Invalid("the drawing source must be a body or unfold".into()));
            }
            let mut h = blake3::Hasher::new();
            h.update(b"drawing_sheet_value");
            self.hash_params(&mut h);
            for input in values {
                h.update(&input.hash());
            }
            return Ok(Value::DrawingSheet(Box::new(DrawingSheetValue {
                standard: standard.clone(),
                format: format.clone(),
                orientation: *orientation,
                title_block: title_block.clone(),
                gap_mm: *gap_mm,
                properties: properties.clone(),
                hash: *h.finalize().as_bytes(),
            })));
        }
        if let Self::FeatureGroup { edges } = self {
            if !edges.is_empty() {
                let [input] = values else {
                    return Err(BrepError::Invalid("an edge group needs one input body".into()));
                };
                let body = input.body().ok_or_else(|| BrepError::Invalid("an edge group needs a body".into()))?;
                let mut ids = Vec::with_capacity(edges.len());
                for edge in edges {
                    let id = TopoId::parse(edge).ok_or_else(|| BrepError::Invalid(format!("invalid edge ID `{edge}`")))?;
                    if body.edges().binary_search_by_key(&id, |e| e.id).is_err() {
                        return Err(BrepError::LostReference(format!("edge `{edge}` is missing from the group's body")));
                    }
                    ids.push(id);
                }
                ids.sort_unstable();
                if ids.windows(2).any(|pair| pair[0] == pair[1]) {
                    return Err(BrepError::Invalid("an edge appears twice in its group".into()));
                }
                return Ok(Value::EdgeGroup(ids));
            }
            return Ok(Value::FeatureGroup);
        }
        if let Self::Axis { support } = self {
            let axis = match support {
                AxisSupport::Face(face) => {
                    let body = values[0].body().ok_or_else(|| BrepError::Invalid("an axis from a face requires a body".into()))?;
                    WorkAxis::from_face(body, face)?
                }
                AxisSupport::Point(point) => {
                    let placed = input_sketch(values, 0, "an axis's point")?;
                    if placed.developed.is_some() {
                        return Err(BrepError::Unsupported("an axis from a point requires a planar sketch".into()));
                    }
                    WorkAxis { origin: sketch_point(placed, point, 0)?, direction: placed.frame[3] }
                }
            };
            return Ok(Value::Axis(axis));
        }
        if let Self::Flange {
            path: true,
            edges,
            height,
            height_along,
            angle,
            radius,
            flip,
            relief,
            corner,
            level_walls,
            extent,
            bend_relief,
            bend_position,
            to,
            to_face,
            ..
        } = self
        {
            if !edges.is_empty()
                || *height_along
                || num(angle)? != 90.0
                || !relief.is_square()
                || !corner.is_open()
                || *level_walls
                || !extent.is_edge()
                || !bend_relief.is_none()
                || !bend_position.is_outside()
                || !to.is_empty()
                || to_face.is_some()
            {
                return Err(BrepError::Unsupported("a path flange takes a group and a height or a profile sketch".into()));
            }
            let Value::Body(body) = values[0] else {
                return Err(BrepError::Unsupported("a path flange needs a sheet body".into()));
            };
            let Value::EdgeGroup(ids) = values[1] else {
                return Err(BrepError::Invalid("a path flange needs an edge group".into()));
            };
            let Some(radius) = radius else {
                return Err(BrepError::Invalid(NO_SHEET_RULE.into()));
            };
            let profile = values.get(2).map(|_| input_sketch(values, 2, "a path flange profile")).transpose()?;
            let height = match height {
                Some(height) => num(height)?,
                None if profile.is_some() => 0.0,
                None => return Err(BrepError::Invalid("a path flange needs a height or a profile sketch".into())),
            };
            let flange = flange::flanges_on_path(feature, body, ids, profile, height, num(radius)?, *flip)?;
            validated(&flange.body)?;
            return Ok(Value::PathFlange(Box::new(flange)));
        }
        if let Some(Value::PathFlange(target)) = values.first()
            && let Self::Extrude { wall: true, .. } = self
        {
            let Self::Extrude { mode: Mode::Cut, through: true, z0, z1: None, symmetric: false, profiles, blank_only: false, kerf, .. } = self else {
                return Err(BrepError::Unsupported("a path flange supports closed cuts through its planar panel".into()));
            };
            let [_, input] = values else {
                return Err(BrepError::Sketch("a path flange cut needs its body and sketch".into()));
            };
            if num(z0)? != 0.0 {
                return Err(BrepError::Sketch("a through cut has no z0 offset".into()));
            }
            let sketch = input.sketch().ok_or_else(|| BrepError::Sketch("a path flange cut takes a sketch".into()))?;
            let chains = sketch::open_chains(sketch)?;
            let flange = if chains.is_empty() {
                target.cut_panel(feature, &*chosen(feature, sketch, profiles)?)?
            } else {
                let width = line_width(kerf.as_ref().map(num).transpose()?)?;
                let closed = closed_profiles(feature, sketch, profiles)?;
                target.cut_lines(feature, sketch, closed.as_deref(), &chains, width)?
            };
            validated(&flange.body)?;
            return Ok(Value::PathFlange(Box::new(flange)));
        }
        if values.iter().any(|v| v.has_stamp()) {
            match self {
                Self::Unfold { face, k_factor } => {
                    let body = values[0].blank().ok_or_else(|| BrepError::Sketch("unfold takes a sheet".into()))?;
                    let flat = values[0].with_stamp_cuts(unfold(body, face, num(k_factor)?)?)?;
                    return Ok(Value::Flat(Box::new(flat)));
                }
                Self::Plane { .. } | Self::Sketch { .. } | Self::Flange { .. } | Self::MirrorFlange { .. } => {}
                Self::Extrude { mode: Mode::Cut, through: true, wall: true, blank_only: false, z0, z1: None, symmetric: false, profiles, kerf }
                    if values.len() == 2 && num(z0)? == 0.0 =>
                {
                    if let Value::Formed(sheet) = values[0]
                        && sheet.imprints.is_empty()
                    {
                        let s = values[1].sketch().ok_or_else(|| BrepError::Sketch("a stamped sheet cut takes a sketch".into()))?;
                        return component::cut_stamped_sheet(feature, sheet, s, profiles, kerf.as_ref().map(num).transpose()?);
                    }
                    return Err(BrepError::Unsupported("a stamped sheet cut takes the stamped sheet as its first input".into()));
                }
                Self::Component { part, .. } if part.forming.is_some() => {}
                _ => {
                    return Err(BrepError::Unsupported(format!(
                        "{}: applying this operation to a sheet with a formed stamp comes later",
                        self.kind()
                    )));
                }
            }
        }
        if let (Some(Value::Formed(f)), true) = (values.first(), self.reads_blank())
            && !f.imprints.is_empty()
        {
            let blank = Value::Body(f.blank.clone());
            let mut plain = values.to_vec();
            plain[0] = &blank;
            return match self.eval_named(feature, &plain, names)? {
                Value::Body(body) => {
                    let mut laid = body.clone();
                    for i in &f.imprints {
                        laid = rib::imprint(&laid, i)?;
                    }
                    validated(&laid)?;
                    Ok(Value::Formed(Box::new(rib::Formed { body: laid, blank: body, imprints: f.imprints.clone(), stamp_cuts: Vec::new() })))
                }
                other => Ok(other),
            };
        }
        // A work plane, and a sketch on one, take no body.
        if let Self::Plane { base, face, points, line, offset } = self {
            let from = match (line, values.first(), face) {
                (Some(_), ..) if base.is_some() || face.is_some() || !points.is_empty() || values.len() != 1 => {
                    return Err(BrepError::Sketch(
                        "a plane through a line stands square to the line's sketch, its one input: it takes no `base`, `face` or `points`".into(),
                    ));
                }
                (Some(l), ..) => square_to_sketch(l, values)?,
                _ if !points.is_empty() => {
                    if base.is_some() || face.is_some() {
                        return Err(BrepError::Sketch("a plane through points takes no `base` or `face`".into()));
                    }
                    through(points, values)?
                }
                (_, None, None) => base.unwrap_or_default().plane(),
                (_, Some(v), None) if base.is_none() => {
                    *v.plane().ok_or_else(|| BrepError::Sketch("a plane takes a work plane as its input, or a body with `face`".into()))?
                }
                (_, Some(v), Some(f)) if base.is_none() => {
                    face_plane(v.body().ok_or_else(|| BrepError::Sketch("a plane on a face takes the body as its input".into()))?, f)?
                }
                _ if values.len() > 1 => return Err(BrepError::Sketch("a plane takes more than one input only through `points`".into())),
                _ => return Err(BrepError::Sketch("a plane is offset from one thing: an origin plane (`base`), a work plane, or a face".into())),
            };
            let n = from.normal * (1.0 / from.normal.dot(from.normal).sqrt());
            return Ok(Value::Plane(SketchPlane { origin: from.origin + n * num(offset)?, ..from }));
        }
        // Every operation but those of sketches takes bodies.
        let sketch =
            |k: usize| values[k].sketch().ok_or_else(|| BrepError::Sketch(format!("{} takes a sketch, input {} is a body", self.kind(), k + 1)));
        let inputs: Vec<&Body> = match self {
            Self::Extrude { .. }
            | Self::Sketch { .. }
            | Self::Sheet { .. }
            | Self::Loft { .. }
            | Self::Plate { .. }
            | Self::Plane { .. }
            | Self::Revolve { .. }
            | Self::Rolled { .. }
            | Self::Mirror { .. }
            | Self::MirrorCuts { .. }
            | Self::MirrorFlange { .. }
            | Self::PatternCuts { .. }
            | Self::Rib { .. }
            | Self::Bend { .. }
            | Self::Trim { .. }
            | Self::Component { .. } => Vec::new(),
            // The sheet; its work planes are read by name.
            Self::Flange { .. } => {
                vec![values[0].body().ok_or_else(|| BrepError::Sketch("flange takes bodies, input 1 is a sketch".into()))?]
            }
            _ => values
                .iter()
                .enumerate()
                .map(|(k, v)| v.body().ok_or_else(|| BrepError::Sketch(format!("{} takes bodies, input {} is a sketch", self.kind(), k + 1))))
                .collect::<Result<_, _>>()?,
        };
        if let Self::MirrorFlange { base, face, external_plane, flange } = self {
            let flange = flange.as_deref().ok_or_else(|| BrepError::Invalid("a flange mirror needs its live source operation".into()))?;
            let end = values.len() - usize::from(*external_plane);
            if end < 3 {
                return Err(BrepError::Invalid("a flange mirror needs the sheet before and after the source flange".into()));
            }
            let plane = if base.is_some() || face.is_some() || *external_plane {
                let body = values[0].body().ok_or_else(|| BrepError::Sketch("a flange mirror takes a sheet".into()))?;
                Some(mirror_plane(body, *base, face.as_deref(), values.get(end).copied())?)
            } else {
                None
            };
            let value = mirror_flange::mirror_flange(feature, &values[..end], flange, plane)?;
            if let Some(body) = value.body() {
                validated(body)?;
            }
            return Ok(value);
        }
        let body = match self {
            Self::Prism { polygon, z0, z1 } => prism(feature, polygon, num(z0)?, num(z1)?)?,
            Self::EdgeFinish { edge, edges, faces, face, exclude_edges, size, mode, second, angle_deg, base_faces } => {
                let targets = edge_finish::edge_finish_targets(inputs[0], edge, edges, face, faces, exclude_edges)?;
                let extra = edge_finish::asymmetric(
                    *mode,
                    second.as_ref().map(num).transpose()?,
                    angle_deg.as_ref().map(num).transpose()?,
                    base_faces,
                    &targets,
                )?;
                edge_finish::finish_set(feature, inputs[0], &targets, num(size)?, *mode, extra.as_ref().map(|(dim, bases)| (*dim, bases)))?
            }
            Self::Transform { translate, axis, angle_deg } => {
                let angle = num(angle_deg)?;
                let rot = if angle == 0.0 {
                    Rigid::IDENTITY
                } else if axis.dot(*axis) > 0.0 {
                    Rigid::rotation(*axis, angle.to_radians())
                } else {
                    return Err(BrepError::Degenerate("rotation about a zero axis".into()));
                };
                inputs[0].transformed(&rot.then(Rigid::translation(vec3(translate)?)))
            }
            Self::Mirror { base, face, turn } => {
                let body = values[0].body().ok_or_else(|| BrepError::Sketch("a mirror takes a body".into()))?;
                let plane = mirror_plane(body, *base, face.as_deref(), values.get(1).copied())?;
                mirror::mirror(body, &plane, *turn)?
            }
            Self::MirrorCuts { base, face, external_plane } => {
                let body = values[0].body().ok_or_else(|| BrepError::Sketch("a mirror of cuts takes a target body".into()))?;
                let end = values.len() - usize::from(*external_plane);
                let sources = &values[1..end];
                let plane = mirror_plane(body, *base, face.as_deref(), values.get(end).copied())?;
                mirror_cuts::mirror_cuts(feature, body, sources, &plane)?
            }
            Self::MirrorFlange { .. } => unreachable!(),
            Self::PatternCuts { count_x, count_y, step_x, step_y, grow_x, grow_y, circular, instances, profiles } => {
                let (target, sources) = Self::sheet_pattern_sources(feature, values, profiles)?;
                let layout = if let Some(spec) = circular {
                    if !instances.is_empty() || grow_x.is_some() || grow_y.is_some() {
                        return Err(BrepError::Invalid("instance adjustments and step growth require a rectangular sheet pattern".into()));
                    }
                    let support =
                        values.get(1 + 2 * profiles.len()).ok_or_else(|| BrepError::Invalid("a circular pattern needs an axis input".into()))?;
                    let axis = resolve_circular_axis(spec, support)?;
                    bent::PatternLayout::Circular { axis, count: count(&spec.count)?, angle: num(&spec.angle)? }
                } else {
                    bent::PatternLayout::Grid(
                        [count(count_x)?, count(count_y)?],
                        Vec2::new(num(step_x)?, num(step_y)?),
                        Vec2::new(optional_num(grow_x)?, optional_num(grow_y)?),
                        instances,
                    )
                };
                bent::pattern_cuts(feature, target, &sources, layout)?
            }
            Self::Boolean { kind, through } => boolean(feature, *kind, *through, &inputs)?,
            Self::PatternGrid { count: n, step } => {
                pattern_grid(feature, inputs[0], [count(&n[0])?, count(&n[1])?], [vec3(&step[0])?, vec3(&step[1])?])?
            }
            Self::Terrain { origin, step, count, heights, base } => {
                terrain(feature, &Grid { origin: *origin, step: *step, count: *count, heights }, *base)?
            }
            Self::Sketch { sketch, plane, face, k_factor, flat, project } => {
                return Ok(Value::Sketch(Box::new(sketch_value(
                    sketch,
                    plane.as_ref(),
                    face.as_deref(),
                    k_factor.as_ref(),
                    *flat,
                    project,
                    values,
                    names,
                )?)));
            }
            Self::Unfold { face, k_factor } => {
                let k = num(k_factor)?;
                let flat = match values[0] {
                    Value::PathFlange(f) => f.unfold(Some(face), false, k)?,
                    _ => unfold(inputs[0], face, k)?,
                };
                return Ok(Value::Flat(Box::new(flat)));
            }
            Self::Extrude { .. } => extrude(feature, values, self)?,
            Self::Rib { flip, diameter, depth, shoulder, min_length, tool } => {
                let (Some(d), Some(h), Some(s)) = (diameter, depth, shoulder) else {
                    return Err(BrepError::Sketch(format!("rib: no tool `{tool}` in the library: add it to the tools, or choose one that is there")));
                };
                let tool =
                    rib::RibTool { radius: 0.5 * num(d)?, depth: num(h)?, shoulder: num(s)?, min_length: min_length.as_ref().map_or(Ok(0.0), num)? };
                let (sheet, s) = (values[0], sketch(1)?);
                let body = sheet.body().ok_or_else(|| BrepError::Sketch("a rib takes the sheet, then a sketch".into()))?;
                let i = rib::imprint_of(feature, s, tool, *flip)?;
                let laid = rib::imprint(body, &i)?;
                validated(&laid)?;
                let (blank, mut imprints) = match sheet {
                    Value::Formed(f) => (f.blank.clone(), f.imprints.clone()),
                    _ => (body.clone(), Vec::new()),
                };
                imprints.push(i);
                return Ok(Value::Formed(Box::new(rib::Formed { body: laid, blank, imprints, stamp_cuts: Vec::new() })));
            }
            Self::Revolve { axis, angle, profiles } => revolve::revolve_sketch(feature, sketch(0)?, axis, num(angle)?, profiles)?,
            Self::Component { part, params, placements, thickness, radius, k_factor, .. } => {
                return if let Some(forming) = &part.forming {
                    let rule = [thickness.as_ref(), radius.as_ref(), k_factor.as_ref()];
                    component::form_from_sketches(feature, part, forming, params, placements, rule, values)
                } else if part.roles.form.is_some() {
                    component::form(feature, part, params, placements, thickness.clone(), radius.clone(), values)
                } else {
                    component::cut(feature, part, params, placements, values)
                };
            }
            Self::Trim { flip, k_factor } => {
                let Some(k) = k_factor else { return Err(BrepError::Invalid(NO_ROLL_RULE.into())) };
                let body = values[0].body().ok_or_else(|| BrepError::Sketch("trim takes a body, then a work plane".into()))?;
                let plane = values[1].plane().ok_or_else(|| BrepError::Sketch("trim takes a body, then a work plane".into()))?;
                trim::trim(feature, body, plane, *flip, num(k)?)?
            }
            Self::Saddle { k_factor } | Self::BranchHole { k_factor } => {
                let Some(k) = k_factor else { return Err(BrepError::Invalid(NO_ROLL_RULE.into())) };
                let k = num(k)?;
                match self {
                    Self::Saddle { .. } => branch::saddle(feature, inputs[0], inputs[1], k)?,
                    _ => branch::hole(feature, inputs[0], inputs[1], k)?,
                }
            }
            Self::Rolled { axis, path, side, angle, gap, thickness, k_factor } => {
                let (Some(thickness), Some(k)) = (thickness, k_factor) else { return Err(BrepError::Invalid(NO_ROLL_RULE.into())) };
                let span = match (num(angle)?, gap) {
                    (a, _) if a > 360.0 => return Err(BrepError::Degenerate(format!("rolled sheet goes round at most 360°, got {a}°"))),
                    (a, _) if a < 360.0 => Span::Part { degrees: a },
                    (_, Some(g)) => Span::Full { gap: num(g)? },
                    (_, None) => {
                        return Err(BrepError::Degenerate(
                            "a whole turn of rolled sheet needs a `gap` at its seam, or it closes and cannot be unrolled".into(),
                        ));
                    }
                };
                let dims = RollDims { thickness: num(thickness)?, k_factor: num(k)?, side: *side, span };
                revolve::rolled(feature, sketch(0)?, axis, path.as_deref(), dims)?
            }
            Self::Plate { thickness, flip, symmetric, profiles } => {
                let Some(t) = thickness else { return Err(BrepError::Invalid(NO_SHEET_RULE.into())) };
                let t = num(t)?;
                if !(t > 0.0 && t.is_finite()) {
                    return Err(BrepError::Degenerate(format!("a face of sheet metal needs a positive thickness, got {t}")));
                }
                let (a, b) = match (symmetric, flip) {
                    (true, _) => (-0.5 * t, 0.5 * t),
                    (false, false) => (0.0, t),
                    (false, true) => (-t, 0.0),
                };
                extrude_sketch(feature, &*chosen(feature, sketch(0)?, profiles)?, a, b)?
            }
            Self::Sheet { thickness, radius, side, z0, z1, path, start } => {
                let (Some(thickness), Some(radius)) = (thickness, radius) else { return Err(BrepError::Invalid(NO_SHEET_RULE.into())) };
                let dims = Sheet { thickness: num(thickness)?, radius: num(radius)?, side: *side };
                sheet(feature, sketch(0)?, path.as_deref(), start.as_deref(), dims, num(z0)?, num(z1)?)?
            }
            Self::Loft { thickness, radius, k_factor, side, tolerance, gap } => {
                let Some(thickness) = thickness else { return Err(BrepError::Invalid(NO_SHEET_THICKNESS.into())) };
                loft::loft(
                    feature,
                    sketch(0)?,
                    sketch(1)?,
                    loft::LoftDims {
                        thickness: num(thickness)?,
                        radius: radius.as_ref().map(num).transpose()?,
                        k_factor: k_factor.as_ref().map(num).transpose()?,
                        side: *side,
                        tolerance: num(tolerance)?,
                        gap: gap.as_ref().map(num).transpose()?,
                    },
                )?
            }
            Self::Bend { line, angle, left, flip, radius, thickness, k_factor } => {
                let (Some(radius), Some(thickness), Some(k_factor)) = (radius, thickness, k_factor) else {
                    return Err(BrepError::Invalid(NO_SHEET_RULE.into()));
                };
                let target = values[0].body().ok_or_else(|| BrepError::Sketch("bend takes a sheet body as its first input".into()))?;
                bend::form(
                    feature,
                    target,
                    sketch(1)?,
                    line,
                    BendDims { left: *left, angle: num(angle)?, radius: num(radius)?, thickness: num(thickness)?, k_factor: num(k_factor)? },
                    *flip,
                )?
            }
            Self::Flange {
                path: false,
                edges,
                height,
                height_along,
                angle,
                radius,
                flip,
                relief,
                relief_diameter,
                k_factor,
                corner,
                corner_gap,
                level_walls,
                extent,
                bend_relief,
                bend_relief_width,
                bend_relief_depth,
                bend_position,
                to,
                to_face,
            } => {
                let Some(radius) = radius else { return Err(BrepError::Invalid(NO_SHEET_RULE.into())) };
                let round = match relief {
                    Relief::Square => None,
                    Relief::Round => {
                        let (Some(d), Some(k)) = (relief_diameter, k_factor) else {
                            return Err(BrepError::Invalid(
                                "a round relief takes its diameter and the K-factor from the part's sheet rule: it has none".into(),
                            ));
                        };
                        Some((num(d)?, num(k)?))
                    }
                };
                let gap = corner_gap.as_ref().map(num).transpose()?;
                let to = to.map(|p| {
                    let plane = names.iter().position(|n| *n == p.plane).and_then(|k| values.get(k)?.plane());
                    let plane =
                        plane.ok_or_else(|| BrepError::Sketch(format!("a flange goes to `{}`, not a work plane among its inputs", p.plane)))?;
                    let gap = num(&p.gap)?;
                    if !(gap >= 0.0 && gap.is_finite()) {
                        return Err(BrepError::Degenerate(format!("a flange's gap to a plane is not zero or above, got {gap}")));
                    }
                    Ok(Limit { at: plane.origin, normal: plane.normal, gap })
                })?;
                // The face a flange reaches (D305): its body an input, as a work plane of `to` is,
                // so that parts meet without knowing of each other.
                let to_face = to_face
                    .as_ref()
                    .map(|f| {
                        let body = names
                            .iter()
                            .position(|n| *n == f.from)
                            .and_then(|k| values.get(k)?.body())
                            .ok_or_else(|| BrepError::Sketch(format!("a flange reaches a face of `{}`, not a body among its inputs", f.from)))?;
                        let plane = face_plane(body, &f.face)?;
                        let gap = num(&f.gap)?;
                        if !(gap >= 0.0 && gap.is_finite()) {
                            return Err(BrepError::Degenerate(format!("a flange's gap to a face is not zero or above, got {gap}")));
                        }
                        Ok(FaceTarget { origin: plane.origin, normal: plane.normal, gap })
                    })
                    .transpose()?;
                let angle = num(angle)?;
                let height = if to_face.is_some() {
                    if *height_along {
                        return Err(BrepError::Sketch("a flange to a face takes no `height_along`: its height is square to the sheet (D205)".into()));
                    }
                    if angle != 90.0 {
                        return Err(BrepError::Sketch("a flange to a face takes no `angle`: the face gives it".into()));
                    }
                    let Some(height) = height else {
                        return Err(BrepError::Sketch("a flange to a face takes its `height`: the face gives only the angle and the gap".into()));
                    };
                    height
                } else {
                    let Some(height) = height else {
                        return Err(BrepError::Sketch("a flange takes a `height`, or a `to_face` to reach".into()));
                    };
                    height
                };
                let dims = FlangeDims {
                    height: num(height)?,
                    along: *height_along,
                    angle,
                    radius: num(radius)?,
                    flip: *flip,
                    round,
                    corner: *corner,
                    gap,
                    width: extent.map(|n, _| num(n))?,
                    flush: *bend_position == BendPosition::Flush,
                    to,
                    level: *level_walls,
                    to_face,
                    recess_angle: None,
                    notch: match (bend_relief, bend_relief_width, bend_relief_depth) {
                        (BendRelief::None, ..) => None,
                        (shape, Some(w), Some(d)) => Some(Notch { round: *shape == BendRelief::Round, width: num(w)?, depth: num(d)? }),
                        _ => {
                            return Err(BrepError::Invalid("a bend relief takes its width and depth from the part's sheet rule: it has none".into()));
                        }
                    },
                };
                if let Value::Formed(sheet) = values[0] {
                    return component::flange_stamped_sheet(feature, sheet, edges, dims);
                }
                let result = flanges(feature, inputs[0], edges, dims)?;
                if let Value::PathFlange(target) = values[0] {
                    validated(&result)?;
                    return Ok(target.with_panel_flanges(feature, edges, dims, result));
                }
                result
            }
            // Made above, before inputs are taken as bodies.
            Self::Plane { .. } | Self::Axis { .. } | Self::FeatureGroup { .. } | Self::DrawingSheet { .. } | Self::Flange { path: true, .. } => {
                return Err(BrepError::Invalid("construction geometry is no body".into()));
            }
        };
        validated(&body)?;
        Ok(Value::Body(body))
    }
}

/// In debug builds, every operation's result is validated.
fn validated(body: &Body) -> Result<(), BrepError> {
    if cfg!(debug_assertions) {
        body.validate()?;
    }
    Ok(())
}

/// A point a work plane goes through (D204): a vertex of an input body by its ID, a point of an
/// input sketch by its name, or, with neither, the model's origin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Spot {
    /// The input it is of, from 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vertex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point: Option<String>,
}

impl Spot {
    /// Where it is, of `values`.
    fn at(&self, values: &[&Value]) -> Result<Vec3, BrepError> {
        let of = |k: usize| {
            values.get(k).copied().ok_or_else(|| BrepError::Sketch(format!("a plane's point is of input {k}, there are {}", values.len())))
        };
        match (self.input, &self.vertex, &self.point) {
            (None, None, None) => Ok(Vec3::ZERO),
            (Some(k), Some(id), None) => {
                let body = of(k)?.body().ok_or_else(|| BrepError::Sketch(format!("a vertex of input {k}, which is no body")))?;
                let id = u128::from_str_radix(id, 16).map(TopoId).map_err(|_| BrepError::Sketch(format!("`{id}` is not a vertex ID")))?;
                let v = body
                    .vertices()
                    .binary_search_by_key(&id, |v| v.id)
                    .map_err(|_| BrepError::LostReference(format!("vertex {id:?} is not in input {k}")))?;
                Ok(body.vertices()[v].point)
            }
            (Some(k), None, Some(name)) => {
                let s = of(k)?.sketch().ok_or_else(|| BrepError::Sketch(format!("a point of input {k}, which is no sketch")))?;
                sketch_point(s, name, k)
            }
            _ => Err(BrepError::Sketch("a plane's point is a `vertex` or a `point` of an `input`, or neither of them: the origin".into())),
        }
    }
}

/// A line of the sketch that is input `input` of a work plane.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LineOf {
    pub input: usize,
    pub line: String,
}

/// Where a component is placed (D260, D261): along a line of an input sketch, or at a point of
/// one. The line is the tool's axis and its length feeds `fit`; the point puts it where it is,
/// its axis unturned.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "placement", rename_all = "snake_case", deny_unknown_fields)]
pub enum Placement {
    Line(LineOf),
    Point(At),
}

impl Placement {
    /// The placement with its numbers evaluated, a point's `at` by `lookup`.
    fn resolved(&self, lookup: &impl Fn(&str) -> Result<f64, ExprError>) -> Result<Self, String> {
        let r = |n: &Num, field: &str| n.resolve(lookup).map(Num::Value).map_err(|e| format!("`{field}`: {e}"));
        Ok(match self {
            Self::Line(l) => Self::Line(l.clone()),
            Self::Point(a) => Self::Point(At {
                input: a.input,
                point: a.point.clone(),
                quarter_turn: a.quarter_turn,
                mirrored: a.mirrored,
                at: a.at.as_ref().map(|[x, y]| Ok::<[Num; 2], String>([r(x, "at")?, r(y, "at")?])).transpose()?,
            }),
        })
    }
}

/// A point of the sketch that is input `input`: by the name of one of its points, or by its
/// coordinates `at` `[x, y]`; exactly one of the two.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct At {
    pub input: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<[Num; 2]>,
    /// Counterclockwise quarter turns in the placement sketch's plane (0 through 3).
    #[serde(default, skip_serializing_if = "is_zero_turn")]
    pub quarter_turn: u8,
    /// Reflect across the local X axis through the insertion point before turning.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mirrored: bool,
}

fn is_zero_turn(turn: &u8) -> bool {
    *turn == 0
}

/// The sketch that is input `k` of `what`, or why it is none.
fn input_sketch<'a>(values: &'a [&Value], k: usize, what: &str) -> Result<&'a sketch::Placed, BrepError> {
    values.get(k).and_then(|v| v.sketch()).ok_or_else(|| BrepError::Sketch(format!("{what} is of input {k}, which is no sketch")))
}

/// The ends of line `name` of sketch `s`, input `k`.
fn line_ends(s: &sketch::Placed, name: &str, k: usize) -> Result<(Vec3, Vec3), BrepError> {
    let line = s.lines.get(name).ok_or_else(|| BrepError::LostReference(format!("no line `{name}` in the sketch of input {k}")))?;
    Ok((sketch_point(s, &line.from, k)?, sketch_point(s, &line.to, k)?))
}

/// Where point `name` of sketch `s`, input `k` of a work plane, lies.
fn sketch_point(s: &Placed, name: &str, k: usize) -> Result<Vec3, BrepError> {
    if s.developed.is_some() {
        return Err(BrepError::Unsupported("a plane through a sketch on a cylinder face".into()));
    }
    let p = s.solved.points.get(name).ok_or_else(|| BrepError::LostReference(format!("no point `{name}` in the sketch of input {k}")))?;
    let [o, x, y, _] = s.frame;
    Ok(o + x * p.x + y * p.y)
}

/// The plane through line `l` of `values`, square to the line's sketch: origin the line's start, X
/// along it.
fn square_to_sketch(l: &LineOf, values: &[&Value]) -> Result<SketchPlane, BrepError> {
    let s = input_sketch(values, l.input, "a plane's line")?;
    let (a, b) = line_ends(s, &l.line, l.input)?;
    let d = b - a;
    let n = d.cross(s.frame[3]);
    Ok(SketchPlane { origin: a, x_axis: d * (1.0 / d.dot(d).sqrt()), normal: n * (1.0 / n.dot(n).sqrt()) })
}

/// The plane through three points of `values` (D204): origin the first, X toward the second,
/// normal `(b − a) × (c − a)`. Points on one line, decided exactly, have no plane.
fn through(points: &[Spot], values: &[&Value]) -> Result<SketchPlane, BrepError> {
    let [a, b, c] = points else { return Err(BrepError::Sketch(format!("a plane goes through three points, got {}", points.len()))) };
    let (a, b, c) = (a.at(values)?, b.at(values)?, c.at(values)?);
    let (u, w) = (b - a, c - a);
    if sketch::parallel(u, w) {
        return Err(BrepError::Degenerate("a plane's three points lie on one line".into()));
    }
    let x = u * (1.0 / u.dot(u).sqrt());
    let n = u.cross(w);
    Ok(SketchPlane { origin: a, x_axis: x, normal: n * (1.0 / n.dot(n).sqrt()) })
}

/// The profiles of feature `op`, a cut of sheet metal (`wall`), that lie closer to a bend than
/// [`NearBend`] allows, its inputs `values`; none for any other feature.
pub fn near_bends(feature: TopoId, values: &[&Value], op: &Op) -> Result<Vec<NearBend>, BrepError> {
    let (Op::Extrude { wall: true, profiles, .. }, [target, sketch, ..]) = (op, values) else { return Ok(Vec::new()) };
    let (Some(t), Some(s)) = (target.body(), sketch.sketch()) else { return Ok(Vec::new()) };
    if profile_curves(feature, s)?.is_empty() {
        return Ok(Vec::new());
    }
    bent::near_bends(feature, t, &*chosen(feature, s, profiles)?)
}

/// Sheet `target` cut by what `s` draws, if it has open lines (D235): each a cut `kerf` wide, with
/// the closed profiles `profiles` choose. None with no open line: an ordinary cut.
fn line_cut(feature: TopoId, target: &Body, s: &Placed, profiles: &[String], kerf: Option<f64>) -> Result<Option<Body>, BrepError> {
    let chains = sketch::open_chains(s)?;
    if chains.is_empty() {
        return Ok(None);
    }
    let kerf = line_width(kerf)?;
    let closed = closed_profiles(feature, s, profiles)?;
    bent::punch_lines(feature, target, s, closed.as_deref(), &chains, kerf).map(Some)
}

fn closed_profiles<'s>(feature: TopoId, sketch: &'s Placed, profiles: &[String]) -> Result<Option<std::borrow::Cow<'s, Placed>>, BrepError> {
    if profile_curves(feature, sketch)?.is_empty() { Ok(None) } else { chosen(feature, sketch, profiles).map(Some) }
}

fn line_width(kerf: Option<f64>) -> Result<f64, BrepError> {
    let kerf = kerf.ok_or_else(|| BrepError::Sketch("a cut along a line takes its width from the part's sheet rule: it has no `kerf`".into()))?;
    if !(kerf > 0.0 && kerf.is_finite()) {
        return Err(BrepError::Degenerate(format!("a cut along a line is wider than nothing, got {kerf}")));
    }
    Ok(kerf)
}

/// Where the cuts along lines of `op` lie, `sketch` its sketch's value (D235, D237): each curve's ends
/// in space and the width, for the blank to take them back to one line in its DXF.
pub fn line_cuts(op: &Op, sketch: &Value, kerf: f64) -> Vec<LineCut> {
    let (Op::Extrude { wall: true, .. }, Some(s)) = (op, sketch.sketch()) else { return Vec::new() };
    let [o, x, y, normal] = s.frame;
    let at = |p: Vec2| o + x * p.x + y * p.y;
    let chains = sketch::open_chains(s).unwrap_or_default();
    chains
        .iter()
        .flat_map(|(_, pieces)| pieces)
        .map(|c| LineCut { ends: [at(c.from), at(c.to)], normal, kerf, arc: c.arc.map(|a| (at(a.center), a.ccw)) })
        .collect()
}

/// Body `body` with the cut `op` makes on the blank only (an extrusion with `blank_only`, D226),
/// `sketch` its sketch's value: as the sheet cut would make it, for the blank to be laid flat.
pub fn blank_cut(feature: TopoId, body: &Body, sketch: &Value, op: &Op) -> Result<Body, BrepError> {
    let Op::Extrude { blank_only: true, profiles, kerf, .. } = op else { return Err(BrepError::Invalid("not a cut on the blank only".into())) };
    let s = sketch.sketch().ok_or_else(|| BrepError::Sketch("a cut on the blank takes a sketch".into()))?;
    let width = kerf.as_ref().map(num).transpose()?;
    if let Some(made) = line_cut(feature, body, s, profiles, width)? {
        return Ok(made);
    }
    bent::punch(feature, body, &*chosen(feature, s, profiles)?, false)
}

/// An extrusion (see [`Op::Extrude`]), its numbers evaluated.
fn mirror_plane(body: &Body, base: Option<OriginPlane>, face: Option<&str>, holder: Option<&Value>) -> Result<SketchPlane, BrepError> {
    match (base, face, holder) {
        (Some(base), None, None) => Ok(base.plane()),
        (None, None, Some(value)) => {
            value.plane().copied().ok_or_else(|| BrepError::Sketch("a mirror takes a work plane as its second input, or a body with `face`".into()))
        }
        (None, Some(face), holder) => face_plane(
            holder
                .map_or(Some(body), |value| value.body())
                .ok_or_else(|| BrepError::Sketch("a mirror across a face takes the body of the face".into()))?,
            face,
        ),
        _ => Err(BrepError::Sketch("a mirror goes across one thing: an origin plane (`base`), a work plane, or a face".into())),
    }
}

fn extrude(feature: TopoId, values: &[&Value], op: &Op) -> Result<Body, BrepError> {
    let Op::Extrude { z0, z1, symmetric, mode, through, wall, profiles, blank_only, kerf } = op else {
        return Err(BrepError::Invalid("not an extrusion".into()));
    };
    let (z0, z1, symmetric, mode, through) = (num(z0)?, z1.as_ref().map(num).transpose()?, *symmetric, *mode, *through);
    if *wall && !through {
        return Err(BrepError::Sketch("`wall` is a cut through one wall: with `through`".into()));
    }
    // On the blank only: the body as it was; its blank takes the cut.
    if *blank_only {
        return match (values.first().and_then(|v| v.body()), *wall && mode == Mode::Cut) {
            (Some(t), true) => Ok(t.clone()),
            _ => Err(BrepError::Sketch("`blank_only` is a cut of sheet metal (`wall`, `mode: cut`) its blank alone takes".into())),
        };
    }
    // The target body first unless the extrusion makes a new one.
    let k = usize::from(mode != Mode::New);
    if values.len() < k + 1 || values.len() > k + 2 {
        let target = if k == 0 { "" } else { "the target body, " };
        return Err(BrepError::Invalid(format!(
            "extrude `{}` takes {target}the sketch and maybe a plane, got {} input(s)",
            mode.name(),
            values.len()
        )));
    }
    let target = match k {
        0 => None,
        _ => Some(values[0].body().ok_or_else(|| BrepError::Sketch(format!("extrude `{}` takes the target body first", mode.name())))?),
    };
    let s = values[k].sketch().ok_or_else(|| BrepError::Sketch(format!("extrude takes a sketch, input {} is a body", k + 1)))?;
    if let (Some(t), true) = (target, *wall && through && mode == Mode::Cut && s.face.is_some()) {
        let kerf = kerf.as_ref().map(num).transpose()?;
        if let Some(made) = line_cut(feature, t, s, profiles, kerf)? {
            return Ok(made);
        }
    }
    let s = &*chosen(feature, s, profiles)?;
    let plane = values.get(k + 1).map(|v| v.plane());
    if through {
        let fits = mode == Mode::Cut || (mode == Mode::Join && *wall);
        let Some(t) = target.filter(|_| fits && z0 == 0.0 && z1.is_none() && !symmetric && plane.is_none()) else {
            return Err(BrepError::Sketch(
                "`through` is a cut of the target along the sketch's normal (or with `wall`, metal added to a sheet): no `z0`, `z1`, `symmetric` or plane"
                    .into(),
            ));
        };
        // Through the walls from a face, one plate after another, made directly; through anything
        // else (a wall the profiles cross, a sketch off the body) by the general Boolean, the tool
        // stretched past the body on both sides: so no face of it lies on the sketch's (D186).
        let local = match s.face {
            // Sheet metal: through its thickness alone, made directly or refused.
            Some(_) if *wall => return bent::punch(feature, t, s, mode == Mode::Join),
            Some(_) => through_walls(feature, t, s),
            None if *wall => return Err(BrepError::Sketch("a cut of sheet metal takes a sketch on a face of it".into())),
            None => Err(BrepError::Unsupported("cut: the sketch lies on no face of the body".into())),
        };
        return match local {
            // A sketch in a development has no tool to stretch through all: the cut's own reason.
            Err(BrepError::Unsupported(why)) if s.developed.is_some() => Err(BrepError::Unsupported(why)),
            Err(BrepError::Unsupported(why)) => {
                let tool = extrude_sketch(feature, s, 0.0, 1.0)?;
                boolean(feature, BooleanKind::Difference, Some(s.frame[3]), &[t, &tool]).map_err(|e| match e {
                    BrepError::Unsupported(all) => BrepError::Unsupported(format!("{why}; through all of the body: {all}")),
                    e => e,
                })
            }
            made => made,
        };
    }
    let (a, b) = match (plane, z1, symmetric) {
        (None, Some(z1), false) => (z0.min(z1), z0.max(z1)),
        (None, Some(depth), true) if z0 == 0.0 => (-depth * 0.5, depth * 0.5),
        (None, Some(_), true) => return Err(BrepError::Sketch("a symmetric extrusion takes its depth as `z1`, no `z0`".into())),
        // The plane says which side: behind the sketch, the extrusion goes back.
        (Some(Some(p)), None, false) => {
            let b = depth_to(s, p)?;
            (z0.min(b), z0.max(b))
        }
        (Some(None), ..) => return Err(BrepError::Sketch("an extrusion goes up to a work plane: the last input is not one".into())),
        (None, None, _) => return Err(BrepError::Sketch("an extrusion needs `z1` or a plane to go up to".into())),
        (Some(_), ..) => return Err(BrepError::Sketch("up to a plane: no `z1`, not symmetric".into())),
    };
    let Some(t) = target else { return extrude_sketch(feature, s, a, b) };
    // From a face of the target, out of it or into it: made directly (D185 item 7), with no
    // Boolean operation meeting the face's plane.
    let on_face = s.face.is_some_and(|f| t.faces().binary_search_by_key(&f, |g| g.id).is_ok());
    if on_face && (a == 0.0 || b == 0.0) && mode != Mode::Intersect {
        let depth = a + b;
        return match (mode, depth > 0.0) {
            (Mode::Join, false) => Err(BrepError::Sketch(
                "join: the extrusion goes into the body, nothing to add; a boss goes out of the face, its depth positive".into(),
            )),
            (Mode::Cut, true) => Err(BrepError::Sketch(
                "cut: the extrusion goes out of the body, nothing to cut; a pocket goes into it, its depth negative, or cut `through`".into(),
            )),
            (Mode::Cut, false) => match from_face(feature, t, s, Reach::Depth(depth)) {
                // Into more than solid metal (a hole, walls beyond): the general Boolean
                // operation, the tool from the floor out past the body, where there is nothing
                // to cut, so no face of it lies on the sketch's (D186, D190).
                Err(BrepError::Unsupported(why)) => {
                    let out = t.vertices().iter().map(|v| (v.point - s.frame[0]).dot(s.frame[3])).fold(0.0, f64::max) - depth;
                    let tool = extrude_sketch(feature, s, depth, out)?;
                    boolean(feature, BooleanKind::Difference, None, &[t, &tool]).map_err(|e| match e {
                        BrepError::Unsupported(all) => BrepError::Unsupported(format!("{why}; as a Boolean cut: {all}")),
                        e => e,
                    })
                }
                made => made,
            },
            _ => from_face(feature, t, s, Reach::Depth(depth)),
        };
    }
    let kind = match mode {
        Mode::Join => BooleanKind::Union,
        Mode::Cut => BooleanKind::Difference,
        _ => BooleanKind::Intersection,
    };
    boolean(feature, kind, None, &[t, &extrude_sketch(feature, s, a, b)?])
}

/// `"1"`, `"2–4"` or `"at least 2"`.
pub fn describe_arity(r: RangeInclusive<usize>) -> String {
    match (*r.start(), *r.end()) {
        (a, b) if a == b => a.to_string(),
        (a, usize::MAX) => format!("at least {a}"),
        (a, b) => format!("{a}–{b}"),
    }
}
