//! Flanges of sheet metal (M8, D205): on an end face of a sheet (an end of a sheet along a path,
//! an edge of a face of sheet metal), a bend of the rule's inner radius and a wall beyond it,
//! made directly: the new faces are sewn to the end face's own vertices, which it gives up. A
//! flange's side lies in the plane of the face beside the end where that face is square to the
//! edge (a sheet's side, a plate's square corner): it joins that face, as a bend's side is part of
//! the sheet's side face.

pub(crate) mod path;

pub use path::PathFlange;
pub(crate) use path::flanges_on_path;

use std::collections::BTreeSet;

use datum_brep::{Arc, Body, BrepError, Curve, CurveSpec, Cylinder, FaceSpec, Ix, Plane, Surface, TopoId, Vertex, build_with_curves};
use datum_math::{Sign, Vec3, orient3d_coords};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::bent::Corner;
use crate::sketch::{nearly_parallel, parallel, within_rounding};

/// What a flange is: its height from the outer surface of the sheet, square to it up to the
/// flange's highest point (`along`: for another angle than a right one, along the flange from where
/// its outer surface meets the sheet's, D205), the angle it turns by in degrees, its bend's inner radius, the side it turns to (`flip`: the other), and at corners
/// where flanges meet a round relief's diameter and the K-factor the blank is laid at (D229).
#[derive(Clone, Copy, Debug)]
pub struct FlangeDims {
    pub height: f64,
    pub along: bool,
    pub angle: f64,
    pub radius: f64,
    pub flip: bool,
    pub round: Option<(f64, f64)>,
    /// How walls meeting at a corner close it, and the gap between them there.
    pub corner: Closing,
    pub gap: Option<f64>,
    /// How much of its edge each flange takes, and the relief cut beside its bend where that
    /// leaves the edge's rest flat.
    pub width: Width,
    pub notch: Option<Notch>,
    /// The bend flush (D229): set back so the flange's outer faces meet the sheet's at the edge,
    /// not added beyond it.
    pub flush: bool,
    /// The planes the wall's edges go to, instead of their own place.
    pub to: WallTo<Limit>,
    /// Walls meeting a neighbour of another angle (D238) brought level: the lower to the top of the
    /// higher.
    pub level: bool,
    /// The flat face of another body the wall's outer surface lies parallel to, `gap` from it
    /// (D305): the angle and the cross place are derived from it, its `height` is the wall's own
    /// (D205, square to the sheet).
    pub to_face: Option<FaceTarget>,
    /// The angle a flush bend is set back by, when a face sets the wall's place (D305) instead of
    /// the bend's own angle.
    pub recess_angle: Option<f64>,
}

/// A flat face a flange reaches (D305): a point of its plane, its unit normal, and the gap from it.
#[derive(Clone, Copy, Debug)]
pub struct FaceTarget {
    pub origin: Vec3,
    pub normal: Vec3,
    pub gap: f64,
}

/// What each of a flange's wall's three edges goes to (D229), none where it stays as it is: the
/// sides at the start and the end of its width (as [`Extent`] has them) and its free edge, `top`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(bound(deserialize = "P: Deserialize<'de>"))]
pub struct WallTo<P> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<P>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<P>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top: Option<P>,
}

impl<P> Default for WallTo<P> {
    fn default() -> Self {
        Self { start: None, end: None, top: None }
    }
}

impl<P> WallTo<P> {
    pub fn is_empty(&self) -> bool {
        self.start.is_none() && self.end.is_none() && self.top.is_none()
    }

    /// What there is of it, in that order.
    pub fn iter(&self) -> impl Iterator<Item = &P> {
        [&self.start, &self.end, &self.top].into_iter().flatten()
    }

    /// The same with each `f` of it.
    pub fn map<Q, E>(&self, mut f: impl FnMut(&P) -> Result<Q, E>) -> Result<WallTo<Q>, E> {
        Ok(WallTo {
            start: self.start.as_ref().map(&mut f).transpose()?,
            end: self.end.as_ref().map(&mut f).transpose()?,
            top: self.top.as_ref().map(&mut f).transpose()?,
        })
    }
}

/// A plane an edge of a wall goes to, the wall stopping `gap` short of it on the side it comes from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limit {
    pub at: Vec3,
    pub normal: Vec3,
    pub gap: f64,
}

impl Limit {
    /// The bound it makes of a wall going the way `way`: none for a plane along that way.
    fn bound(&self, way: Vec3) -> Option<Bound> {
        let n = unit(self.normal);
        let d = n.dot(way);
        if d == 0.0 {
            return None;
        }
        let n = if d < 0.0 { n * -1.0 } else { n };
        Some(Bound { at: self.at - n * self.gap, normal: n })
    }
}

/// Where a flange's bend lies against its edge (D229, as Inventor's bend position): beyond it,
/// the flange added to the sheet; or flush, the sheet set back so the flange's outer faces meet
/// its own at the edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BendPosition {
    #[default]
    Outside,
    Flush,
}

impl BendPosition {
    pub fn is_outside(&self) -> bool {
        *self == Self::Outside
    }
}

/// A bend relief at an end of a flange narrower than its edge (D229): a slot into the sheet beside
/// the bend, `width` along the edge, `depth` into the sheet, its bottom square or round.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Notch {
    pub round: bool,
    pub width: f64,
    pub depth: f64,
}

/// The bend relief a flange narrower than its edge cuts beside its bend (D229).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BendRelief {
    #[default]
    None,
    Square,
    Round,
}

impl BendRelief {
    pub fn is_none(&self) -> bool {
        *self == Self::None
    }
}

/// How much of the edge a flange takes (D229, as Inventor's width extents): all of it; `width`
/// in the middle; `width` from `offset` off the edge's start (`from_end`: its end); or all but
/// `start` and `end` off its ends. The edge's start: its end with the lower vertex ID.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Extent<N> {
    #[default]
    Edge,
    Center {
        width: N,
    },
    Offset {
        offset: N,
        width: N,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        from_end: bool,
    },
    Between {
        start: N,
        end: N,
    },
}

/// The extent with its numbers.
pub type Width = Extent<f64>;

impl<N> Extent<N> {
    pub fn is_edge(&self) -> bool {
        matches!(self, Self::Edge)
    }

    /// The same with each number `f` of it.
    pub fn map<M, E>(&self, mut f: impl FnMut(&N, &str) -> Result<M, E>) -> Result<Extent<M>, E> {
        Ok(match self {
            Self::Edge => Extent::Edge,
            Self::Center { width } => Extent::Center { width: f(width, "width")? },
            Self::Offset { offset, width, from_end } => {
                Extent::Offset { offset: f(offset, "offset")?, width: f(width, "width")?, from_end: *from_end }
            }
            Self::Between { start, end } => Extent::Between { start: f(start, "start")?, end: f(end, "end")? },
        })
    }
}

impl Width {
    /// Where on an edge `length` long the flange begins and ends, from the edge's start.
    fn span(&self, length: f64) -> Result<(f64, f64), BrepError> {
        let (a, b) = match *self {
            Self::Edge => (0.0, length),
            Self::Center { width } => (0.5 * (length - width), 0.5 * (length + width)),
            Self::Offset { offset, width, from_end: false } => (offset, offset + width),
            Self::Offset { offset, width, from_end: true } => (length - offset - width, length - offset),
            Self::Between { start, end } => (start, length - end),
        };
        if !(0.0 <= a && a < b && b <= length) {
            return Err(BrepError::Degenerate(format!("a flange's width from {a:.3} to {b:.3} lies not on its edge {length:.3} long")));
        }
        Ok((a, b))
    }
}

/// How the walls of flanges meeting at a corner close it (D229).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Closing {
    /// Each wall ends at its edge: the corner stays open.
    #[default]
    Open,
    /// Both walls go to the plane halfway between them, the gap apart.
    Miter,
    /// The walls along the first edge picked go to the other's outer face, the others to their
    /// inner face, the gap short of it.
    #[serde(rename = "overlap_1")]
    Overlap1,
    /// The other way round.
    #[serde(rename = "overlap_2")]
    Overlap2,
}

impl Closing {
    pub fn is_open(&self) -> bool {
        *self == Self::Open
    }
}

/// The relief at a corner where flanges meet (D229).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Relief {
    /// The square between the two bends' strips, which the open corner leaves.
    #[default]
    Square,
    /// That square and a circle about the corner where the bend lines meet.
    Round,
}

impl Relief {
    pub fn is_square(&self) -> bool {
        *self == Self::Square
    }
}

/// Flanges on edges `edges` of sheet metal `target`, one after another (D205): a long edge of an
/// end of the sheet puts it on that end, an edge of a wall on the sheet's side face puts it along
/// the wall (outward, no relief: it ends at the wall's bend lines). Two edges of one end or of
/// one wall's side make one flange; flanges on two ends meeting at a convex corner leave it open.
pub fn flanges(feature: TopoId, target: &Body, edges: &[String], dims: FlangeDims) -> Result<Body, BrepError> {
    if edges.is_empty() {
        return Err(BrepError::Sketch("a flange takes the edges of the sheet it stands on: `edges`".into()));
    }
    if dims.to_face.is_none() && !(dims.angle > 0.0 && dims.angle <= 180.0) {
        return Err(BrepError::Degenerate(format!("a flange turns by more than 0° and at most 180°, got {}", dims.angle)));
    }
    if dims.to_face.is_none() && !(dims.radius > 0.0 && dims.height > 0.0 && dims.radius.is_finite() && dims.height.is_finite()) {
        return Err(BrepError::Degenerate("a flange needs a positive height and bend radius".into()));
    }
    if dims.to_face.is_none() && dims.angle == 180.0 && dims.flush {
        return Err(BrepError::Unsupported("a 180° flange has no flush intersection of the two parallel outer surfaces".into()));
    }
    let ids: Vec<TopoId> = edges
        .iter()
        .map(|e| u128::from_str_radix(e, 16).map(TopoId).map_err(|_| BrepError::Sketch(format!("`{e}` is not an edge ID"))))
        .collect::<Result<_, _>>()?;
    // A face to reach (D305): each edge's flange derives its own angle, side and cross place from
    // the face and the sheet's end there, its height from the input; then the usual bend, wall and
    // blank follow. A sheet short of the face is lengthened at that end first, the bend standing on
    // the new edge.
    if let Some(face) = dims.to_face {
        if !(dims.radius > 0.0 && dims.radius.is_finite()) {
            return Err(BrepError::Degenerate("a flange needs a positive bend radius".into()));
        }
        if ids.len() > 1 {
            return Err(BrepError::Unsupported("flange: a flange to a face takes one edge; several come later".into()));
        }
        if dims.to.top.is_some() {
            return Err(BrepError::Sketch("a flange to a face takes no `to.top`: the face gives only the angle and the cross place".into()));
        }
        if !dims.corner.is_open() {
            return Err(BrepError::Unsupported("flange: a wall reaching a face at a closed corner comes later".into()));
        }
        let mut body = target.clone();
        for &e in &ids {
            let (mut d, ends) = dims_for_face(&body, e, dims, face)?;
            if ends.iter().any(|&x| x > 0.0) {
                // Rebuilding the oblique end can change which sheet surface is the front.
                let up = if dims.flip { Some(base(&body, e, d.flip, &BTreeSet::new())?.up) } else { None };
                body = extended(&body, e, ends)?;
                if let Some(up) = up {
                    d.flip = base(&body, e, false, &BTreeSet::new())?.up.dot(up) < 0.0;
                }
            }
            body = flanges(feature, &body, &[format!("{e:?}")], d)?;
        }
        return Ok(body);
    }
    let empty = BTreeSet::new();
    // Each flange by its edge: the way its width runs and the side it turns to, as the sheet has
    // them before any of it is divided.
    let firsts = ids.iter().map(|&e| Ok((start_way(target, e)?, base(target, e, dims.flip, &empty)?))).collect::<Result<Vec<_>, BrepError>>()?;
    // Narrower than its edge: the end divided first, the flange on its middle (D229). A wall's
    // strip of the side face is made an end of its own first (D233). A face the wall reaches sets
    // the bend back as well, through `recess_angle` (D305).
    let flush = dims.recess_angle.map(|a| (dims.radius, a)).or_else(|| dims.flush.then_some((dims.radius, dims.angle)));
    if !dims.width.is_edge() || flush.is_some() {
        let mut body = target.clone();
        // Each end once, by either of its long edges; by its face's ID, which stays as the ends
        // beside it are cut (their corners, flush, move).
        let mut done: Vec<(TopoId, Vec3, Vec3)> = Vec::new();
        for (&e, (way, first)) in ids.iter().zip(&firsts) {
            if done.iter().any(|d| d.0 == first.key) {
                continue;
            }
            done.push((first.key, *way, first.up));
            if !first.end {
                body = strip_as_end(&body, e)?;
            }
            body = narrowed(feature, &body, first.key, dims.width, dims.notch, flush)?;
        }
        // Each middle by a long edge, once all are cut: it keeps its end's ID.
        let mut picks = Vec::new();
        for (end, way, up) in done {
            let f = body.faces().binary_search_by_key(&end, |x| x.id).map_err(|_| BrepError::Invalid("flange: an end lost".into()))? as Ix;
            let ([h, _], _) = end_of(&body, f).ok_or_else(|| BrepError::Invalid("flange: an end's middle is no end".into()))?;
            picks.push((body.edges()[body.half_edges()[h as usize].edge as usize].id, way, up));
        }
        return flanges_on(feature, &body, &picks, FlangeDims { width: Width::Edge, flush: false, ..dims });
    }
    let picks: Vec<(TopoId, Vec3, Vec3)> = ids.iter().zip(&firsts).map(|(&e, (way, first))| (e, *way, first.up)).collect();
    flanges_on(feature, target, &picks, dims)
}

/// The dims of a flange on edge `e` of `target` that reaches the flat face `face` (D305): the
/// angle that lays the wall's outer surface parallel to the face, the side it turns to where the
/// face lies, and the bend set back so that `gap` is left between them — absolutely, the wall's
/// own length kept — with how much the sheet's flat part must be lengthened beyond `e` for the
/// bend to stand there (D305: a sheet short of the face is extended to the line where its outer
/// surface meets the face's plane, not refused). The face is a plane, so its normal's sign is
/// chosen where the bend can reach it.
///
/// Where that line runs obliquely past a side edge of a flat sheet, the sheet is lengthened by a
/// strip to the bend instead (D311): the line clear of the edge, each end of the edge grows by its
/// own length, and the bend stands on the new edge, the line of the bend itself.
fn dims_for_face(target: &Body, e: TopoId, dims: FlangeDims, face: FaceTarget) -> Result<(FlangeDims, [f64; 2]), BrepError> {
    if !dims.width.is_edge() {
        return Err(BrepError::Unsupported("flange: a flange to a face narrower than its edge comes later".into()));
    }
    let Some(mut c) = bend_to_face(target, e, face)? else {
        return Err(BrepError::Degenerate("flange: a face lies in the sheet's own plane, or where the bend cannot turn to it".into()));
    };
    if dims.flip {
        c.flip = !c.flip;
        c.base = base(target, e, c.flip, &BTreeSet::new())?;
        // With q pointing out across the bend line, the inner wall normal is
        // -q sin(a) + up cos(a). Both up and cos(a) change sign, so the wall
        // keeps its normal and its direction along the plane reverses.
        c.a = 180.0 - c.a;
    }
    let (ends, recess_angle) = if c.oblique {
        let mut ends = c.strip(target, face, dims.radius)?;
        if dims.flip && c.flip {
            // The two long edges run in opposite directions around the end face.
            // Extension is measured in the order of the unflipped base.
            ends.reverse();
        }
        (ends, None)
    } else {
        let (absolute, extension) = c.setback(target, face, dims.radius, dims.flush)?;
        ([extension; 2], (absolute > 0.0).then(|| 2.0 * libm::atan(absolute / (dims.radius + c.t)).to_degrees()))
    };
    Ok((
        FlangeDims {
            height: dims.height,
            along: false,
            angle: c.a,
            radius: dims.radius,
            flip: c.flip,
            round: dims.round,
            corner: Closing::Open,
            gap: dims.gap,
            width: dims.width,
            notch: dims.notch,
            flush: false,
            to: dims.to,
            level: dims.level,
            to_face: None,
            recess_angle,
        },
        ends,
    ))
}

/// The bend a flange on edge `e` of `target` makes to reach the flat face `face` (D305), if the
/// sheet can turn to it: where the bend's side, its normal as it is met, its angle and the
/// sheet's thickness are, and the end the bend stands on. None: the face lies in the sheet's own
/// plane, or the bend cannot turn to it.
struct FaceBend {
    flip: bool,
    /// The face's normal as it is met.
    n: Vec3,
    out: Vec3,
    /// The angle, degrees.
    a: f64,
    /// The sheet's thickness.
    t: f64,
    base: Base,
    /// The face's plane meets the sheet's outer surface along a line across the edge, not along it
    /// (D311: a side edge of a flat sheet, the line running past it obliquely).
    oblique: bool,
}

impl FaceBend {
    /// Where the wall's outer surface is `recess` behind the sheet's edge (D305): the point its
    /// distance to the face's plane is measured at.
    fn outer(&self, target: &Body, radius: f64, recess: f64) -> Result<Vec3, BrepError> {
        let shape = Shape::at(target, &self.base, radius, self.a, recess)?;
        Ok(shape.turned(target.point(self.base.outer[0]) - self.out * recess))
    }

    /// The bend set back so that the wall's outer surface is `gap` from the face's plane, and how
    /// much the sheet's flat part is lengthened beyond its edge for the bend to stand there (0:
    /// not); refused where the sheet gives no bend place (D305).
    fn setback(&self, target: &Body, face: FaceTarget, radius: f64, flush: bool) -> Result<(f64, f64), BrepError> {
        let base_recess = if flush { flush_recess(radius, self.t, self.a) } else { 0.0 };
        let o0 = self.outer(target, radius, base_recess)?;
        let d = (o0 - face.origin).dot(self.n);
        // The gap is absolute: the wall's outer surface is set `gap` from the face's plane. The
        // bend moves along the sheet's end normal, which moves that surface along the face's
        // normal, so the setback it needs is `(d − gap) / (out·n)`. A negative one puts the bend
        // beyond the sheet's edge: the flat part of the sheet is lengthened by that much, and the
        // bend stands on the new edge (D305, the line where the sheet's outer surface meets the
        // face's plane set `gap` off).
        let shift = (d - face.gap) / self.out.dot(self.n);
        let absolute = base_recess + shift;
        if !absolute.is_finite() {
            return Err(BrepError::Degenerate(format!("flange: a wall cannot be {} from the face: the sheet gives no bend place", face.gap)));
        }
        let extension = if absolute < 0.0 { -absolute } else { 0.0 };
        // Moving away from the face sets the bend back into the sheet: it must stay short of the
        // sheet's far end.
        let end = target.point(self.base.inner[0]);
        let mut extent: f64 = 0.0;
        for (k, _) in target.vertices().iter().enumerate() {
            extent = extent.max((end - target.point(k as u32)).dot(self.out));
        }
        if absolute >= extent {
            return Err(BrepError::Degenerate(format!(
                "flange: a wall cannot be {} from the face: the bend would lie beyond the sheet's far end",
                face.gap
            )));
        }
        Ok((absolute, extension))
    }

    /// Where the sheet's outer surface meets the face's plane set `gap` off (D305), at each end of
    /// the edge, along `out`: beyond the edge if positive, short of it if negative (D311). None:
    /// the two planes do not meet along the edge.
    fn line(&self, target: &Body, face: FaceTarget) -> Option<[f64; 2]> {
        let across = self.out.dot(self.n);
        if within_rounding(across, 1.0) {
            return None;
        }
        let up = self.base.up.dot(self.n);
        Some(self.base.inner.map(|i| (face.gap - (target.point(i) - face.origin).dot(self.n) + up * self.t) / across))
    }

    /// The sheet's own width beyond the edge along `out`: how far the edge is from the other side.
    fn wide(&self, target: &Body) -> f64 {
        let edge = target.point(self.base.inner[0]);
        target.vertices().iter().fold(0.0, |wide: f64, v| wide.max((edge - v.point).dot(self.out)))
    }

    /// The bend's set-back from each end of the edge so that the wall's outer surface is `gap` from
    /// the face's plane — the place [`FaceBend::setback`] works out from one end (D305): positive
    /// short of the edge, negative beyond it, where the flat part of the sheet is lengthened by that
    /// much (D311). Where the face's line crosses the edge, the bend's axis is not along the edge:
    /// the place is measured from each end of it, the sheet's own length at each.
    fn setbacks(&self, target: &Body, face: FaceTarget, radius: f64) -> [f64; 2] {
        let across = self.out.dot(self.n);
        let up = self.base.up.dot(self.n);
        // The bend's axis is `r + t` from the face's plane, `r` above the sheet's inner surface: the
        // two planes cross along it, and `out` brings each end of the edge to it.
        self.base.inner.map(|i| ((target.point(i) - face.origin).dot(self.n) - face.gap - (radius + self.t) + radius * up) / across)
    }

    /// How far each end of the edge must grow for the bend to stand where the face sets it, the
    /// face's plane meeting the sheet's outer surface beyond the edge (D311). The line must lie
    /// clear of the sheet — across it, beyond its other side, or too near the edge for the bend, it
    /// is refused.
    fn strip(&self, target: &Body, face: FaceTarget, radius: f64) -> Result<[f64; 2], BrepError> {
        let line = self
            .line(target, face)
            .ok_or_else(|| BrepError::Degenerate("flange: a face lies in the sheet's own plane, or where the bend cannot turn to it".into()))?;
        let wide = self.wide(target);
        if line.iter().all(|&d| d.is_finite() && d < -wide) {
            return Err(BrepError::Degenerate("flange: a flange to a face: the face lies beyond the sheet's other side".into()));
        }
        if !line.iter().all(|&d| d.is_finite() && d > 0.0) {
            return Err(BrepError::Degenerate("flange: a flange to a face: the bend line runs across the sheet, not clear of its edge".into()));
        }
        let ends = self.setbacks(target, face, radius).map(|a| -a);
        if !ends.iter().all(|&e| e > 0.0 && e.is_finite()) {
            return Err(BrepError::Degenerate("flange: a flange to a face: the bend line leaves no room for the bend at the sheet's edge".into()));
        }
        Ok(ends)
    }
}

/// How near the wall's own way out has to be the face's, turned, for the wall to lie on the face
/// (D311): a bend's turn and a plane's normal leave this much, no more.
const LANDING: f64 = 1e-9;

/// The bend a flange on edge `e` of `target` needs to reach the flat face `face` (D305): its
/// normal goes across the edge and the bend turns out of the sheet toward it (`sin a > 0`). The
/// face's plane may meet the sheet's outer surface along a line past an end of a flat sheet instead
/// (D311): the bend crosses the edge, and turns a strip of the sheet up to the face.
fn bend_to_face(target: &Body, e: TopoId, face: FaceTarget) -> Result<Option<FaceBend>, BrepError> {
    let empty = BTreeSet::new();
    let f = unit(face.normal);
    // The base of the edge on either side of the sheet, each tried once: the face picks between
    // them.
    let mut bases: [Option<Base>; 2] = [None, None];
    // The best candidate: the side, the face's normal as it is met, the angle and the thickness.
    struct Candidate {
        flip: bool,
        n: Vec3,
        out: Vec3,
        up: Vec3,
        a: f64,
        t: f64,
        oblique: bool,
    }
    let mut best: Option<Candidate> = None;
    // A face across the edge was met: no side of the sheet lays the wall on it — a different thing
    // from no face across the edge at all.
    let mut crossed = false;
    for sign in [1.0, -1.0] {
        let n = f * sign;
        for flip in [false, true] {
            if bases[usize::from(flip)].is_none() {
                bases[usize::from(flip)] = Some(base(target, e, flip, &empty)?);
            }
            let base = bases[usize::from(flip)].as_ref().ok_or_else(|| BrepError::Invalid("flange: the edge's base was not tried".into()))?;
            if !base.end {
                return Err(BrepError::Unsupported("flange: a flange to a face on a wall's edge comes later".into()));
            }
            let (out, up) = (base.out, base.up);
            let w = unit(target.point(base.inner[1]) - target.point(base.inner[0]));
            // The face's normal goes across the edge: the wall lies in a plane along it. A face
            // whose plane meets the sheet's outer surface along a line across the edge is turned
            // to by a bend about that line, its angle the one between the two planes (D311).
            let oblique = !within_rounding(n.dot(w), 1.0);
            crossed |= oblique;
            // A face whose plane meets the sheet along a line across the edge (D311) is met from the
            // sheet, its plane beyond the edge along `out`: the other sign of its normal would put
            // the wall's material on the far side of the face, through it. The bend turns to the
            // sheet's front, `flip` false: the strip and the bend then land the wall on the face;
            // the same construction from the sheet's other side skews the wall off it.
            if oblique && (flip || n.dot(out) >= 0.0) {
                continue;
            }
            // The bend turns `out` toward `up`: its outer surface's normal after the turn is
            // `out·sin a − up·cos a`, parallel to the face when `sin a = −n·out`, `cos a = n·up`.
            // About a line across the edge (D311) the turn is about that line, not the edge: `sin a`
            // is the part of the face's normal off the sheet's own.
            let sin = if oblique {
                let across = n - up * n.dot(up);
                across.dot(across).sqrt()
            } else {
                -n.dot(out)
            };
            if !(sin.is_finite() && sin > 0.0) {
                continue;
            }
            let mut a = libm::atan2(sin, n.dot(up)).to_degrees();
            // The wall's outer face must lie on the face's plane with its material on the sheet's
            // side: its outward normal `T = out·sin a − up·cos a` is the face's own, turned,
            // `T = −n` (D305, and D311 where the bend turns about the line of the bend, not the
            // edge). Checked, not assumed: the edge's stored way round may turn the bend the other
            // way, and a wall through the face — its material inside the other part — is no flange.
            // The strip keeps the lengthened face's own plane, so `out` here is the new edge's too.
            // The obtuse angle comes out of `atan2` by itself where the face stands over the
            // sheet's front; the other root of the turn is tried as well, the side that misses
            // left.
            if oblique {
                let line = unit(up.cross(n));
                let axis = if line.cross(out).dot(up) > 0.0 { line } else { line * -1.0 };
                let land = |a: f64| {
                    let (sn, cs) = libm::sincos(a.to_radians());
                    (turned(up, axis, (sn, cs)).dot(n) - 1.0).abs()
                };
                let (was, other) = (land(a), land(180.0 - a));
                if was > LANDING && other < was {
                    a = 180.0 - a;
                }
                if !(a > 0.0 && a < 180.0) || land(a) > LANDING {
                    continue;
                }
            }
            if !(a > 0.0 && a < 180.0) {
                continue;
            }
            let t = (target.point(base.inner[0]) - target.point(base.outer[0])).dot(up);
            if !(t.is_finite() && t > 0.0) {
                continue;
            }
            // The side the bend turns toward the face: its `up` along the face's normal; a right
            // angle apart either way, the sheet's own front (not `flip`).
            let toward = up.dot(n);
            let better = match &best {
                None => true,
                Some(b) => {
                    let was = b.up.dot(b.n);
                    if within_rounding(toward - was, 1.0) { !flip && b.flip } else { toward > was }
                }
            };
            if better {
                best = Some(Candidate { flip, n, out, up, a, t, oblique });
            }
        }
    }
    let Some(c) = best else {
        return if crossed {
            Err(BrepError::Degenerate(
                "flange: a flange to a face: the wall's outer surface cannot lie on the face with its material on the sheet's side".into(),
            ))
        } else {
            Ok(None)
        };
    };
    let base = bases[usize::from(c.flip)].take().ok_or_else(|| BrepError::Invalid("flange: the edge's base was not tried".into()))?;
    Ok(Some(FaceBend { flip: c.flip, n: c.n, out: c.out, a: c.a, t: c.t, base, oblique: c.oblique }))
}

/// The nearest flat face of another body that a flange on edge `e` of `sheet` reaches (D305),
/// among the bodies of `bodies` — their names, in the order the view shows them: one whose normal
/// goes across the edge and that the bend can turn to, with the bend inside the sheet at the gap
/// zero. The distance is from the middle of the end's outer edge to the face's plane; an equal one
/// keeps the lower face ID.
pub fn flange_face_near(sheet: &Body, e: TopoId, bodies: &[(&str, &Body)]) -> Option<(String, TopoId)> {
    let mut best: Option<(f64, &str, TopoId)> = None;
    for &(name, body) in bodies {
        // The faces come in ID order: an equal distance keeps the lower.
        for face in body.faces() {
            let Surface::Plane(plane) = face.surface else { continue };
            let target = FaceTarget { origin: plane.origin, normal: plane.normal, gap: 0.0 };
            let Ok(Some(bend)) = bend_to_face(sheet, e, target) else { continue };
            // The sheet's rule is not in the body: the bend's place is checked at no radius of its
            // own, where the flange's build may still find it short of the sheet's far end (D305),
            // or with the face's line across the edge, past it (D311).
            let place = if bend.oblique { bend.strip(sheet, target, 0.0).map(|_| ()) } else { bend.setback(sheet, target, 0.0, false).map(|_| ()) };
            if place.is_err() {
                continue;
            }
            let [p, q] = bend.base.outer;
            let middle = (sheet.point(p) + sheet.point(q)) * 0.5;
            let d = (middle - plane.origin).dot(unit(plane.normal)).abs();
            let better = best.is_none_or(|(was, _, id)| d.total_cmp(&was).then(face.id.cmp(&id)).is_lt());
            if better {
                best = Some((d, name, face.id));
            }
        }
    }
    best.map(|(_, name, id)| (name.to_string(), id))
}

/// Where the outer faces of the sheet and a flange turned `angle` degrees meet, set back from the
/// edge: `(r + t)·tan(a/2)`, at a right angle exactly `r + t`.
fn flush_recess(radius: f64, thickness: f64, angle: f64) -> f64 {
    (radius + thickness) * if angle == 90.0 { 1.0 } else { libm::tan(0.5 * angle.to_radians()) }
}

/// `body` with the flat part of the sheet at the end of edge `e` grown outward (D305): the end face
/// moved along its own normal, the faces beside it stretching with it. A flange whose bend lies
/// beyond the sheet's edge stands on the end this makes (the sheet reaches the line where its outer
/// surface meets the face's plane, `flush_recess` short of the bend's place).
///
/// Each end of the edge grows by its own length (D311): a face meeting the sheet along a line across
/// the edge sets the bend further out at one end than the other, and the end face becomes a
/// trapezoid, square to the edge at both ends, the sheet's thickness kept.
fn extended(body: &Body, e: TopoId, ends: [f64; 2]) -> Result<Body, BrepError> {
    if !ends.iter().all(|&x| x > 0.0 && x.is_finite()) {
        return Err(BrepError::Degenerate(format!("flange: the sheet's end grows by {ends:?}, not a length")));
    }
    let Base { inner: [i0, i1], out, gone, .. } = base(body, e, false, &BTreeSet::new())?;
    let (start, run) = (body.point(i0), body.point(i1) - body.point(i0));
    let span = run.dot(run);
    if !span.is_normal() {
        return Err(BrepError::Invalid("flange: the edge the sheet grows at has no length".into()));
    }
    let moved: BTreeSet<TopoId> = body.face_spec(gone[0]).loops.concat().into_iter().collect();
    let mut vertices = body.vertices().to_vec();
    for v in &mut vertices {
        if moved.contains(&v.id) {
            // Where the vertex sits along the edge: 0 at one end, 1 at the other, its own length.
            let at = (v.point - start).dot(run) / span;
            let ext = ends[0] + (ends[1] - ends[0]) * at;
            v.point = v.point + out * ext;
        }
    }
    // The flat faces beside the end stretch along the end's normal, the square ones across it:
    // both stay flat.
    let mut faces: Vec<_> = (0..body.faces().len() as Ix).map(|x| body.face_spec(x)).collect();
    if ends[0] != ends[1] {
        // The oblique end has turned in the sheet's plane. The flange uses its normal
        // to grow the wall square to the bend axis and keep both caps planar.
        let edge = unit(run + out * (ends[1] - ends[0]));
        faces[gone[0] as usize].surface = Surface::Plane(Plane { origin: start + out * ends[0], normal: unit(out - edge * out.dot(edge)) });
    }
    build_with_curves(vertices, faces, body.curve_specs())
}

/// `body` with the strip of the side face over the wall of edge `e` a face of its own, an end a
/// width can be taken on: the side face left as what stays of it, as a flange on all of the wall
/// leaves it.
fn strip_as_end(body: &Body, e: TopoId) -> Result<Body, BrepError> {
    let Base { key, inner: [i0, i1], outer: [o0, o1], out, gone, kept, .. } = base(body, e, false, &BTreeSet::new())?;
    let surface = body.faces()[gone[0] as usize].surface;
    let id = |v: Ix| body.vertices()[v as usize].id;
    let normal = (body.point(i1) - body.point(i0)).cross(body.point(o1) - body.point(i0));
    let round = if normal.dot(out) > 0.0 { vec![id(i0), id(i1), id(o1), id(o0)] } else { vec![id(i1), id(i0), id(o0), id(o1)] };
    let mut faces = kept;
    faces.push(FaceSpec { id: key, surface, loops: vec![round] });
    faces.extend((0..body.faces().len() as Ix).filter(|x| !gone.contains(x)).map(|x| body.face_spec(x)));
    build_with_curves(body.vertices().to_vec(), faces, body.curve_specs())
}

/// The way from the start of the width of what edge `e` of `target` stands on to its end: the end
/// of the sheet's first long edge with the lower vertex ID, as a width is measured from; a wall's
/// inner edge, in the order of its IDs.
fn start_way(target: &Body, e: TopoId) -> Result<Vec3, BrepError> {
    let (from, to) = match end_by_edge(target, e) {
        Ok((f, ..)) => {
            let ([l0, _], _) = end_of(target, f).ok_or_else(|| BrepError::Invalid("flange: an end is no end".into()))?;
            let he = |h: Ix| target.half_edges()[h as usize];
            (he(l0).origin, he(target.next(l0)).origin)
        }
        Err(_) => {
            let b = base(target, e, false, &BTreeSet::new())?;
            (b.inner[0], b.inner[1])
        }
    };
    let id = |v: Ix| target.vertices()[v as usize].id;
    let way = target.point(to) - target.point(from);
    Ok(if id(from) < id(to) { way } else { way * -1.0 })
}

/// Flanges on the whole of `picks` of `target`, one after another: each by its edge, with the way
/// from its width's start to its end and the side it turns to.
fn flanges_on(feature: TopoId, target: &Body, picks: &[(TopoId, Vec3, Vec3)], dims: FlangeDims) -> Result<Body, BrepError> {
    // Each flange once, by the corners of what it stands on.
    let mut sites: Vec<(TopoId, [TopoId; 4], Base)> = Vec::new();
    let mut site_ways: Vec<Vec3> = Vec::new();
    for &(e, way, up) in picks {
        let mut base = base(target, e, dims.flip, &BTreeSet::new())?;
        if base.up.dot(up) < 0.0 {
            base = self::base(target, e, !dims.flip, &BTreeSet::new())?;
        }
        let corners = [base.inner[0], base.inner[1], base.outer[0], base.outer[1]].map(|v| target.vertices()[v as usize].id);
        let mut sorted = corners;
        sorted.sort();
        if sites.iter().all(|(_, c, _)| *c != sorted) {
            sites.push((e, sorted, base));
            site_ways.push(way);
        }
    }
    // Flanges meeting at a corner are built whatever the corner: what they overlap the blank shows,
    // and a cut on the blank settles it (D233). A convex corner of two ends can take a round relief:
    // its two vertices, the way away from the sheet there.
    let mut corners: Vec<([TopoId; 2], Vec3)> = Vec::new();
    for (k, (_, c, a)) in sites.iter().enumerate() {
        for (_, d, b) in &sites[k + 1..] {
            let shared: Vec<TopoId> = c.iter().copied().filter(|v| d.contains(v)).collect();
            if let [v, w] = shared[..]
                && a.end
                && b.end
                && convex_corner(target, a, b)
            {
                corners.push(([v, w], a.out + b.out));
            }
        }
    }
    let (bounds, meetings) = closed(target, &sites, dims)?;
    let taken: BTreeSet<TopoId> = sites.iter().flat_map(|(.., b)| b.gone.iter().map(|&x| target.faces()[x as usize].id)).collect();
    let mut body = target.clone();
    for (((e, _, first), bounds), way) in sites.iter().zip(bounds).zip(site_ways) {
        // The side each turns to as the sheet picked had it: flanges made before it may tip
        // which side of the sheet is its front.
        let mut base = base(&body, *e, dims.flip, &taken)?;
        if base.up.dot(first.up) < 0.0 {
            base = self::base(&body, *e, !dims.flip, &taken)?;
        }
        body = grow(feature, &body, base, dims, bounds, way)?;
    }
    let body = meet_walls(feature, target, body, &sites, &meetings, dims)?;
    match dims.round {
        Some((d, k)) if !corners.is_empty() => relieve_corners(feature, &body, &corners, 0.5 * d, k),
        _ => Ok(body),
    }
}

/// Round reliefs at `corners` of `body` (D229): about the vertex of each on the sheet's front
/// side, cut through the blank from the face of the front side it is a corner of.
fn relieve_corners(feature: TopoId, body: &Body, corners: &[([TopoId; 2], Vec3)], radius: f64, k: f64) -> Result<Body, BrepError> {
    if !(radius > 0.0 && radius.is_finite()) {
        return Err(BrepError::Degenerate(format!("a relief's diameter is above zero, got {}", 2.0 * radius)));
    }
    let sides = crate::unfold::sheet_sides(body)?;
    let front = crate::unfold::side_of(body, sides[0])?;
    let vertex = |id: TopoId| body.vertices().binary_search_by_key(&id, |v| v.id).map(|v| v as Ix).ok();
    // Each corner by the flat face of the front side it lies on (by its ID: faces are numbered
    // anew after a cut), the faces each in turn.
    let mut by_face: Vec<(TopoId, Vec<Corner>)> = Vec::new();
    for &(ids, away) in corners {
        let found = ids.iter().filter_map(|&id| vertex(id).map(|v| (id, v))).find_map(|(id, v)| {
            let x = front.iter().copied().find(|&x| {
                matches!(body.faces()[x as usize].surface, Surface::Plane(_))
                    && body.face_loops(x).flat_map(|l| body.loop_half_edges(l)).any(|h| body.half_edges()[h as usize].origin == v)
            })?;
            Some((body.faces()[x as usize].id, Corner { key: id, at: body.point(v), away }))
        });
        let (x, corner) =
            found.ok_or_else(|| BrepError::Unsupported("flange: a relief at a corner off the sheet's flat front comes later".into()))?;
        match by_face.iter_mut().find(|(y, _)| *y == x) {
            Some((_, cs)) => cs.push(corner),
            None => by_face.push((x, vec![corner])),
        }
    }
    let mut body = body.clone();
    for (x, cs) in by_face {
        let home = body.faces().binary_search_by_key(&x, |f| f.id).map_err(|_| BrepError::Invalid("relief: a face lost".into()))? as Ix;
        body = crate::bent::relieve(feature, &body, home, &cs, radius, k)?;
    }
    Ok(body)
}

/// For each flange its walls' two ends' planes, and the corners where walls go to meet.
type Closed = (Vec<[Option<Bound>; 2]>, Vec<Meeting>);

/// Where the walls of flanges `sites` of `target` meeting at corners go, closing them as `dims`
/// says (D229): for each flange, at the start and end of its width, the plane its wall's side
/// goes to; none at an open corner.
fn closed(target: &Body, sites: &[(TopoId, [TopoId; 4], Base)], dims: FlangeDims) -> Result<Closed, BrepError> {
    let mut bounds = vec![[None, None]; sites.len()];
    let mut meetings = Vec::new();
    if dims.corner.is_open() {
        return Ok((bounds, meetings));
    }
    let g = dims.gap.ok_or_else(|| BrepError::Invalid("a closed corner takes its gap from the part's sheet rule: it has none".into()))?;
    if !(g >= 0.0 && g.is_finite()) {
        return Err(BrepError::Degenerate(format!("a corner's gap is not below zero, got {g}")));
    }
    let shapes: Vec<Shape> = sites.iter().map(|(.., b)| Shape::of(target, b, dims)).collect::<Result<_, _>>()?;
    let first = shapes.first().map_or(Vec3::ZERO, |s| s.w);
    for a in 0..sites.len() {
        for b in a + 1..sites.len() {
            let (ca, cb) = (&sites[a].1, &sites[b].1);
            let Some(&shared) = ca.iter().find(|v| cb.contains(v)) else { continue };
            let corner = target.vertices().binary_search_by_key(&shared, |v| v.id).map(|v| target.point(v as Ix)).unwrap_or(Vec3::ZERO);
            // The end of each width at the corner.
            let end = |k: usize| {
                let base = &sites[k].2;
                usize::from(![base.inner[0], base.outer[0]].iter().any(|&v| target.vertices()[v as usize].id == shared))
            };
            let (ia, oa, ma) = shapes[a].faces(target, &sites[a].2);
            let (ib, ob, mb) = shapes[b].faces(target, &sites[b].2);
            let [ba, bb] = match dims.corner {
                Closing::Open => continue,
                Closing::Miter => {
                    // The plane through where the outer faces meet and where the inner faces do.
                    let l = unit(ma.cross(mb));
                    let meet = |p: Vec3, q: Vec3| solve([ma, mb, l], [p.dot(ma), q.dot(mb), corner.dot(l)]);
                    let (Some(out), Some(inn)) = (meet(oa, ob), meet(ia, ib)) else {
                        return Err(BrepError::Degenerate("flange: walls meeting at a corner are parallel".into()));
                    };
                    let mut mu = unit(l.cross(out - inn));
                    // `a`'s own edge lies on its side of the plane.
                    let middle = (target.point(sites[a].2.inner[0]) + target.point(sites[a].2.inner[1])) * 0.5;
                    if (middle - out).dot(mu) > 0.0 {
                        mu = mu * -1.0;
                    }
                    [Bound { at: out - mu * (0.5 * g), normal: mu }, Bound { at: out + mu * (0.5 * g), normal: mu * -1.0 }]
                }
                Closing::Overlap1 | Closing::Overlap2 => {
                    // The covering wall: the one along the first edge picked, more nearly.
                    let a_along = shapes[a].w.dot(first).abs() >= shapes[b].w.dot(first).abs();
                    let covers = a_along == (dims.corner == Closing::Overlap1);
                    let over = |o: Vec3, m: Vec3| Bound { at: o, normal: m };
                    let under = |i: Vec3, m: Vec3| Bound { at: i - m * g, normal: m };
                    if covers { [over(ob, mb), under(ia, ma)] } else { [under(ib, mb), over(oa, ma)] }
                }
            };
            bounds[a][end(a)] = Some(ba);
            bounds[b][end(b)] = Some(bb);
        }
    }
    if dims.corner == Closing::Miter {
        mitres_in_plane(target, sites, &shapes, g, &mut bounds);
    }
    // A wall of a flange made before beside an end's corner (D229): the new wall goes to its inner
    // face, the gap short of it; that wall stays as it is.
    // In a mitre, a wall of another angle goes to meet it, and it the new wall (D238).
    for (site, ((.., base), ends)) in sites.iter().zip(&mut bounds).enumerate() {
        for (s, bound) in ends.iter_mut().enumerate() {
            if bound.is_some() || base.joins[s].is_some() {
                continue;
            }
            if let Some(x) = base.beside[s]
                && let Some((at, n)) = wall_beside(target, x, base, s)
            {
                // Only a new wall less steep than the one made before: a wall stands on the sheet as
                // a sheet's own strip does (a profile's wall beside a tab), and those stay as made.
                let lean = |normal: Vec3| normal.dot(unit(base.up)).abs();
                let size = at.to_array().iter().fold(1.0, |m: f64, x| m.max(x.abs()));
                let difference = lean(shapes[site].inner_normal) - lean(n);
                if dims.corner == Closing::Miter
                    && difference > 0.0
                    && !within_rounding(difference, size)
                    && let Some(wall) = OldWall::of(target, x, n).filter(|w| same_corner(target, base.inner[s], w.side[0]))
                {
                    meetings.push(Meeting { site, end: s, side: unit(plane_normal(target, x)), wall, inner: at, normal: n, gap: g });
                    continue;
                }
                *bound = Some(Bound { at: at + n * g, normal: n * -1.0 });
            }
        }
    }
    Ok((bounds, meetings))
}

fn plane_normal(target: &Body, x: Ix) -> Vec3 {
    target.faces()[x as usize].surface.plane().map_or(Vec3::ZERO, |p| p.normal)
}

/// Whether a new flange's corner `v` and an old wall's foot `foot` are the two ends of that wall's
/// bend's side: the two walls stand on one sheet, at one of its corners.
fn same_corner(target: &Body, v: Ix, foot: TopoId) -> bool {
    let id = target.vertices()[v as usize].id;
    (0..target.faces().len() as Ix).filter(|&f| matches!(target.faces()[f as usize].surface, Surface::Cylinder(_))).any(|f| {
        let spec = target.face_spec(f);
        spec.loops.iter().any(|l| l.contains(&id) && l.contains(&foot))
    })
}

/// The side of a wall of a flange made before: the vertices along it as faces run it, the foot and
/// top of its inner face, the top and foot of its outer face.
#[derive(Clone, Copy)]
struct OldWall {
    side: [TopoId; 4],
}

impl OldWall {
    /// The wall whose side lies in face `x`, its inner face's normal `n`.
    fn of(target: &Body, x: Ix, n: Vec3) -> Option<Self> {
        let he = |h: Ix| target.half_edges()[h as usize];
        let across = |h: Ix| target.loops()[he(he(h).twin).loop_ix as usize].face;
        let plane = |f: Ix| target.faces()[f as usize].surface.plane().copied();
        let facing = |f: Ix, way: Vec3| plane(f).is_some_and(|p| parallel(p.normal, way) && p.normal.dot(way) > 0.0);
        for l in target.face_loops(x) {
            let edges: Vec<Ix> = target.loop_half_edges(l).collect();
            let m = edges.len();
            for k in 0..m {
                let (a, b, c) = (edges[k], edges[(k + 1) % m], edges[(k + 2) % m]);
                let id = |h: Ix| target.vertices()[he(h).origin as usize].id;
                let end = id(edges[(k + 3) % m]);
                // Along one face of the wall, across its top, back along the other.
                if facing(across(a), n) && facing(across(c), n * -1.0) && plane(across(b)).is_some() {
                    return Some(Self { side: [id(a), id(b), id(c), end] });
                }
                if facing(across(c), n) && facing(across(a), n * -1.0) && plane(across(b)).is_some() {
                    return Some(Self { side: [end, id(c), id(b), id(a)] });
                }
            }
        }
        None
    }
}

/// A new wall's end `end` meeting a wall of another angle made before it (D238).
struct Meeting {
    site: usize,
    end: usize,
    /// The way past the old wall's side, the face it lies in turned outward.
    side: Vec3,
    wall: OldWall,
    /// A point of the old wall's inner face, and that face's outward normal.
    inner: Vec3,
    normal: Vec3,
    gap: f64,
}

/// Walls of `dims` at corners `meetings`, on `body` the new walls were just grown on (made from
/// `sites` of `target`, IDs by `feature`), brought to meet along the line where their planes cross:
/// the old wall, the steeper, to the new one's outer face, the new one the gap short of its inner
/// face. Each goes up as its own: past the top of the lower, the higher goes straight on; with
/// `dims.level` the lower goes up to it first.
fn meet_walls(
    feature: TopoId,
    target: &Body,
    mut body: Body,
    sites: &[(TopoId, [TopoId; 4], Base)],
    meetings: &[Meeting],
    dims: FlangeDims,
) -> Result<Body, BrepError> {
    let vertex = |b: &Body, v: TopoId| {
        b.vertices()
            .binary_search_by_key(&v, |x| x.id)
            .map(|k| b.point(k as Ix))
            .map_err(|_| BrepError::Invalid("flange: a wall's corner lost".into()))
    };
    let new_side = |site: usize, end: usize| {
        let id = |k: u64| TopoId::derive("flange.v").id(feature).id(sites[site].2.key).index(k).finish();
        let k = 2 * end as u64;
        [id(k), id(k + 1), id(k + 5), id(k + 4)]
    };
    if dims.level {
        // Each wall goes up once, to the highest of the walls it meets: by its top face.
        let mut lifts: Vec<(TopoId, [TopoId; 4], Vec3, f64)> = Vec::new();
        for m in meetings {
            let (u, sides) = (unit(sites[m.site].2.up), [new_side(m.site, m.end), m.wall.side]);
            let high = |b: &Body, s: [TopoId; 4]| Ok::<_, BrepError>(vertex(b, s[1])?.dot(u).max(vertex(b, s[2])?.dot(u)));
            let highest = high(&body, sides[0])?.max(high(&body, sides[1])?);
            for side in sides {
                let top = top_face(&body, side)?;
                match lifts.iter_mut().find(|l| l.0 == top) {
                    Some(l) => l.3 = l.3.max(highest),
                    None => lifts.push((top, side, u, highest)),
                }
            }
        }
        for (_, side, u, high) in lifts {
            body = raised(&body, side, u, high)?;
        }
    }
    for m in meetings {
        let (.., base) = &sites[m.site];
        let shape = Shape::of(target, base, dims)?;
        let (_, outer, out_normal) = shape.faces(target, base);
        let u = unit(base.up);
        let (wall_in, new_side_ids) = (m.wall.side, new_side(m.site, m.end));
        let top = |b: &Body, s: [TopoId; 4]| Ok::<_, BrepError>(vertex(b, s[1])?.dot(u).max(vertex(b, s[2])?.dot(u)));
        let (top_new, top_old) = (top(&body, new_side_ids)?, top(&body, wall_in)?);
        let for_new = Bound { at: m.inner + m.normal * m.gap, normal: m.normal * -1.0 };
        let for_old = Bound { at: outer, normal: out_normal };
        let past = if m.end == 0 { shape.w * -1.0 } else { shape.w };
        let lower = top_new.min(top_old);
        let stop = |own: f64| (own > lower).then_some((u, lower));
        body = reached(feature, &body, new_side_ids, past, for_new, stop(top_new))?;
        body = reached(feature, &body, wall_in, m.side, for_old, stop(top_old))?;
    }
    Ok(body)
}

/// The face a wall's top is, of its side `side` (as [`reached`] has it): across the thickness at its
/// top, and not the side itself.
fn top_face(body: &Body, side: [TopoId; 4]) -> Result<TopoId, BrepError> {
    let [ji, ki, qo, _] = side;
    let found = (0..body.faces().len() as Ix).map(|f| body.face_spec(f)).find(|spec| {
        spec.loops.iter().any(|l| {
            let n = l.len();
            !l.contains(&ji) && (0..n).any(|k| (l[k], l[(k + 1) % n]) == (ki, qo) || (l[k], l[(k + 1) % n]) == (qo, ki))
        })
    });
    found.map(|spec| spec.id).ok_or_else(|| BrepError::Invalid("flange: a wall's top lost".into()))
}

/// `body` with the wall of side `side` gone up along itself until its top is at `high` along `up`;
/// a wall at that height already, or not going up, as it is.
fn raised(body: &Body, side: [TopoId; 4], up: Vec3, high: f64) -> Result<Body, BrepError> {
    let top = top_face(body, side)?;
    let f = body.faces().binary_search_by_key(&top, |x| x.id).map_err(|_| BrepError::Invalid("flange: a wall's top lost".into()))? as Ix;
    let corners: Vec<TopoId> = body.face_spec(f).loops.concat();
    let at = |v: TopoId| {
        body.vertices()
            .binary_search_by_key(&v, |x| x.id)
            .map(|k| body.point(k as Ix))
            .map_err(|_| BrepError::Invalid("flange: a wall's corner lost".into()))
    };
    let along = unit(at(side[1])? - at(side[0])?);
    let rise = along.dot(up);
    let height = corners.iter().map(|&c| at(c).map(|p| p.dot(up))).try_fold(f64::NEG_INFINITY, |m, h| h.map(|h| m.max(h)))?;
    if rise <= 0.0 || high <= height {
        return Ok(body.clone());
    }
    let d = (high - height) / rise;
    let vertices: Vec<Vertex> =
        body.vertices().iter().map(|x| if corners.contains(&x.id) { Vertex { id: x.id, point: x.point + along * d } } else { *x }).collect();
    let faces: Vec<FaceSpec> = (0..body.faces().len() as Ix)
        .map(|k| {
            let mut spec = body.face_spec(k);
            if k == f
                && let Surface::Plane(p) = &mut spec.surface
            {
                p.origin = p.origin + along * d;
            }
            spec
        })
        .collect();
    build_with_curves(vertices, faces, body.curve_specs())
}

/// `body` with the side `side` of a wall (the foot and top of its inner face, the top and foot of
/// its outer) gone along `past`, the way out of the wall square to the side, to plane `to`: both
/// faces end alike, where the first meets it. Above `stop` (`up`, a height along it) straight on,
/// from where it got to there. As [`grow`] has it: the bend stays, a step across the thickness
/// between its end and the wall's foot.
fn reached(feature: TopoId, body: &Body, side: [TopoId; 4], past: Vec3, to: Bound, stop: Option<(Vec3, f64)>) -> Result<Body, BrepError> {
    let [ji, ki, qo, po] = side;
    let index = |v: TopoId| body.vertices().binary_search_by_key(&v, |x| x.id).map_err(|_| BrepError::Invalid("flange: a wall's corner lost".into()));
    let at = |v: TopoId| index(v).map(|k| body.point(k as Ix));
    let (pi, pk, pq, pp) = (at(ji)?, at(ki)?, at(qo)?, at(po)?);
    let d = past.dot(to.normal);
    if d == 0.0 {
        return Err(BrepError::Degenerate("flange: walls meeting at a corner run side by side".into()));
    }
    let reach = |p: Vec3| (to.at - p).dot(to.normal) / d;
    let (foot, tip) = (reach(pi).min(reach(pp)), reach(pk).min(reach(pq)));
    // Where it stops following the plane: as a part of the way up.
    let part = stop.map_or(1.0, |(up, high)| ((high - pi.dot(up)) / (pk - pi).dot(up)).clamp(0.0, 1.0));
    let turn = foot + (tip - foot) * part;
    let size = [pi, pk, to.at].iter().flat_map(|p| p.to_array()).fold(0.0, |m: f64, x| m.max(x.abs()));
    let foot = if within_rounding(foot, size) { 0.0 } else { foot };
    let id = |tag: &str, k: u64| TopoId::derive(tag).id(feature).id(ji).index(k).finish();
    let (fi, fo) = if foot == 0.0 { (ji, po) } else { (id("flange.meet.v", 0), id("flange.meet.v", 1)) };
    let bent = part < 1.0;
    let (gi, go) = (id("flange.meet.v", 2), id("flange.meet.v", 3));
    let (ti, to_) = (id("flange.meet.v", 4), id("flange.meet.v", 5));
    let mut vertices: Vec<Vertex> = body.vertices().iter().copied().filter(|v| v.id != ki && v.id != qo).collect();
    if foot != 0.0 {
        vertices.push(Vertex { id: fi, point: pi + past * foot });
        vertices.push(Vertex { id: fo, point: pp + past * foot });
    }
    if bent {
        vertices.push(Vertex { id: gi, point: pi + (pk - pi) * part + past * turn });
        vertices.push(Vertex { id: go, point: pp + (pq - pp) * part + past * turn });
    }
    vertices.push(Vertex { id: ti, point: pk + past * turn });
    vertices.push(Vertex { id: to_, point: pq + past * turn });
    let point = |v: TopoId| vertices.iter().find(|x| x.id == v).map_or(Vec3::ZERO, |x| x.point);
    let has_edge =
        |l: &[TopoId], a: TopoId, b: TopoId| (0..l.len()).find(|&k| (l[k], l[(k + 1) % l.len()]) == (a, b) || (l[k], l[(k + 1) % l.len()]) == (b, a));
    // Run from `a` to `b` in place of edge `a`-`b`, whichever way the loop goes along it.
    let splice = |l: &mut Vec<TopoId>, a: TopoId, b: TopoId, run: &[TopoId]| {
        let Some(k) = has_edge(l, a, b) else { return false };
        let forward = l[k] == a;
        let at = k + 1;
        let list: Vec<TopoId> = if forward { run.to_vec() } else { run.iter().rev().copied().collect() };
        for (j, v) in list.into_iter().enumerate() {
            l.insert(at + j, v);
        }
        true
    };
    let inner_run: Vec<TopoId> = [(foot != 0.0).then_some(fi), bent.then_some(gi)].into_iter().flatten().collect();
    let outer_run: Vec<TopoId> = [(foot != 0.0).then_some(fo), bent.then_some(go)].into_iter().flatten().collect();
    let short = foot < 0.0;
    let mut faces = Vec::with_capacity(body.faces().len() + 3);
    let mut found = [false; 3];
    for f in 0..body.faces().len() as Ix {
        let mut spec = body.face_spec(f);
        for l in &mut spec.loops {
            let all = l.contains(&ji) && l.contains(&ki) && l.contains(&qo) && l.contains(&po);
            if all {
                // The side keeps what lies under the wall: its foot, straight across.
                l.retain(|v| *v != ki && *v != qo);
                found[0] = true;
                continue;
            }
            if splice(l, ji, ki, &inner_run) {
                found[1] = true;
            }
            if splice(l, po, qo, &outer_run) {
                found[2] = true;
            }
            for v in l.iter_mut() {
                if *v == ki {
                    *v = ti;
                } else if *v == qo {
                    *v = to_;
                }
            }
            if short {
                // The wall's foot short of the bend's end: its face starts there, the bare rest of
                // the bend's end is the step's.
                let on_wall = l.contains(&fi) || l.contains(&fo);
                if on_wall {
                    l.retain(|v| *v != ji && *v != po);
                } else {
                    for (a, f) in [(ji, fi), (po, fo)] {
                        if let Some(k) = l.iter().position(|v| *v == a) {
                            let n = l.len();
                            let (prev, next) = (l[(k + n - 1) % n], l[(k + 1) % n]);
                            let along_end = |o: TopoId| o != a && point(o) != Vec3::ZERO && unit(point(o) - point(a)).dot(past).abs() > 0.999_999;
                            if along_end(next) {
                                l.insert(k + 1, f);
                            } else if along_end(prev) {
                                l.insert(k, f);
                            }
                        }
                    }
                }
            }
        }
        faces.push(spec);
    }
    if found != [true; 3] {
        return Err(BrepError::Invalid("flange: a wall's side is not as made".into()));
    }
    let plane = |origin: TopoId, normal: Vec3| Surface::Plane(Plane { origin: point(origin), normal });
    let oriented = |mut ids: Vec<TopoId>, outward: Vec3| -> Vec<TopoId> {
        ids.dedup();
        let p: Vec<Vec3> = ids.iter().map(|&v| point(v)).collect();
        let normal = (0..p.len()).fold(Vec3::ZERO, |s, k| s + p[k].cross(p[(k + 1) % p.len()]));
        if normal.dot(outward) < 0.0 {
            ids.reverse();
        }
        ids
    };
    let new_face = |tag: &str, k: u64, surface: Surface, ids: Vec<TopoId>| FaceSpec { id: id(tag, k), surface, loops: vec![ids] };
    let up_wall = unit(pk - pi);
    if foot != 0.0 {
        let facing = if short { up_wall } else { up_wall * -1.0 };
        faces.push(new_face("flange.meet.step", 0, plane(ji, facing), oriented(vec![ji, fi, fo, po], facing)));
    }
    let across = pp - pi;
    let square = |a: TopoId, b: TopoId| {
        let n = unit((point(b) - point(a)).cross(across));
        if n.dot(past) < 0.0 { n * -1.0 } else { n }
    };
    if bent {
        let n = square(fi, gi);
        faces.push(new_face("flange.meet.bound", 0, plane(fi, n), oriented(vec![fi, gi, go, fo], n)));
        let n = square(gi, ti);
        faces.push(new_face("flange.meet.bound", 1, plane(gi, n), oriented(vec![gi, ti, to_, go], n)));
    } else {
        let n = square(fi, ti);
        faces.push(new_face("flange.meet.bound", 0, plane(fi, n), oriented(vec![fi, ti, to_, fo], n)));
    }
    build_with_curves(vertices, faces, body.curve_specs())
}

/// Mitres between walls of `sites` lying in one plane (rims on a tray's walls, D233): they share no
/// vertex, and are neighbours by geometry. Two walls not parallel meet where the lines of their
/// feet do, at the end of each nearer to it; each end takes its nearest neighbour. The mitre runs
/// through where their feet meet and where their free edges do, square to the plane, `g` apart.
fn mitres_in_plane(target: &Body, sites: &[(TopoId, [TopoId; 4], Base)], shapes: &[Shape], g: f64, bounds: &mut [[Option<Bound>; 2]]) {
    let feet = |k: usize| sites[k].2.inner.map(|v| shapes[k].turned(target.point(v)));
    let sides = crate::unfold::side_faces(target).unwrap_or_default();
    // An end of a narrowed flange with the rest of its end beside it stays where it is: it is no
    // corner of the sheet. The side face over a bend beside it, as beside a whole wall, is.
    let free_end = |k: usize, s: usize| {
        let base = &sites[k].2;
        !base.end
            || base.beside[s]
                .is_none_or(|x| target.faces()[x as usize].surface != target.faces()[base.gone[0] as usize].surface || side_face(target, x, &sides))
    };
    // How far from the corner, the two walls and their ends there, the plane each goes to.
    type Corner = (f64, [(usize, usize); 2], [Bound; 2]);
    let mut found: Vec<Corner> = Vec::new();
    for a in 0..sites.len() {
        for b in a + 1..sites.len() {
            let ([a0, a1], [b0, b1]) = (feet(a), feet(b));
            let (sa, sb) = (&shapes[a], &shapes[b]);
            let n = sa.inner_normal;
            let size = [a0, a1, b0, b1].iter().flat_map(|p| p.to_array()).fold(1.0, |m: f64, x| m.max(x.abs()));
            let one_plane = nearly_parallel(n, sb.inner_normal) && within_rounding((b0 - a0).dot(n), size);
            if !one_plane || nearly_parallel(sa.w, sb.w) {
                continue;
            }
            let (na, nb) = (n.cross(sa.w), n.cross(sb.w));
            let meet = |p: Vec3, q: Vec3| solve([n, na, nb], [p.dot(n), p.dot(na), q.dot(nb)]);
            let (Some(foot), Some(free)) = (meet(a0, b0), meet(a0 + sa.along * sa.wall, b0 + sb.along * sb.wall)) else { continue };
            let nearer = |[p, q]: [Vec3; 2]| {
                let (dp, dq) = (foot - p, foot - q);
                if dq.dot(dq) < dp.dot(dp) { (1, dq.dot(dq)) } else { (0, dp.dot(dp)) }
            };
            let ((ea, da), (eb, db)) = (nearer([a0, a1]), nearer([b0, b1]));
            if !free_end(a, ea) || !free_end(b, eb) {
                continue;
            }
            let mut mu = unit(n.cross(free - foot));
            // `a`'s foot lies on its side of the plane.
            if ((a0 + a1) * 0.5 - foot).dot(mu) > 0.0 {
                mu = mu * -1.0;
            }
            let at = [Bound { at: free - mu * (0.5 * g), normal: mu }, Bound { at: free + mu * (0.5 * g), normal: mu * -1.0 }];
            found.push((da.max(db), [(a, ea), (b, eb)], at));
        }
    }
    found.sort_by(|x, y| x.0.total_cmp(&y.0));
    for (_, [(a, ea), (b, eb)], [ba, bb]) in found {
        if bounds[a][ea].is_none() && bounds[b][eb].is_none() {
            bounds[a][ea] = Some(ba);
            bounds[b][eb] = Some(bb);
        }
    }
}

/// The inner face of the wall of a flange whose side is face `x`, beyond the end `s` of the
/// width of what `base` stands on: a point of it and its outward normal, back toward that end.
/// Of the planes beside `x`, a wall's two faces face away from each other; the nearest such inner
/// face; none when there is none.
fn wall_beside(target: &Body, x: Ix, base: &Base, s: usize) -> Option<(Vec3, Vec3)> {
    let he = |h: Ix| target.half_edges()[h as usize];
    let Surface::Plane(side) = target.faces()[x as usize].surface else { return None };
    let planes: Vec<Plane> = target
        .face_loops(x)
        .flat_map(|l| target.loop_half_edges(l))
        .filter_map(|h| match target.faces()[target.loops()[he(he(h).twin).loop_ix as usize].face as usize].surface {
            Surface::Plane(p) if !parallel(p.normal, side.normal) => Some(p),
            _ => None,
        })
        .collect();
    // From the corner on, past the end: the inner face faces back toward it.
    let corner = target.point(base.inner[s]);
    let w = unit(target.point(base.inner[1]) - target.point(base.inner[0]));
    let past = if s == 0 { w * -1.0 } else { w };
    planes
        .iter()
        .filter(|p| planes.iter().any(|q| parallel(q.normal, p.normal) && q.normal.dot(p.normal) < 0.0))
        .filter_map(|p| {
            let n = unit(p.normal);
            let gap = (corner - p.origin).dot(n);
            (n.dot(past) < 0.0 && gap > 0.0).then_some((gap, p.origin, n))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, at, n)| (at, n))
}

/// The point on the planes `x · rows[k] = rhs[k]`; none when they share no single point.
fn solve(rows: [Vec3; 3], rhs: [f64; 3]) -> Option<Vec3> {
    let [a, b, c] = rows;
    let det = a.dot(b.cross(c));
    if det == 0.0 || !det.is_finite() {
        return None;
    }
    Some((b.cross(c) * rhs[0] + c.cross(a) * rhs[1] + a.cross(b) * rhs[2]) * (1.0 / det))
}

/// Whether flanges `a` and `b` of `target` meet at a convex corner: `b`'s far corner lies on the
/// sheet's side of `a`'s end, the side away from where `a` leaves the sheet.
fn convex_corner(target: &Body, a: &Base, b: &Base) -> bool {
    let p = |v: Ix| target.point(v);
    let plane = (p(a.inner[0]), p(a.inner[1]), p(a.outer[0]));
    let side = |q: Vec3| orient3d_coords(plane.0, plane.1, plane.2, q);
    let shared = |v: Ix| [a.inner, a.outer].iter().flatten().any(|&w| w == v);
    let far = [b.inner, b.outer].into_iter().flatten().find(|&v| !shared(v));
    far.map(|v| side(p(v))).is_some_and(|s| s != Sign::Zero && s != side(plane.0 + a.out))
}

/// The end whose long edge is `e`: the face, `e`'s half-edge on it, and its two long half-edges.
fn end_by_edge(target: &Body, e: TopoId) -> Result<(Ix, Ix, [Ix; 2]), BrepError> {
    let he = |h: Ix| target.half_edges()[h as usize];
    let face_of = |h: Ix| target.loops()[he(h).loop_ix as usize].face;
    let k = target.edges().binary_search_by_key(&e, |x| x.id).map_err(|_| BrepError::LostReference(format!("edge {e:?} is not in the body")))?;
    let h = target.edges()[k].half;
    // Across the thickness: a face of the sheet's sides (a rectangular plate's) is no end.
    let sides = crate::unfold::side_faces(target).unwrap_or_default();
    [h, he(h).twin]
        .into_iter()
        .filter(|&g| !sides.contains(&face_of(g)))
        .find_map(|g| end_of(target, face_of(g)).filter(|(long, _)| long.contains(&g)).map(|(long, _)| (face_of(g), g, long)))
        .ok_or_else(|| BrepError::Unsupported("flange: a width on a wall's edge along the sheet's side comes later".into()))
}

/// `target` with the end `end_id` divided across at the flange's width `width`: a
/// piece at each end (where the width leaves one) and the middle, which keeps the end's ID; with
/// `notch`, a bend relief cut into the sheet beside each end of the middle that is not the edge's
/// end; with `flush` (the bend's radius and angle), the middle set back into the sheet so that
/// the flange's outer faces meet the sheet's at the edge (D229, the bend flush), the reliefs from
/// there on.
fn narrowed(
    feature: TopoId,
    target: &Body,
    end_id: TopoId,
    width: Width,
    notch: Option<Notch>,
    flush: Option<(f64, f64)>,
) -> Result<Body, BrepError> {
    let he = |h: Ix| target.half_edges()[h as usize];
    let face_of = |h: Ix| target.loops()[he(h).loop_ix as usize].face;
    let f =
        target.faces().binary_search_by_key(&end_id, |x| x.id).map_err(|_| BrepError::LostReference(format!("end {end_id:?} is not in the body")))?
            as Ix;
    let ([l0, l1], _) = end_of(target, f).ok_or_else(|| BrepError::Unsupported("flange: a width on what is no end of the sheet".into()))?;
    if target.edge_curve(&target.edges()[he(l0).edge as usize]).is_some() || target.edge_curve(&target.edges()[he(l1).edge as usize]).is_some() {
        return Err(BrepError::Unsupported("flange: a width on a curved end".into()));
    }
    let Surface::Plane(end) = target.faces()[f as usize].surface else {
        return Err(BrepError::Unsupported("flange: a width on a curved end".into()));
    };
    let id = |v: Ix| target.vertices()[v as usize].id;
    // Round the end: A0 → A1 along one long edge, C0 → C1 back along the other; C1 across from A0.
    let (a0, a1) = (he(l0).origin, he(target.next(l0)).origin);
    let (c0, c1) = (he(l1).origin, he(target.next(l1)).origin);
    let length = (target.point(a1) - target.point(a0)).dot(target.point(a1) - target.point(a0)).sqrt();
    let (sa, sb) = width.span(length)?;
    // The edge's start: its end with the lower vertex ID; along A0 → A1 from A0.
    let (sa, sb) = if id(a0) < id(a1) { (sa, sb) } else { (length - sb, length - sa) };
    let u = (target.point(a1) - target.point(a0)) * (1.0 / length);
    // Into the sheet, square to the end.
    let inward = unit(end.normal) * -1.0;
    let (low, high) = (sa > 0.0, sb < length);
    let across = target.point(c1) - target.point(a0) - u * (target.point(c1) - target.point(a0)).dot(u);
    let t = across.dot(across).sqrt();
    // Flush: back by where the outer faces of the sheet and the flange meet, `(r + t)·tan(a/2)`
    // (at a right angle exactly `r + t`).
    let recess = flush.map_or(0.0, |(r, a)| flush_recess(r, t, a));
    // Flush and narrower than its edge, the bend would sit against the sheet's rest beside it:
    // only a relief makes room (as bending it does).
    if recess > 0.0 && notch.is_none() && (low || high) {
        return Err(BrepError::Unsupported("a flush flange narrower than its edge takes a bend relief".into()));
    }
    if let Some(n) = notch {
        if !(n.width > 0.0 && n.depth > 0.0 && n.width.is_finite() && n.depth.is_finite()) || (n.round && n.depth < 0.5 * n.width) {
            return Err(BrepError::Degenerate(format!("a bend relief {} wide and {} deep", n.width, n.depth)));
        }
        if (low && sa - n.width <= 0.0) || (high && sb + n.width >= length) {
            return Err(BrepError::Degenerate("a bend relief reaches the edge's end: offset the flange further".into()));
        }
    }
    let mut vertices = target.vertices().to_vec();
    let key = target.faces()[f as usize].id;
    // A new vertex `k` at `point`; the point `s` along the edge from `from`, `deep` into the sheet.
    let mut put = |k: u64, point: Vec3| -> TopoId {
        let v = TopoId::derive("flange.width").id(feature).id(key).index(k).finish();
        vertices.push(Vertex { id: v, point });
        v
    };
    let pos = |from: Ix, s: f64, deep: f64| target.point(from) + u * s + inward * deep;
    // On A0 → A1 at `s`, and across on C0 → C1 (from C1, across from A0), set back by `recess`.
    // At the edge's end, flush, the sheet's corner moves: where the faces beside it meet the
    // set-back end.
    let plane_of = |x: Ix| match target.faces()[x as usize].surface {
        Surface::Plane(p) => Ok((unit(p.normal), p.origin)),
        _ => Err(BrepError::Unsupported("flange: a flush bend beside a curved face".into())),
    };
    let set_back = (target.point(a0) + inward * recess).dot(unit(end.normal));
    let (top, bottom) = (plane_of(face_of(he(l0).twin))?, plane_of(face_of(he(l1).twin))?);
    let corner = |side: Ix, sheet: (Vec3, Vec3)| -> Result<Vec3, BrepError> {
        let side = plane_of(side)?;
        solve([sheet.0, side.0, unit(end.normal)], [sheet.1.dot(sheet.0), side.1.dot(side.0), set_back])
            .ok_or_else(|| BrepError::Degenerate("flange: the sheet's side runs along the end".into()))
    };
    let (side_a, side_b) = (face_of(he(target.next(l1)).twin), face_of(he(target.next(l0)).twin));
    let mut moved: Vec<(TopoId, TopoId)> = Vec::new();
    let mut ends = |k: u64, inner: bool, s: f64, (v, w): (Ix, Ix), side: Ix| -> Result<[TopoId; 2], BrepError> {
        if inner {
            return Ok([put(k, pos(a0, s, recess)), put(k + 1, pos(c1, s, recess))]);
        }
        if recess == 0.0 {
            return Ok([id(v), id(w)]);
        }
        let ids = [put(k, corner(side, top)?), put(k + 1, corner(side, bottom)?)];
        moved.extend([(id(v), ids[0]), (id(w), ids[1])]);
        Ok(ids)
    };
    let [pa, qa] = ends(0, low, sa, (a0, c1), side_a)?;
    let [pb, qb] = ends(2, high, sb, (a1, c0), side_b)?;
    // Each relief: on both lines, its corner on the edge away from the flange, its two corners
    // deep (the side at the flange, then away; round: the arc's ends); its depth from the bend
    // line, which a flush bend sets back.
    let deep = recess + notch.map_or(0.0, |n| if n.round { n.depth - 0.5 * n.width } else { n.depth });
    let mut relief = |k: u64, s_near: f64, s_far: f64| -> [[TopoId; 3]; 2] {
        [(a0, 0), (c1, 1)].map(|(from, l)| {
            let k = 10 + 6 * k + 3 * l;
            [put(k, pos(from, s_far, 0.0)), put(k + 1, pos(from, s_near, deep)), put(k + 2, pos(from, s_far, deep))]
        })
    };
    let w = notch.map_or(0.0, |n| n.width);
    let lows = (notch.is_some() && low).then(|| relief(0, sa, sa - w));
    let highs = (notch.is_some() && high).then(|| relief(1, sb, sb + w));
    let mut faces: Vec<FaceSpec> = Vec::new();
    let surface = target.faces()[f as usize].surface;
    let piece = |n: u64| TopoId::derive("sheet.divided").id(key).index(n).finish();
    if low {
        let (p, q) = lows.map_or((pa, qa), |[p, q]| (p[0], q[0]));
        faces.push(FaceSpec { id: piece(0), surface, loops: vec![vec![id(a0), p, q, id(c1)]] });
    }
    let middle = if recess > 0.0 {
        Surface::Plane(Plane { origin: vertices.iter().find(|x| x.id == pa).map_or(end.origin, |x| x.point), normal: end.normal })
    } else {
        surface
    };
    faces.push(FaceSpec { id: key, surface: middle, loops: vec![vec![pa, pb, qb, qa]] });
    if high {
        let (p, q) = highs.map_or((pb, qb), |[p, q]| (p[0], q[0]));
        faces.push(FaceSpec { id: piece(1), surface, loops: vec![vec![p, id(a1), id(c0), q]] });
    }
    // The faces beside the long edges run them the other way: the new vertices in between.
    let (across0, across1) = (face_of(he(l0).twin), face_of(he(l1).twin));
    let inserted = |x: Ix, from: TopoId, to: TopoId, run: &[TopoId]| -> FaceSpec {
        let mut spec = target.face_spec(x);
        for l in &mut spec.loops {
            let n = l.len();
            if let Some(k) = (0..n).find(|&k| (l[k], l[(k + 1) % n]) == (from, to)) {
                for (j, v) in run.iter().enumerate() {
                    l.insert(k + 1 + j, *v);
                }
            }
        }
        spec
    };
    // Along A1 → A0 (down `s`): the high relief from its far side in, the middle, the low one out.
    let mut run0: Vec<TopoId> = Vec::new();
    if high {
        run0.extend(highs.map_or(vec![], |[p, _]| vec![p[0], p[2], p[1]]));
        run0.push(pb);
    }
    if low {
        run0.push(pa);
        run0.extend(lows.map_or(vec![], |[p, _]| vec![p[1], p[2], p[0]]));
    }
    // Along C1 → C0 (up `s`): the low relief in, the middle, the high one out.
    let mut run1: Vec<TopoId> = Vec::new();
    if low {
        run1.extend(lows.map_or(vec![], |[_, q]| vec![q[0], q[2], q[1]]));
        run1.push(qa);
    }
    if high {
        run1.push(qb);
        run1.extend(highs.map_or(vec![], |[_, q]| vec![q[1], q[2], q[0]]));
    }
    faces.push(inserted(across0, id(a1), id(a0), &run0));
    faces.push(inserted(across1, id(c1), id(c0), &run1));
    let mut curves = target.curve_specs();
    // The reliefs' walls: the side away from the flange, the bottom, the side at it.
    let point = |v: TopoId| vertices.iter().find(|x| x.id == v).map_or(Vec3::ZERO, |x| x.point);
    let across = unit(across);
    for (k, (cut, near, toward)) in [(lows, (pa, qa), 1.0), (highs, (pb, qb), -1.0)].into_iter().enumerate() {
        let (Some([p, q]), Some(n)) = (cut, notch) else { continue };
        let face = |tag: &str, surface: Surface, ids: Vec<TopoId>, outward: Vec3| -> FaceSpec {
            let pts: Vec<Vec3> = ids.iter().map(|&v| point(v)).collect();
            let normal = (0..pts.len()).fold(Vec3::ZERO, |s, i| s + pts[i].cross(pts[(i + 1) % pts.len()]));
            let ids = if normal.dot(outward) < 0.0 { ids.into_iter().rev().collect() } else { ids };
            FaceSpec { id: TopoId::derive(tag).id(feature).id(key).index(k as u64).finish(), surface, loops: vec![ids] }
        };
        // Away from the flange `toward` is −u at the low end: the far side faces the slot, +u.
        let far = u * toward;
        faces.push(face("flange.relief.far", Surface::Plane(Plane { origin: point(p[0]), normal: far }), vec![p[0], p[2], q[2], q[0]], far));
        faces.push(face(
            "flange.relief.near",
            Surface::Plane(Plane { origin: point(p[1]), normal: far * -1.0 }),
            vec![p[1], near.0, near.1, q[1]],
            far * -1.0,
        ));
        let up = inward * -1.0;
        let bottom = if n.round {
            // A half circle from the side at the flange to the far side, through the deepest point.
            let c = (point(p[1]) + point(p[2])) * 0.5;
            let axis = unit((point(p[1]) - c).cross(inward));
            for (a, b) in [(p[1], p[2]), (q[1], q[2])] {
                let centre = (point(a) + point(b)) * 0.5;
                curves.push(CurveSpec { from: a, to: b, curve: Curve::Arc(Arc { center: centre, axis, radius: 0.5 * n.width }) });
            }
            Surface::Cylinder(Cylinder { origin: c, axis: across, radius: 0.5 * n.width, convex: false })
        } else {
            Surface::Plane(Plane { origin: point(p[1]), normal: up })
        };
        faces.push(face("flange.relief.bottom", bottom, vec![p[1], p[2], q[2], q[1]], up));
    }
    faces.extend((0..target.faces().len() as Ix).filter(|&x| x != f && x != across0 && x != across1).map(|x| target.face_spec(x)));
    // Flush at the edge's end: the sheet's corner moved, in every face it was a corner of.
    for face in &mut faces {
        for l in &mut face.loops {
            for v in l.iter_mut() {
                if let Some((_, new)) = moved.iter().find(|(old, _)| old == v) {
                    *v = *new;
                }
            }
        }
    }
    vertices.retain(|x| !moved.iter().any(|(old, _)| *old == x.id));
    build_with_curves(vertices, faces, curves)
}

/// What a flange stands on: the edge of the sheet's side it turns toward (`inner`, at the start
/// and end of its width) and the one across the thickness (`outer`), the way it leaves the sheet
/// (`out`), the side it turns to (`up`), the key its IDs come from, the faces it replaces with
/// what stays of them, and at each end of the width the face its side joins, if any.
struct Base {
    key: TopoId,
    inner: [Ix; 2],
    outer: [Ix; 2],
    out: Vec3,
    up: Vec3,
    gone: Vec<Ix>,
    kept: Vec<FaceSpec>,
    joins: [Option<Ix>; 2],
    /// On an end of the sheet (not along a wall).
    end: bool,
    /// The faces beside its width's start and end where a wall of a flange made before may stand:
    /// an end's across its short edges, a side face's strip's the side face itself.
    beside: [Option<Ix>; 2],
}

/// The flange edge `e` of `body` asks for (see [`flanges`]); its sides go into no face of `taken`
/// (other flanges' ends).
fn base(body: &Body, e: TopoId, flip: bool, taken: &BTreeSet<TopoId>) -> Result<Base, BrepError> {
    let unsupported = |m: &str| BrepError::Unsupported(format!("flange: {m}"));
    let he = |h: Ix| body.half_edges()[h as usize];
    let face_of = |h: Ix| body.loops()[he(h).loop_ix as usize].face;
    let k = body.edges().binary_search_by_key(&e, |x| x.id).map_err(|_| BrepError::LostReference(format!("edge {e:?} is not in the body")))?;
    let h = body.edges()[k].half;
    let plane = |x: Ix| match body.faces()[x as usize].surface {
        Surface::Plane(p) => Some(p),
        _ => None,
    };
    let sides = crate::unfold::side_faces(body).unwrap_or_default();
    // An end's long edge: a flange on that end (a face across the thickness, not of the sheet's
    // sides, which a wall is).
    for g in [h, he(h).twin] {
        let f = face_of(g);
        if !sides.contains(&f)
            && let Some((long, short)) = end_of(body, f)
            && long.contains(&g)
        {
            return end_base(body, f, long, short, flip, taken);
        }
    }
    // A wall's edge on the sheet's side face: the strip of that face over the wall.
    let (wall_h, cap_h) = match (sides.contains(&face_of(h)), sides.contains(&face_of(he(h).twin))) {
        (true, false) => (h, he(h).twin),
        (false, true) => (he(h).twin, h),
        _ => return Err(unsupported("it stands on an edge of the sheet: of an end, or of a wall on the sheet's side")),
    };
    let (wall, cap) = (face_of(wall_h), face_of(cap_h));
    let (Some(pw), Some(pc)) = (plane(wall), plane(cap)) else { return Err(unsupported("it stands along a flat wall, on a flat side")) };
    if !side_face(body, cap, &sides) {
        return Err(unsupported("it stands on a wall's edge on the sheet's side face (one along its bends too, no hole)"));
    }
    // The wall's other side: of the sheet's sides along the side face, parallel to it, nearest
    // (a flange's own side, square to its wall, may be parallel too).
    let across = body
        .loop_half_edges(body.faces()[cap as usize].first_loop)
        .filter(|&g| g != cap_h)
        .filter_map(|g| {
            let x = face_of(he(g).twin);
            let p = plane(x)?;
            (x != wall && sides.contains(&x) && nearly_parallel(p.normal, pw.normal)).then(|| (g, (p.origin - pw.origin).dot(unit(pw.normal)).abs()))
        })
        .filter(|(_, d)| *d > 0.0)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(g, _)| g)
        .ok_or_else(|| unsupported("the wall has no other side along the sheet's side face"))?;
    let (a0, a1) = (he(cap_h).origin, he(body.next(cap_h)).origin);
    let (b0, b1) = (he(across).origin, he(body.next(across)).origin);
    // The other side's ends, matched to this one's by nearness along the edge.
    let d = body.point(a1) - body.point(a0);
    let (b0, b1) = if (body.point(b0) - body.point(a0)).dot(d) < (body.point(b1) - body.point(a0)).dot(d) { (b0, b1) } else { (b1, b0) };
    // Inward, the way the walls beside it stand (D229, was outward in D205): toward the side of
    // the wall its bends turn to (the inner, concave one); a wall with no bend, toward the side
    // picked.
    let inward = !smooth_convex(body, wall);
    let toward_wall = inward != flip;
    let (inner, outer) = if toward_wall { ([a1, a0], [b1, b0]) } else { ([b1, b0], [a1, a0]) };
    // The same whichever edge of the wall is picked: its ends in the order of their IDs.
    let id_of = |v: Ix| body.vertices()[v as usize].id;
    let (inner, outer) = if id_of(inner[0]) > id_of(inner[1]) { ([inner[1], inner[0]], [outer[1], outer[0]]) } else { (inner, outer) };
    let up_face = if toward_wall { wall } else { face_of(he(across).twin) };
    let up = unit(plane(up_face).map_or(pw.normal, |p| p.normal));
    // The side face without the strip: its loop cut at the wall's two edges, each piece closed
    // across the thickness; a piece of two vertices is an end of the sheet already there.
    let spec = body.face_spec(cap);
    let l = &spec.loops[0];
    let id = |v: Ix| body.vertices()[v as usize].id;
    let at = |x: Ix, y: Ix| (0..l.len()).find(|&k| (l[k], l[(k + 1) % l.len()]) == (id(x), id(y)));
    let (Some(ka), Some(kb)) = (at(a0, a1), at(he(across).origin, he(body.next(across)).origin)) else {
        return Err(BrepError::Invalid("flange: the side face does not run along the wall".into()));
    };
    let run = |from: usize, to: usize| -> Vec<TopoId> {
        let mut out = vec![l[from % l.len()]];
        let mut k = from % l.len();
        while k != to % l.len() {
            k = (k + 1) % l.len();
            out.push(l[k]);
        }
        out
    };
    let mut kept = Vec::new();
    let mut joins = [None, None];
    let strip = [id(a0), id(a1), id(b0), id(b1)];
    let first = l.iter().find(|v| !strip.contains(v)).copied();
    for piece in [run(ka + 1, kb), run(kb + 1, ka)] {
        if piece.len() == 2 {
            // The sheet's end across the thickness: the flange's side meets it there.
            let (x, y) = (piece[0], piece[1]);
            let g = body.loop_half_edges(body.faces()[cap as usize].first_loop).find(|&g| id(he(g).origin) == x && id(he(body.next(g)).origin) == y);
            if let Some(g) = g {
                let end = face_of(he(g).twin);
                let s = usize::from(x == id(inner[1]) || y == id(inner[1]));
                joins[s] = plane(end).filter(|p| parallel(p.normal, d) && !taken.contains(&body.faces()[end as usize].id)).map(|_| end);
            }
            continue;
        }
        let face = if first.is_some_and(|v| piece.contains(&v)) {
            spec.id
        } else {
            TopoId::derive("sheet.divided").id(spec.id).id(piece.iter().min().copied().unwrap_or(spec.id)).finish()
        };
        kept.push(FaceSpec { id: face, surface: spec.surface, loops: vec![piece] });
    }
    let mut corners = strip;
    corners.sort();
    let key = TopoId::derive("flange.side").id(corners[0]).id(corners[3]).finish();
    Ok(Base { key, inner, outer, out: unit(pc.normal), up, gone: vec![cap], kept, joins, end: false, beside: [Some(cap); 2] })
}

/// Whether face `y` is a side face of the sheet: across its thickness, along its bends too (a cut's
/// wall in one wall is not), one loop. `sides` are the faces of the sheet's two sides.
fn side_face(body: &Body, y: Ix, sides: &BTreeSet<Ix>) -> bool {
    let he = |h: Ix| body.half_edges()[h as usize];
    let face = &body.faces()[y as usize];
    face.loop_count == 1
        && body.loop_half_edges(face.first_loop).any(|h| {
            let x = body.loops()[he(he(h).twin).loop_ix as usize].face;
            sides.contains(&x) && matches!(body.faces()[x as usize].surface, Surface::Cylinder(_))
        })
}

/// Whether face `x` of `body` goes on smoothly into a convex bend: the outer side of the sheet.
fn smooth_convex(body: &Body, x: Ix) -> bool {
    let he = |h: Ix| body.half_edges()[h as usize];
    body.loop_half_edges(body.faces()[x as usize].first_loop).any(|h| {
        let y = body.loops()[he(he(h).twin).loop_ix as usize].face;
        matches!(body.faces()[y as usize].surface, Surface::Cylinder(c) if c.convex)
            && body.faces()[x as usize]
                .surface
                .normal_at(body.point(he(h).origin))
                .dot(body.faces()[y as usize].surface.normal_at(body.point(he(h).origin)))
                > 0.5
    })
}

/// A flange on end face `f`, its long half-edges `long` and short ones `short`: toward the
/// sheet's front side, or the other.
fn end_base(body: &Body, f: Ix, long: [Ix; 2], short: [Ix; 2], flip: bool, taken: &BTreeSet<TopoId>) -> Result<Base, BrepError> {
    let unsupported = |m: &str| BrepError::Unsupported(format!("flange: {m}"));
    let he = |h: Ix| body.half_edges()[h as usize];
    let beside = |h: Ix| body.loops()[he(he(h).twin).loop_ix as usize].face;
    let plane = |x: Ix| match body.faces()[x as usize].surface {
        Surface::Plane(p) => Some(p),
        _ => None,
    };
    let Surface::Plane(end) = body.faces()[f as usize].surface else { return Err(unsupported("it stands on a flat end face")) };
    let front = crate::unfold::sheet_sides(body).and_then(|s| crate::unfold::side_of(body, s[0])).unwrap_or_default();
    let on_front = |x: Ix| front.contains(&x);
    let k = usize::from(!on_front(beside(long[0])) == !flip);
    let (hi, ho) = (long[k], long[1 - k]);
    let up = unit(plane(beside(hi)).ok_or_else(|| unsupported("the sheet's sides at the end are flat"))?.normal);
    let (i0, i1) = (he(hi).origin, he(body.next(hi)).origin);
    // The outer edge runs the other way round the face.
    let (o1, o0) = (he(ho).origin, he(body.next(ho)).origin);
    let w = body.point(i1) - body.point(i0);
    let starts = |h: Ix| he(h).origin == i0 || he(body.next(h)).origin == i0;
    let short = if starts(short[0]) { short } else { [short[1], short[0]] };
    // A side joins the face beside it only at a convex corner, where that face looks away from the
    // edge: at a window's corner it looks back along the edge, across the flange's way.
    let joins = [0, 1].map(|s: usize| {
        let past = if s == 0 { w * -1.0 } else { w };
        Some(beside(short[s]))
            .filter(|&x| plane(x).is_some_and(|p| parallel(p.normal, w) && p.normal.dot(past) > 0.0) && !taken.contains(&body.faces()[x as usize].id))
    });
    Ok(Base {
        key: body.faces()[f as usize].id,
        inner: [i0, i1],
        outer: [o0, o1],
        out: unit(end.normal),
        up,
        gone: vec![f],
        kept: Vec::new(),
        joins,
        end: true,
        beside: short.map(|h| Some(beside(h))),
    })
}

/// The faces of sheet metal `body` a flange may stand on: across the thickness (not on the
/// sheet's two sides), flat, four edges, the long two on parallel flat sides of the sheet. What
/// the window lights up for a flange; the flange itself checks the same.
pub fn flange_ends(body: &Body) -> Vec<TopoId> {
    let Ok(on_sides) = crate::unfold::side_faces(body) else { return Vec::new() };
    (0..body.faces().len() as Ix).filter(|x| !on_sides.contains(x) && end_of(body, *x).is_some()).map(|x| body.faces()[x as usize].id).collect()
}

/// A flange path in the direction of its planar sheet boundary.
#[derive(Debug, PartialEq, Eq)]
pub struct FlangePath {
    pub face: TopoId,
    pub half_edges: Vec<Ix>,
    pub closed: bool,
}

/// Resolve an unordered edge group to one continuous, tangent run on the same side of a sheet.
pub fn flange_path(body: &Body, edges: &[TopoId]) -> Result<FlangePath, BrepError> {
    let sides = crate::unfold::side_faces(body)?;
    let half = |h: Ix| body.half_edges()[h as usize];
    let face = |h: Ix| body.loops()[half(h).loop_ix as usize].face;
    let mut selected = BTreeSet::new();
    let mut loops = BTreeSet::new();
    for &id in edges {
        let index = body.edges().binary_search_by_key(&id, |e| e.id).map_err(|_| BrepError::LostReference(format!("flange path edge `{id:?}`")))?;
        let edge = &body.edges()[index];
        if body.edge_curve(edge).is_some_and(|c| c.arc().is_none()) {
            return Err(BrepError::Unsupported(format!("flange path edge `{id:?}` is neither straight nor circular")));
        }
        let [a, b] = [edge.half, half(edge.half).twin];
        let h = match (sides.contains(&face(a)), sides.contains(&face(b))) {
            (true, false) => a,
            (false, true) => b,
            _ => return Err(BrepError::Degenerate(format!("flange path edge `{id:?}` is not on the sheet boundary"))),
        };
        let on_valid_face = match body.faces()[face(h) as usize].surface {
            Surface::Plane(_) => true,
            Surface::Cylinder(cyl) => body.edge_curve(edge).is_some_and(|c| c.arc().is_some_and(|a| nearly_parallel(a.axis, cyl.axis))),
            _ => false,
        };
        if !on_valid_face {
            return Err(BrepError::Degenerate("flange path edges must lie on one planar sheet boundary".into()));
        }
        if !selected.insert(h) {
            return Err(BrepError::Degenerate(format!("flange path edge `{id:?}` is repeated")));
        }
        loops.insert(half(h).loop_ix);
    }
    let Some(&lp) = loops.first() else {
        return Err(BrepError::Degenerate("flange path is empty".into()));
    };
    let single_loop = loops.len() == 1;
    let (half_edges, closed) = if single_loop {
        let mut starts = body.loop_half_edges(lp).filter_map(|h| {
            let next = body.next(h);
            (!selected.contains(&h) && selected.contains(&next)).then_some(next)
        });
        if let Some(mut h) = starts.next() {
            if starts.next().is_some() {
                return Err(BrepError::Degenerate("flange path has gaps".into()));
            }
            let mut half_edges = Vec::with_capacity(selected.len());
            while selected.contains(&h) {
                half_edges.push(h);
                h = body.next(h);
            }
            (half_edges, false)
        } else {
            if selected.len() != body.loop_half_edges(lp).count() {
                return Err(BrepError::Degenerate("flange path has gaps".into()));
            }
            let mut h = body
                .loop_half_edges(lp)
                .min_by_key(|&h| body.edges()[half(h).edge as usize].id)
                .ok_or_else(|| BrepError::Degenerate("flange path is empty".into()))?;
            let mut half_edges = Vec::with_capacity(selected.len());
            for _ in 0..selected.len() {
                half_edges.push(h);
                h = body.next(h);
            }
            (half_edges, true)
        }
    } else {
        // Multi-face path along one planar rim of a bent sheet (`Plane` walls and `Cylinder` bends
        // on the same connected sheet side).
        let first_h = *selected.first().ok_or_else(|| BrepError::Degenerate("flange path is empty".into()))?;
        let side = crate::unfold::side_of(body, face(first_h)).unwrap_or_default();
        let mut rim_plane: Option<(Vec3, Vec3)> = None;
        let mut outgoing: std::collections::BTreeMap<Ix, Ix> = std::collections::BTreeMap::new();
        let mut incoming: std::collections::BTreeMap<Ix, Ix> = std::collections::BTreeMap::new();
        for &h in &selected {
            if !side.contains(&face(h)) {
                return Err(BrepError::Degenerate("flange path edges must lie on one sheet side".into()));
            }
            let wall = face(half(h).twin);
            let Some(wp) = body.faces()[wall as usize].surface.plane() else {
                return Err(BrepError::Degenerate("flange path edges must lie on one planar sheet boundary".into()));
            };
            let wn = unit(wp.normal);
            let p0 = body.point(half(h).origin);
            let (rim_origin, rim_dir) = match rim_plane {
                None => {
                    rim_plane = Some((p0, wn));
                    (p0, wn)
                }
                Some((ro, rd)) => {
                    let size = p0.to_array().into_iter().chain(ro.to_array()).map(f64::abs).fold(1.0, f64::max);
                    if !nearly_parallel(wn, rd) || wn.dot(rd) <= 0.0 || !within_rounding((p0 - ro).dot(rd).abs(), size) {
                        return Err(BrepError::Degenerate("flange path edges must lie on one planar sheet boundary".into()));
                    }
                    (ro, rd)
                }
            };
            let _ = rim_origin;
            let edge = &body.edges()[half(h).edge as usize];
            let valid_multi = match body.faces()[face(h) as usize].surface {
                Surface::Plane(p) => body.edge_curve(edge).is_none() && unit(p.normal).dot(rim_dir).abs() <= 1e-6,
                Surface::Cylinder(cyl) => {
                    nearly_parallel(cyl.axis, rim_dir)
                        && body.edge_curve(edge).is_some_and(|c| c.arc().is_some_and(|a| nearly_parallel(a.axis, cyl.axis)))
                }
                _ => false,
            };
            if !valid_multi {
                return Err(BrepError::Degenerate("flange path edges must lie on one planar sheet boundary".into()));
            }
            let from_v = half(h).origin;
            let to_v = half(body.next(h)).origin;
            if outgoing.insert(from_v, h).is_some() || incoming.insert(to_v, h).is_some() {
                return Err(BrepError::Degenerate("flange path branches".into()));
            }
        }
        let mut starts = outgoing.keys().copied().filter(|v| !incoming.contains_key(v));
        if let Some(start_v) = starts.next() {
            if starts.next().is_some() {
                return Err(BrepError::Degenerate("flange path has gaps".into()));
            }
            let mut half_edges = Vec::with_capacity(selected.len());
            let mut cur_v = start_v;
            while let Some(&h) = outgoing.get(&cur_v) {
                half_edges.push(h);
                cur_v = half(body.next(h)).origin;
                if half_edges.len() > selected.len() {
                    return Err(BrepError::Degenerate("flange path has a cycle".into()));
                }
            }
            if half_edges.len() != selected.len() {
                return Err(BrepError::Degenerate("flange path has gaps".into()));
            }
            (half_edges, false)
        } else {
            let start_h = selected
                .iter()
                .copied()
                .min_by_key(|&h| body.edges()[half(h).edge as usize].id)
                .ok_or_else(|| BrepError::Degenerate("flange path is empty".into()))?;
            let mut half_edges = Vec::with_capacity(selected.len());
            let mut cur_h = start_h;
            for _ in 0..selected.len() {
                half_edges.push(cur_h);
                let next_v = half(body.next(cur_h)).origin;
                let Some(&next_h) = outgoing.get(&next_v) else {
                    return Err(BrepError::Degenerate("flange path has gaps".into()));
                };
                cur_h = next_h;
            }
            if cur_h != start_h {
                return Err(BrepError::Degenerate("flange path has gaps".into()));
            }
            (half_edges, true)
        }
    };
    let check_tangent = |first_h, second_h| {
        let a = path_direction(body, first_h, true);
        let b = path_direction(body, second_h, false);
        let c = a.cross(b);
        if a.dot(b) <= 0.0 || c.dot(c) > (crate::bent::TANGENT * crate::bent::TANGENT) * a.dot(a) * b.dot(b) {
            let id = body.edges()[half(second_h).edge as usize].id;
            return Err(BrepError::Degenerate(format!("flange path is not tangent at edge `{id:?}`")));
        }
        Ok(())
    };
    for pair in half_edges.windows(2) {
        check_tangent(pair[0], pair[1])?;
    }
    if closed {
        check_tangent(half_edges[half_edges.len() - 1], half_edges[0])?;
    }
    let first_face = face(half_edges[0]);
    Ok(FlangePath { face: body.faces()[first_face as usize].id, half_edges, closed })
}

fn path_direction(body: &Body, h: Ix, at_end: bool) -> Vec3 {
    let half = |h: Ix| body.half_edges()[h as usize];
    let usage = half(h);
    let edge = &body.edges()[usage.edge as usize];
    let from = body.point(usage.origin);
    let to = body.point(half(body.next(h)).origin);
    match body.edge_arc(edge) {
        Some(arc) => {
            let arc = if h == edge.half { arc } else { arc.reversed() };
            arc.axis.cross((if at_end { to } else { from }) - arc.center)
        }
        None => to - from,
    }
}

pub(crate) fn path_attachment(body: &Body, path: &FlangePath, point: Vec3, sketch_normal: Vec3) -> Option<(Ix, bool)> {
    let half = |h: Ix| body.half_edges()[h as usize];
    let matches = |(h, at_end): (Ix, bool)| {
        let vertex = half(if at_end { body.next(h) } else { h }).origin;
        let end = body.point(vertex);
        let tangent = path_direction(body, h, at_end);
        let delta = point - end;
        let size = point.to_array().into_iter().chain(end.to_array()).map(f64::abs).fold(1.0, f64::max);
        within_rounding(delta.dot(delta).sqrt(), size) && nearly_parallel(sketch_normal, tangent)
    };
    if path.closed {
        path.half_edges.iter().map(|&h| (h, false)).find(|&pair| matches(pair))
    } else {
        let (&first, &last) = path.half_edges.first().zip(path.half_edges.last())?;
        [(first, false), (last, true)].into_iter().find(|&pair| matches(pair))
    }
}

pub(crate) fn path_profile_attachment(body: &Body, path: &FlangePath, points: &[Vec3], sketch_normal: Vec3) -> Option<(Ix, bool, bool)> {
    let last = *points.last()?;
    let half = |h: Ix| body.half_edges()[h as usize];
    let face_normal_at = |h: Ix, at_end: bool| -> Option<Vec3> {
        let f_ix = body.loops()[half(h).loop_ix as usize].face as usize;
        match body.faces()[f_ix].surface {
            Surface::Plane(p) => Some(unit(p.normal)),
            Surface::Cylinder(c) => {
                let v = half(if at_end { body.next(h) } else { h }).origin;
                let pt = body.point(v);
                let ax = unit(c.axis);
                let rad = unit(pt - (c.origin + ax * (pt - c.origin).dot(ax)));
                Some(if c.convex { rad } else { -rad })
            }
            _ => None,
        }
    };
    let on_face_at = |face_normal: Vec3, pt: Vec3, ref_pt: Vec3| {
        let size = pt.to_array().into_iter().chain(ref_pt.to_array()).map(f64::abs).fold(1.0, f64::max);
        within_rounding((pt - ref_pt).dot(face_normal).abs(), size)
    };
    if let Some((h, end)) = path_attachment(body, path, points[0], sketch_normal) {
        let reverse = face_normal_at(h, end).is_some_and(|face_normal| {
            let outward = unit(path_direction(body, h, end)).cross(face_normal);
            points.len() >= 3 && on_face_at(face_normal, last, points[0]) && (last - points[0]).dot(outward) < -1e-6
        });
        return Some((h, end, reverse));
    }
    if let Some((h, end)) = path_attachment(body, path, last, sketch_normal) {
        let forward = face_normal_at(h, end).is_some_and(|face_normal| {
            let outward = unit(path_direction(body, h, end)).cross(face_normal);
            points.len() >= 3 && on_face_at(face_normal, points[0], last) && (points[0] - last).dot(outward) < -1e-6
        });
        return Some((h, end, !forward));
    }
    let candidates: Vec<(Ix, bool)> = if path.closed {
        path.half_edges.iter().map(|&h| (h, false)).collect()
    } else {
        let (&first, &last_h) = path.half_edges.first().zip(path.half_edges.last())?;
        vec![(first, false), (last_h, true)]
    };
    let (h, end, end_pt) = candidates.into_iter().find_map(|(h, at_end)| {
        let vertex = half(if at_end { body.next(h) } else { h }).origin;
        let end_pt = body.point(vertex);
        let tangent = path_direction(body, h, at_end);
        let size = points[0].to_array().into_iter().chain(end_pt.to_array()).map(f64::abs).fold(1.0, f64::max);
        (nearly_parallel(sketch_normal, tangent) && within_rounding((points[0] - end_pt).dot(sketch_normal).abs(), size))
            .then_some((h, at_end, end_pt))
    })?;
    let face_normal = face_normal_at(h, end)?;
    let on_face = |pt: Vec3| {
        let size = pt.to_array().into_iter().chain(end_pt.to_array()).map(f64::abs).fold(1.0, f64::max);
        within_rounding((pt - end_pt).dot(face_normal).abs(), size)
    };
    match (on_face(points[0]), on_face(last)) {
        (true, _) => Some((h, end, false)),
        (false, true) => Some((h, end, true)),
        (false, false) => None,
    }
}

/// A planar polyline profile, oriented from the selected sheet boundary towards the free end.
pub fn flange_profile(body: &Body, path: &FlangePath, sketch: &crate::Placed) -> Result<Vec<Vec3>, BrepError> {
    let contours = sketch.contours(&|_, construction| !construction);
    let [profile] = contours.paths.as_slice() else {
        return Err(BrepError::Sketch("the flange profile must be one open chain".into()));
    };
    if sketch.developed.is_some()
        || !contours.loops.is_empty()
        || !contours.branches.is_empty()
        || sketch.circles.values().any(|c| !c.construction)
        || profile.iter().any(|step| sketch.arcs.contains_key(step.curve))
    {
        return Err(BrepError::Sketch("the flange profile must be a planar polyline".into()));
    }
    let [origin, x, y, normal] = sketch.frame;
    let mut points = Vec::with_capacity(profile.len() + 1);
    for name in std::iter::once(profile[0].from).chain(profile.iter().map(|step| step.to)) {
        let p = sketch.solved.points.get(name).ok_or_else(|| BrepError::Sketch(format!("missing flange profile point `{name}`")))?;
        points.push(origin + x * p.x + y * p.y);
    }
    if path.half_edges.is_empty() {
        return Err(BrepError::Degenerate("flange path is empty".into()));
    }
    let Some((_, _, needs_reverse)) = path_profile_attachment(body, path, &points, normal) else {
        let msg = if path.closed {
            "the flange profile must start on the path and lie across it"
        } else {
            "the flange profile must start at a path end and lie across it"
        };
        return Err(BrepError::Sketch(msg.into()));
    };
    if needs_reverse {
        points.reverse();
    }
    Ok(points)
}

/// The edges a flange may be picked by that go round one face of a sheet's side: one contour of
/// it, the outer or a window's. A click on the face takes them at once.
#[derive(Clone, Debug, PartialEq)]
pub struct FlangeLoop {
    pub face: TopoId,
    pub edges: Vec<(TopoId, [Vec3; 2])>,
}

/// The contours of the flat faces of sheet metal `body`'s sides, as far as a flange may stand on
/// them: each end's long edge, each flat wall's edge on a flat side face (D205); a window's as well
/// as the outer one. A contour with no such edge is left out.
pub fn flange_loops(body: &Body) -> Vec<FlangeLoop> {
    let Ok(on_sides) = crate::unfold::side_faces(body) else { return Vec::new() };
    flange_loops_on(body, &on_sides)
}

fn flange_loops_on(body: &Body, on_sides: &BTreeSet<Ix>) -> Vec<FlangeLoop> {
    let he = |h: Ix| body.half_edges()[h as usize];
    let flat = |x: Ix| matches!(body.faces()[x as usize].surface, Surface::Plane(_));
    let mut out = Vec::new();
    for &x in on_sides.iter().filter(|&&x| flat(x)) {
        for l in body.face_loops(x) {
            let mut edges = Vec::new();
            for h in body.loop_half_edges(l) {
                let y = body.loops()[he(he(h).twin).loop_ix as usize].face;
                if on_sides.contains(&y) || !flat(y) {
                    continue;
                }
                // A side face's edge along a wall, or an end's long edge.
                let end = end_of(body, y).is_some_and(|(long, _)| long.contains(&he(h).twin));
                if end || side_face(body, y, on_sides) {
                    edges.push((body.edges()[he(h).edge as usize].id, [body.point(he(h).origin), body.point(he(body.next(h)).origin)]));
                }
            }
            if !edges.is_empty() {
                out.push(FlangeLoop { face: body.faces()[x as usize].id, edges });
            }
        }
    }
    out
}

/// The edges a flange is picked by, as in Inventor (D205): each with its ID and its ends.
pub fn flange_edges(body: &Body) -> Vec<(TopoId, [Vec3; 2])> {
    let mut out: Vec<(TopoId, [Vec3; 2])> = flange_loops(body).into_iter().flat_map(|l| l.edges).collect();
    out.sort_by_key(|e| e.0);
    out.dedup_by_key(|e| e.0);
    out
}

/// Face `f` of `body` as an end a flange stands on: its two long half-edges and two short ones;
/// none if it is not one.
fn end_of(body: &Body, f: Ix) -> Option<([Ix; 2], [Ix; 2])> {
    let he = |h: Ix| body.half_edges()[h as usize];
    let face = &body.faces()[f as usize];
    if !matches!(face.surface, Surface::Plane(_)) || face.loop_count != 1 {
        return None;
    }
    let halves: Vec<Ix> = body.loop_half_edges(face.first_loop).collect();
    if halves.len() != 4 {
        return None;
    }
    let length = |h: Ix| {
        let d = body.point(he(body.next(h)).origin) - body.point(he(h).origin);
        d.dot(d)
    };
    let k = (0..4).max_by(|&a, &b| length(halves[a]).total_cmp(&length(halves[b])))?;
    let (long, short) = ([halves[k], halves[(k + 2) % 4]], [halves[(k + 1) % 4], halves[(k + 3) % 4]]);
    let plane = |h: Ix| match body.faces()[body.loops()[he(he(h).twin).loop_ix as usize].face as usize].surface {
        Surface::Plane(p) => Some(p.normal),
        _ => None,
    };
    nearly_parallel(plane(long[0])?, plane(long[1])?).then_some((long, short))
}

fn unit(v: Vec3) -> Vec3 {
    v * (1.0 / v.dot(v).sqrt())
}

/// `v` turned by `angle` (radians, as sine and cosine) about unit `axis`.
fn turned(v: Vec3, axis: Vec3, (sn, cs): (f64, f64)) -> Vec3 {
    v * cs + axis.cross(v) * sn + axis * (axis.dot(v) * (1.0 - cs))
}

/// Where a flange's bend and wall go (see [`grow`]): the unit edge `w`, the axis it turns about,
/// the turn, the bend's axis point `c_in`, the wall's way up `along` and its height above the
/// bend, the sheet's thickness, and the inner face's outward normal.
struct Shape {
    w: Vec3,
    axis: Vec3,
    turn: (f64, f64),
    c_in: Vec3,
    along: Vec3,
    wall: f64,
    t: f64,
    radius: f64,
    inner_normal: Vec3,
}

impl Shape {
    /// The bend of `base` on `target`: inner `radius`, turned `angle` degrees, its end set back
    /// `recess` into the sheet. The wall's height is not known here; [`Shape::of`] sets it.
    fn at(target: &Body, base: &Base, radius: f64, angle: f64, recess: f64) -> Result<Self, BrepError> {
        let ([i0, i1], o0, n, up) = (base.inner, base.outer[0], base.out, base.up);
        let w = unit(target.point(i1) - target.point(i0));
        let t = (target.point(i0) - target.point(o0)).dot(up);
        if t.is_nan() || t <= 0.0 {
            return Err(BrepError::Invalid("flange: the inner edge is not inside the sheet's thickness".into()));
        }
        let radius = crate::sheet::bend_radius(angle, radius, t);
        let turn = if angle == 180.0 { (0.0, -1.0) } else { libm::sincos(angle.to_radians()) };
        // Turning `n` toward `up`: about `w` or `-w`.
        let axis = if w.cross(n).dot(up) > 0.0 { w } else { w * -1.0 };
        // One axis for the bend's both sides, through the inner edge's start `radius` up, the end
        // set back `recess` into the sheet: both sides turn about it, so the two cylinders are
        // coaxial exactly (made apart, they part in the last bits, and the bend has no face across
        // it).
        let c_in = target.point(i0) - n * recess + up * radius;
        Ok(Self { w, axis, turn, c_in, along: turned(n, axis, turn), wall: 0.0, t, radius, inner_normal: turned(up, axis, turn) })
    }

    fn of(target: &Body, base: &Base, dims: FlangeDims) -> Result<Self, BrepError> {
        let a = dims.angle.to_radians();
        let mut shape = Self::at(target, base, dims.radius, dims.angle, 0.0)?;
        let r = shape.radius;
        // At a right angle exactly `r + t` either way: tan 45° and cos 90° in floating point are
        // not quite 1 and 0, and a flange as high as its bend would come out a sliver instead of
        // refused. Square to the sheet: the bend rises `R − c·cos a` to the wall's highest face
        // (`c` the inner radius leaning out, the outer leaning in), the wall `sin a` a unit.
        let big = r + shape.t;
        // At 180° the straight return is parallel to the sheet. Its length is measured
        // from the second tangency because the two outer planes do not intersect.
        let (wall, bend) = if dims.angle == 180.0 {
            (dims.height, 0.0)
        } else if dims.angle == 90.0 {
            (dims.height - big, big)
        } else if dims.along {
            let set_back = big * libm::tan(0.5 * a);
            (dims.height - set_back, set_back)
        } else {
            let (sn, cs) = shape.turn;
            let rise = big - if cs >= 0.0 { r } else { big } * cs;
            ((dims.height - rise) / sn, rise)
        };
        if dims.to.top.is_none() && (wall.is_nan() || wall <= 0.0) {
            return Err(BrepError::Degenerate(format!("a flange {} high is no higher than its bend ({bend:.3})", dims.height)));
        }
        shape.wall = wall;
        Ok(shape)
    }

    /// Where point `p` of the end goes as the bend turns it: where the bend ends, at the wall.
    fn turned(&self, p: Vec3) -> Vec3 {
        self.c_in + turned(p - self.c_in, self.axis, self.turn)
    }

    /// The wall's inner and outer faces: a point of each, and the outer face's outward normal.
    fn faces(&self, target: &Body, base: &Base) -> (Vec3, Vec3, Vec3) {
        (self.turned(target.point(base.inner[0])), self.turned(target.point(base.outer[0])), self.inner_normal * -1.0)
    }
}

/// A plane a side of a flange's wall goes to (D229): the wall keeps what lies where
/// `(x − at) · normal ≤ 0`.
#[derive(Clone, Copy, Debug)]
struct Bound {
    at: Vec3,
    normal: Vec3,
}

/// The flange `base` asks for on `target`: a bend and a wall sewn to its edges; the wall's side at
/// each end of the width square to it, or gone to `bounds` there (D229): the wall grows or is cut
/// along the edge to the plane, the bend not, a step across the thickness between them. The planes
/// `dims.to` names take their ends' place (`way`: the width's start to its end), and its free edge
/// goes to its own, the wall's height then that alone.
fn grow(feature: TopoId, target: &Body, base: Base, dims: FlangeDims, bounds: [Option<Bound>; 2], way: Vec3) -> Result<Body, BrepError> {
    let shape = Shape::of(target, &base, dims)?;
    let Shape { w, axis, c_in, along, wall, t, radius: r, inner_normal, .. } = shape;
    let Base { key, inner: [i0, i1], outer: [o0, o1], up: base_up, gone, kept, joins, .. } = base;
    let a = dims.angle.to_radians();
    let along_edge = || BrepError::Unsupported("flange: a wall's side to a plane along its edge".into());
    let mut bounds = bounds;
    // The width's start: at the wall's first end or last, as the width runs along `w` or against.
    let start = usize::from(way.dot(w) < 0.0);
    if let Some(l) = &dims.to.start {
        bounds[start] = Some(l.bound(if start == 0 { w * -1.0 } else { w }).ok_or_else(along_edge)?);
    }
    if let Some(l) = &dims.to.end {
        bounds[1 - start] = Some(l.bound(if start == 0 { w } else { w * -1.0 }).ok_or_else(along_edge)?);
    }
    let top = match &dims.to.top {
        // At a right angle exactly `up`: `along` has the bits of cos 90° in it, and a plane along
        // the wall would pass for one far off.
        Some(l) => Some(
            l.bound(if dims.angle == 90.0 { base_up } else { along })
                .ok_or_else(|| BrepError::Unsupported("flange: a wall's free edge to a plane along the wall".into()))?,
        ),
        None => None,
    };
    // How high a side's line is read at: the wall's height, without a plane to take it from.
    let height = if top.is_some() { 1.0 } else { wall };
    let id = |tag: &str, k: u64| TopoId::derive(tag).id(feature).id(key).index(k).finish();
    let mut vertices: Vec<Vertex> = target.vertices().to_vec();
    // Along the edge from `p` to the plane of `b`.
    let reach = |b: &Bound, p: Vec3| -> Result<f64, BrepError> {
        let d = w.dot(b.normal);
        if d == 0.0 {
            return Err(along_edge());
        }
        Ok((b.at - p).dot(b.normal) / d)
    };
    // From each corner of the end, about the bend's axis: where the bend ends, and the wall's top;
    // with a bound at that end, also where the wall's foot meets it. Cut square to the wall, as a
    // laser cuts: both faces of the wall end alike, where the first of them meets the plane. For
    // the inner face and the outer at end `s`: the vertex at the bend's end, at the wall's foot on
    // the bound (itself when it is there), at the top. Short of the bend's end the foot lies on
    // that end's line, the bend's end beyond it bare.
    let mut side = |s: usize, vi: Ix, vo: Ix| -> Result<([[TopoId; 4]; 2], f64), BrepError> {
        let q = [vi, vo].map(|v| shape.turned(target.point(v)));
        let (up_side, foot) = match &bounds[s] {
            None => (0.0, 0.0),
            Some(b) => {
                let out = if s == 0 { -1.0 } else { 1.0 };
                // Of the two faces' reach, the nearer the edge's end.
                let nearer = |x: f64, y: f64| if out > 0.0 { x.min(y) } else { x.max(y) };
                let foot = nearer(reach(b, q[0])?, reach(b, q[1])?);
                let top = nearer(reach(b, q[0] + along * height)?, reach(b, q[1] + along * height)?);
                // A plane through the wall's foot (a plane through the sheet's own corner, an edge
                // flush with one) is there, whatever bits the bend's turn and the plane's normal
                // leave: as near as rounding reaches, no step of no width (D229).
                let size = [q[0], q[1], b.at].iter().flat_map(|p| p.to_array()).fold(0.0, |m: f64, x| m.max(x.abs()));
                (top, if within_rounding(foot, size) { 0.0 } else { foot })
            }
        };
        // Where the side's line meets the free edge's: along the edge and up the wall. Square to
        // the wall, as a side is: both faces end alike, where the first meets the plane.
        let (off, high) = match &top {
            None => (up_side, wall),
            Some(b) => {
                let d = along.dot(b.normal);
                let up = |p: Vec3| (b.at - p).dot(b.normal) / d;
                let (g, k, m) = (up(q[0]).min(up(q[1])), -w.dot(b.normal) / d, (up_side - foot) / height);
                let v = (g + k * foot) / (1.0 - k * m);
                if !(v > 0.0 && v.is_finite()) {
                    return Err(BrepError::Degenerate("flange: the plane of its free edge leaves the wall no height".into()));
                }
                (foot + m * v, v)
            }
        };
        let mut layer = |l: usize, v: Ix| -> [TopoId; 4] {
            let k = 2 * s as u64 + 4 * l as u64;
            let (vq, ve, vs) = (id("flange.v", k), id("flange.v", k + 1), id("flange.v", 8 + k));
            vertices.push(Vertex { id: vq, point: q[l] });
            if foot != 0.0 {
                vertices.push(Vertex { id: vs, point: q[l] + w * foot });
            }
            vertices.push(Vertex { id: ve, point: q[l] + along * high + w * off });
            [target.vertices()[v as usize].id, vq, if foot == 0.0 { vq } else { vs }, ve]
        };
        Ok(([layer(0, vi), layer(1, vo)], foot))
    };
    // Inner and outer, at the start and end of the width.
    let ([[ii0, ji0, fi0, ki0], [oo0, po0, fo0, qo0]], foot0) = side(0, i0, o0)?;
    let ([[ii1, ji1, fi1, ki1], [oo1, po1, fo1, qo1]], foot1) = side(1, i1, o1)?;
    let point = |v: TopoId| vertices.iter().find(|x| x.id == v).map_or(Vec3::ZERO, |x| x.point);
    if (bounds[0].is_some() || bounds[1].is_some() || top.is_some())
        && ((point(fi1) - point(fi0)).dot(w) <= 0.0 || (point(ki1) - point(ki0)).dot(w) <= 0.0)
    {
        return Err(BrepError::Degenerate("flange: the planes of its sides leave the wall no width".into()));
    }
    // Whether the wall's foot at each end stops short of the bend's end.
    let short = [foot0 > 0.0, foot1 < 0.0];
    // A loop of `ids` turning about `outward` by the right hand; a vertex twice in a row once.
    let oriented = |mut ids: Vec<TopoId>, outward: Vec3| -> Vec<TopoId> {
        ids.dedup();
        if ids.len() > 1 && ids.first() == ids.last() {
            ids.pop();
        }
        let p: Vec<Vec3> = ids.iter().map(|&v| point(v)).collect();
        let normal = (0..p.len()).fold(Vec3::ZERO, |s, k| s + p[k].cross(p[(k + 1) % p.len()]));
        if normal.dot(outward) < 0.0 {
            ids.reverse();
        }
        ids
    };
    let in_mid = c_in + turned(target.point(i0) - c_in, axis, libm::sincos(0.5 * a)) - c_in;
    let mut faces: Vec<FaceSpec> = Vec::new();
    let face = |tag: &str, k: u64, surface: Surface, loop_: Vec<TopoId>| FaceSpec { id: id(tag, k), surface, loops: vec![loop_] };
    faces.push(face(
        "flange.bend_in",
        0,
        Surface::Cylinder(Cylinder { origin: c_in, axis: w, radius: r, convex: false }),
        oriented(bend_loop([ii0, ii1, ji1, ji0], [fi0, fi1], short), in_mid * -1.0),
    ));
    faces.push(face(
        "flange.bend_out",
        0,
        Surface::Cylinder(Cylinder { origin: c_in, axis: w, radius: r + t, convex: true }),
        oriented(bend_loop([oo0, oo1, po1, po0], [fo0, fo1], short), in_mid),
    ));
    faces.push(face(
        "flange.wall_in",
        0,
        Surface::Plane(Plane { origin: point(ji0), normal: inner_normal }),
        oriented(vec![if short[0] { fi0 } else { ji0 }, if short[1] { fi1 } else { ji1 }, fi1, ki1, ki0, fi0], inner_normal),
    ));
    faces.push(face(
        "flange.wall_out",
        0,
        Surface::Plane(Plane { origin: point(po0), normal: inner_normal * -1.0 }),
        oriented(vec![if short[0] { fo0 } else { po0 }, if short[1] { fo1 } else { po1 }, fo1, qo1, qo0, fo0], inner_normal * -1.0),
    ));
    // To a plane the free edge may slant: its face square to the wall all the same.
    let end_normal = if top.is_some() {
        let n = unit(inner_normal.cross(point(ki1) - point(ki0)));
        if n.dot(along) < 0.0 { n * -1.0 } else { n }
    } else {
        along
    };
    faces.push(face(
        "flange.end",
        0,
        Surface::Plane(Plane { origin: point(ki0), normal: end_normal }),
        oriented(vec![ki0, ki1, qo1, qo0], end_normal),
    ));
    // The arcs of the bend at both sides, inner and outer, from the end face on.
    let arc = |c: Vec3, r: f64, from: TopoId, to: TopoId| {
        // Counterclockwise about `axis` from the end face.
        CurveSpec { from, to, curve: Curve::Arc(Arc { center: c, axis, radius: r }) }
    };
    let mut curves = target.curve_specs();
    // Each arc's centre on the axis, in its plane.
    let on_axis = |v: Ix| c_in + w * (target.point(v) - c_in).dot(w);
    curves.extend([
        arc(on_axis(i0), r, ii0, ji0),
        arc(on_axis(i1), r, ii1, ji1),
        arc(on_axis(o0), r + t, oo0, po0),
        arc(on_axis(o1), r + t, oo1, po1),
    ]);
    // The sides: into the face at that end of the width where it is square to the width, else
    // faces of their own; at a bound the bend's side, the step and the wall's side on the plane.
    let mut gone: BTreeSet<Ix> = gone.into_iter().collect();
    faces.extend(kept);
    let ends = [[ii0, ji0, fi0, ki0, qo0, fo0, po0, oo0], [ii1, ji1, fi1, ki1, qo1, fo1, po1, oo1]];
    for (s, (join, [ii, ji, fi, ki, qo, fo, po, oo])) in joins.iter().zip(ends).enumerate() {
        let outward = if s == 0 { w * -1.0 } else { w };
        let k = s as u64;
        let bounded = bounds[s].is_some();
        if bounded {
            if (fi, fo) != (ji, po) {
                // Under the wall grown past the bend, facing the sheet; on the bend's end the wall
                // stopped short of, facing up.
                let facing = if short[s] { along } else { along * -1.0 };
                faces.push(face(
                    "flange.step",
                    k,
                    Surface::Plane(Plane { origin: point(ji), normal: facing }),
                    oriented(vec![ji, fi, fo, po], facing),
                ));
            }
            // Square to the wall, facing past the end.
            let mut normal = unit((point(ki) - point(fi)).cross(point(fo) - point(fi)));
            if normal.dot(outward) < 0.0 {
                normal = normal * -1.0;
            }
            faces.push(face("flange.bound", k, Surface::Plane(Plane { origin: point(fi), normal }), oriented(vec![fi, ki, qo, fo], normal)));
        }
        let chain = if bounded { vec![ii, ji, po, oo] } else { vec![ii, ji, ki, qo, po, oo] };
        let Some(x) = *join else {
            faces.push(face("flange.side", k, Surface::Plane(Plane { origin: point(chain[0]), normal: outward }), oriented(chain, outward)));
            continue;
        };
        // That face's edge across the thickness runs from one of the flange's corners to the
        // other: the flange's outline goes in between, the same way.
        let mut spec = target.face_spec(x);
        let (a, b) = (chain[0], chain[chain.len() - 1]);
        for l in &mut spec.loops {
            let n = l.len();
            if let Some(k) = (0..n).find(|&k| (l[k], l[(k + 1) % n]) == (a, b) || (l[k], l[(k + 1) % n]) == (b, a)) {
                let run: Vec<TopoId> =
                    if l[k] == a { chain[1..chain.len() - 1].to_vec() } else { chain[1..chain.len() - 1].iter().rev().copied().collect() };
                for (j, v) in run.iter().enumerate() {
                    l.insert(k + 1 + j, *v);
                }
            }
        }
        faces.push(spec);
        gone.insert(x);
    }
    faces.extend((0..target.faces().len() as Ix).filter(|x| !gone.contains(x)).map(|x| target.face_spec(x)));
    build_with_curves(vertices, faces, curves)
}

/// A bend's face `corners` (the sheet's edge along it, then the wall's end back), the wall's feet
/// `feet` on that end's line where it stops `short` of the bend's end.
fn bend_loop(corners: [TopoId; 4], feet: [TopoId; 2], short: [bool; 2]) -> Vec<TopoId> {
    let [a, b, c, d] = corners;
    let mut l = vec![a, b, c];
    if short[1] {
        l.push(feet[1]);
    }
    if short[0] {
        l.push(feet[0]);
    }
    l.push(d);
    l
}
