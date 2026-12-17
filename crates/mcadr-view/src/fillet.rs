//! Fillet and chamfer in a sketch (D240): one tool (F), Tab between the two, the size typed in
//! the field by the cursor and kept from one click to the next. A click on a corner, a point
//! where two of the sketch's own lines or arcs meet, rounds or bevels it; a click inside a closed
//! region does every corner of its outline, the fillets of one radius (`radius` on the first,
//! `equal_radius` to it on the rest), the chamfers of one size. The tool's presets (D283) come
//! from `settings.json`: ↑/↓ step through the radiuses' or the chamfers' sizes.
//!
//! The corner point stays, on both curves (`on`): a virtual sharp, so the dimensions and the fix
//! that hold the corner hold it still. A fillet is an arc tangent to both curves, its centre where
//! the curves moved in by the radius cross; a chamfer a line between the points the size away
//! from the corner along each curve (`distance` from the corner). Corners already smooth (the
//! curves tangent) or straight are left; a size the curves are too short for does nothing.

use std::collections::BTreeMap;

use mcadr_math::Vec2;
use mcadr_ops::Chamfer;
use serde_json::{Value as Json, json};

use crate::draw::Patch;
use crate::sketch::SketchEdit;
use crate::trim::{Plan, Shape, Sketch, cross, crossings, dist, dot, sub};

#[derive(Clone, Debug)]
pub struct Second {
    pub value: Json,
    pub number: f64,
    pub angle: bool,
}

impl Second {
    /// The longer side of the cut triangle faces the larger angle.
    pub fn first_is_shorter(&self, first: f64, beta: impl FnOnce() -> f64) -> bool {
        if self.angle { self.number.to_radians() > (std::f64::consts::PI - beta()) * 0.5 } else { first < self.number }
    }
}

type Size = (Json, f64);

pub fn parse(text: &str, resolve: impl Fn(&str) -> Option<Size>) -> Option<(Size, Option<Second>)> {
    if let Some(size) = resolve(text) {
        return Some((size, None));
    }
    text.match_indices(['x', '×']).find_map(|(i, separator)| {
        let first = resolve(&text[..i])?;
        let second = text[i + separator.len()..].trim();
        let (value, number, angle) = if let Some((value, number)) = resolve(second) {
            (value, number, false)
        } else {
            let (value, number) = resolve(second.strip_suffix(['d', '°'])?)?;
            (value, number, true)
        };
        Some((first, Some(Second { value, number, angle })))
    })
}

/// Preview and commit use the same patch for a vertex or an entire contour.
pub fn plan(edit: &SketchEdit, dx: f64, dy: f64, height: f64, draft: &crate::draw::Draft) -> Option<Plan> {
    let size = draft.fillet.as_ref()?;
    let chamfer = draft.chamfer;
    let second = draft.second.as_ref().filter(|_| chamfer);
    let swap = draft.swap_chamfer;
    let p = edit.placed.as_ref().ok()?;
    let sk = Sketch::new(edit, p)?;
    let corners = match edit.point_at(dx, dy, height) {
        Some(v) => {
            let mut c = corner_at(&sk, &v)?;
            if second.is_some() && (edit.curve_at(dx, dy, height).as_ref() == Some(&c.ends[1].curve)) != swap {
                c.ends.swap(0, 1);
            }
            vec![c]
        }
        None => {
            let picks = edit.contour_picks(dx, dy, height);
            let curves: Vec<String> = picks.into_iter().filter_map(|k| if let crate::sketch::Pick::Curve(n) = k { Some(n) } else { None }).collect();
            let mut corners = corners_of(&sk, &curves);
            if let Some(b) = second {
                for c in &mut corners {
                    if contour_base_is_second(&sk, c, size.1, b)? != swap {
                        c.ends.swap(0, 1);
                    }
                }
            }
            corners
        }
    };
    if corners.is_empty() {
        return None;
    }
    make(&sk, &corners, size, chamfer, second)
}

/// Match the longer setback to the longer untrimmed side (D421).
/// At a length tie prefer the more horizontal line, then the positive slope.
fn contour_base_is_second(sk: &Sketch, c: &Corner, first: f64, second: &Second) -> Option<bool> {
    let side = |end: &End| {
        let line @ Shape::Line(a, b) = Shape::of(sk.p, &end.curve)? else { return None };
        let u = leaving(&line, end.end);
        Some(((dist(a, b), u[0].abs(), u[0] * u[1]), u))
    };
    let (a, u) = side(&c.ends[0])?;
    let (b, v) = side(&c.ends[1])?;
    let first_is_shorter = second.first_is_shorter(first, || libm::atan2(cross(u, v).abs(), dot(u, v)));
    Some((a < b) != first_is_shorter)
}

/// End `end` (`from` or `to`) of curve `curve`, in map `key`.
#[derive(Clone, Debug, PartialEq)]
struct End {
    curve: String,
    key: &'static str,
    end: &'static str,
}

/// Two curves meeting at point `at` (the first's end there).
#[derive(Clone, Debug, PartialEq)]
struct Corner {
    at: String,
    ends: [End; 2],
}

/// The own profile lines and arcs that end at point `v` (or at one coincident with it);
/// construction curves are not of the profile, a corner of theirs is none (D283).
fn ends_at(sk: &Sketch, v: &str) -> Vec<End> {
    let json = sk.json();
    let mut out = Vec::new();
    for key in ["lines", "arcs"] {
        for (n, c) in json[key].as_object().into_iter().flatten() {
            if c["construction"] == true {
                continue;
            }
            for end in ["from", "to"] {
                if c[end].as_str().is_some_and(|e| sk.same(e, v)) {
                    out.push(End { curve: n.clone(), key, end });
                }
            }
        }
    }
    out
}

/// The corner at point `v`: exactly two curves end there, neither tangent to the other.
fn corner_at(sk: &Sketch, v: &str) -> Option<Corner> {
    let [a, b]: [End; 2] = ends_at(sk, v).try_into().ok()?;
    if a.curve == b.curve || sk.tangent(&a.curve, &b.curve) {
        return None;
    }
    Some(Corner { at: v.to_string(), ends: [a, b] })
}

/// The corners of the outline made of `curves`: where two of them meet, in the order of their
/// points' names.
fn corners_of(sk: &Sketch, curves: &[String]) -> Vec<Corner> {
    let json = sk.json();
    let mut points = std::collections::BTreeSet::new();
    for n in curves {
        for key in ["lines", "arcs"] {
            for end in ["from", "to"] {
                if let Some(e) = json[key][n][end].as_str() {
                    points.insert(e.to_string());
                }
            }
        }
    }
    points
        .iter()
        .filter_map(|v| corner_at(sk, v))
        .filter(|c| c.ends.iter().all(|e| curves.contains(&e.curve)))
        // Coincident points name one corner twice: the first name keeps it.
        .fold(Vec::new(), |mut out: Vec<Corner>, c| {
            if !out.iter().any(|o| o.ends == c.ends) {
                out.push(c);
            }
            out
        })
}

/// The direction curve `s` leaves end `end` in, into itself, as a unit vector.
fn leaving(s: &Shape, end: &str) -> [f64; 2] {
    let d = match *s {
        Shape::Line(a, b) if end == "from" => sub(b, a),
        Shape::Line(a, b) => sub(a, b),
        Shape::Round { start, sweep, .. } => {
            let t = if end == "from" { start } else { start + sweep };
            let (sn, cs) = libm::sincos(t);
            if end == "from" { [-sn, cs] } else { [sn, -cs] }
        }
    };
    let l = libm::hypot(d[0], d[1]);
    [d[0] / l, d[1] / l]
}

/// Where along curve `s` end `end` is: 0 or 1.
fn end_t(end: &str) -> f64 {
    if end == "from" { 0.0 } else { 1.0 }
}

/// Curve `s` moved by `r` to the side `toward` points to from its end at `v`: a line along
/// itself, an arc's circle in or out.
fn moved(s: &Shape, v: [f64; 2], u: [f64; 2], toward: [f64; 2], r: f64) -> Option<Shape> {
    match *s {
        Shape::Line(a, b) => {
            let mut n = [-u[1], u[0]];
            if dot(n, toward) < 0.0 {
                n = [-n[0], -n[1]];
            }
            Some(Shape::Line([a[0] + n[0] * r, a[1] + n[1] * r], [b[0] + n[0] * r, b[1] + n[1] * r]))
        }
        Shape::Round { c, r: big, .. } => {
            let inward = dot(sub(c, v), toward) > 0.0;
            let r2 = if inward { big - r } else { big + r };
            (r2 > 0.0).then_some(Shape::Round { c, r: r2, start: 0.0, sweep: std::f64::consts::TAU, closed: true })
        }
    }
}

/// The point of curve `s` nearest `f` on its line or circle (where an arc about `f` touches it).
fn foot(s: &Shape, f: [f64; 2]) -> [f64; 2] {
    match *s {
        Shape::Line(a, b) => {
            let u = sub(b, a);
            let t = dot(sub(f, a), u) / dot(u, u);
            [a[0] + u[0] * t, a[1] + u[1] * t]
        }
        Shape::Round { c, r, .. } => {
            let d = sub(f, c);
            let l = libm::hypot(d[0], d[1]);
            [c[0] + d[0] / l * r, c[1] + d[1] / l * r]
        }
    }
}

/// The point of curve `s` `d` away from its end `v`, along it the way `u` leaves.
fn along(s: &Shape, v: [f64; 2], u: [f64; 2], d: f64) -> Option<[f64; 2]> {
    match *s {
        Shape::Line(..) => Some([v[0] + u[0] * d, v[1] + u[1] * d]),
        Shape::Round { .. } => {
            let ring = Shape::Round { c: v, r: d, start: 0.0, sweep: std::f64::consts::TAU, closed: true };
            crossings(&ring, s).into_iter().find(|&x| dot(sub(x, v), u) > 0.0)
        }
    }
}

/// One corner done: where each curve ends now (along it, and where), and what goes in between:
/// a fillet's centre and the arc's ends in counterclockwise order, or none for a chamfer.
struct Done {
    cut: [(f64, [f64; 2]); 2],
    center: Option<[f64; 2]>,
}

fn corner(sk: &Sketch, c: &Corner, r: f64, chamfer: bool, second: Option<&Second>) -> Option<Done> {
    let shapes = [Shape::of(sk.p, &c.ends[0].curve)?, Shape::of(sk.p, &c.ends[1].curve)?];
    let v = sk.at(&c.at)?;
    let u = [leaving(&shapes[0], c.ends[0].end), leaving(&shapes[1], c.ends[1].end)];
    if chamfer && let [Shape::Line(a, b), Shape::Line(d, e)] = &shapes {
        let other = |i: usize, x, y| Vec2::from(if c.ends[i].end == "from" { y } else { x });
        let neighbors = [other(0, *a, *b), other(1, *d, *e)];
        let spec = match second {
            None => Chamfer::Equal(r),
            Some(b) if b.angle => Chamfer::Angle(r, b.number),
            Some(b) => Chamfer::Distances(r, b.number),
        };
        let points = spec.points(v.into(), neighbors).ok()?;
        return Some(Done {
            cut: std::array::from_fn(|i| {
                let p = points[i].into();
                (shapes[i].param(p), p)
            }),
            center: None,
        });
    }
    if second.is_some() {
        return None;
    }
    // Straight on, or back along itself: no corner to round.
    if cross(u[0], u[1]) == 0.0 {
        return None;
    }
    let (points, center) = if chamfer {
        ([along(&shapes[0], v, u[0], r)?, along(&shapes[1], v, u[1], r)?], None)
    } else {
        let m = [moved(&shapes[0], v, u[0], u[1], r)?, moved(&shapes[1], v, u[1], u[0], r)?];
        let f = crossings(&m[0], &m[1]).into_iter().min_by(|a, b| dist(*a, v).total_cmp(&dist(*b, v)))?;
        ([foot(&shapes[0], f), foot(&shapes[1], f)], Some(f))
    };
    let mut cut = [(0.0, [0.0; 2]); 2];
    for k in 0..2 {
        let (s, x) = (&shapes[k], points[k]);
        // On the curve, the corner's side of its other end.
        if !s.holds(x) || dot(sub(x, v), u[k]) <= 0.0 {
            return None;
        }
        cut[k] = (s.param(x), x);
    }
    Some(Done { cut, center })
}

/// The patch doing `corners` with size `size`, and what it takes away and adds, to show.
fn make(sk: &Sketch, corners: &[Corner], size: &Size, chamfer: bool, second: Option<&Second>) -> Option<Plan> {
    let done: Vec<Done> = corners.iter().map(|c| corner(sk, c, size.1, chamfer, second)).collect::<Option<_>>()?;
    let mut patch = Patch::new(sk.edit);
    // The curves as they end now: one may lose both its corners.
    let mut curves: BTreeMap<(&str, String), Json> = BTreeMap::new();
    let mut cuts: BTreeMap<String, Vec<(f64, &str)>> = BTreeMap::new();
    let (mut gone, mut added) = (Vec::new(), Vec::new());
    let mut first_arc: Option<String> = None;
    for (c, d) in corners.iter().zip(&done) {
        // Seed the virtual sharp in the same solved frame as the new cut points.
        // The stored drawing can still be the small rectangle before dimensioning.
        let drawn = &sk.json()["points"][&c.at];
        if drawn.is_array() {
            let v = sk.at(&c.at)?;
            if [drawn[0].as_f64()?, drawn[1].as_f64()?] != v {
                patch.set("points", &c.at, json!(v));
            }
        }
        let mut ends = Vec::new();
        let mut corner_gone = Vec::new();
        for (k, e) in c.ends.iter().enumerate() {
            let q = patch.fresh("p");
            patch.set("points", &q, json!(d.cut[k].1));
            let json = curves.entry((e.key, e.curve.clone())).or_insert_with(|| sk.json()[e.key][&e.curve].clone());
            json[e.end] = json!(q);
            cuts.entry(e.curve.clone()).or_default().push((d.cut[k].0, e.end));
            // The corner stays where the curves would meet: a virtual sharp.
            patch.constrain(json!({"type": "on", "point": c.at, "curve": e.curve}));
            let s = Shape::of(sk.p, &e.curve)?;
            let mut piece = s.polyline(d.cut[k].0, end_t(e.end));
            if k == 1 {
                piece.reverse();
            }
            corner_gone.append(&mut piece);
            ends.push(q);
        }
        gone.push(corner_gone);
        match d.center {
            None => {
                let l = patch.fresh("l");
                let base = &c.ends[0];
                let angle = second.is_some_and(|b| b.angle);
                // Reverse both rays together when the base line leaves the original corner.
                let reverse = usize::from(angle && base.end == "from");
                patch.set("lines", &l, json!({"from": ends[reverse], "to": ends[1-reverse]}));
                patch.constrain(json!({"type":"distance","points":[c.at,ends[0]],"value":size.0}));
                if let Some(b) = second.filter(|b| b.angle) {
                    let v = sk.at(&c.at)?;
                    let [a, z] = d.cut.map(|(_, p)| Vec2::from(p));
                    let mut lines = [&base.curve, &l];
                    if mcadr_math::orient2d(a, v.into(), z) == mcadr_math::Sign::Negative {
                        lines.swap(0, 1);
                    }
                    patch.constrain(json!({"type":"angle","lines":lines,"degrees":b.value}));
                } else {
                    let value = second.map_or(&size.0, |b| &b.value);
                    patch.constrain(json!({"type":"distance","points":[c.at,ends[1]],"value":value}));
                }
                added.push(vec![d.cut[0].1, d.cut[1].1]);
            }
            Some(f) => {
                let center = patch.fresh("p");
                patch.set("points", &center, json!(f));
                // Counterclockwise the short way round.
                let ccw = cross(sub(d.cut[0].1, f), sub(d.cut[1].1, f)) > 0.0;
                let (from, to) = if ccw { (&ends[0], &ends[1]) } else { (&ends[1], &ends[0]) };
                let a = patch.fresh("a");
                patch.set("arcs", &a, json!({"center": center, "from": from, "to": to}));
                for e in &c.ends {
                    patch.constrain(json!({"type": "tangent", "curves": [e.curve, a]}));
                }
                match &first_arc {
                    None => patch.constrain(json!({"type": "radius", "arc": a, "value": size.0})),
                    Some(f) => patch.constrain(json!({"type": "equal_radius", "curves": [f, a]})),
                }
                first_arc.get_or_insert(a.clone());
                let (fa, ta) = (if ccw { d.cut[0].1 } else { d.cut[1].1 }, if ccw { d.cut[1].1 } else { d.cut[0].1 });
                let start = libm::atan2(fa[1] - f[1], fa[0] - f[0]);
                let sweep = (libm::atan2(ta[1] - f[1], ta[0] - f[0]) - start).rem_euclid(std::f64::consts::TAU);
                added.push(Shape::Round { c: f, r: dist(fa, f), start, sweep, closed: false }.polyline(0.0, 1.0));
            }
        }
    }
    // A curve rounded at both ends keeps a piece between them.
    for v in cuts.values() {
        if let [(a, ea), (b, _)] = v[..] {
            let (start, end) = if ea == "from" { (a, b) } else { (b, a) };
            if start >= end {
                return None;
            }
        }
    }
    // A driving length describes the original span between virtual sharps.
    for (constraint, raw) in sk.typed.iter().zip(&sk.raw) {
        if let mcadr_sketch::Constraint::Length { line, .. } = constraint
            && cuts.contains_key(line)
        {
            let original = &sk.p.lines[line];
            patch.unconstrain(raw.clone());
            patch.constrain(json!({"type":"distance","points":[original.from,original.to],"value":raw["value"]}));
        }
    }
    for ((key, n), v) in curves {
        patch.set(key, &n, v);
    }
    Some(Plan { patch: patch.done()?, gone, added })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use serde_json::{Value as Json, json};

    use crate::draw::Tool;
    use crate::draw::tests::{click_at, editor};
    use crate::sketch::SketchEdit;

    #[test]
    fn asymmetric_corner() {
        for (text, swap, expected) in [
            ("2x5", false, [[18., 0.], [20., 5.]]),
            ("2x5", true, [[15., 0.], [20., 2.]]),
            ("3x30d", false, [[17., 0.], [20., 1.732051]]),
            ("3×30°", true, [[18.267949, 0.], [20., 3.]]),
        ] {
            let mut e = rectangle();
            e.draft.chamfer = true;
            let (size, second) = super::parse(text, |t| {
                let v = crate::dims::value_of(t);
                Some((v.clone(), v.as_f64()?))
            })
            .unwrap();
            e.draft.fillet = Some(size);
            e.draft.second = second;
            e.draft.swap_chamfer = swap;
            let before = e.json["sketch"].clone();
            click_at(&mut e, [20., 0.], false).unwrap();
            assert!(e.placed.is_ok(), "{:?}", e.placed.as_ref().err());
            let lines = new_ones(&e, "lines", &before);
            let mut tips = ends(&e, "lines", &lines[0]);
            tips.sort_by(|a, b| a.partial_cmp(b).unwrap());
            assert_eq!(tips, expected, "{text}");
            assert_eq!(constraints(&e, "angle").len(), usize::from(text.starts_with('3')));
        }
    }

    #[test]
    fn asymmetric_chamfer_on_an_acute_corner_is_independent_of_winding() {
        for reverse in [false, true] {
            let mut e = rectangle();
            e.json["sketch"]["points"]["c"] = json!([10, 10]);
            if reverse {
                for line in e.json["sketch"]["lines"].as_object_mut().unwrap().values_mut() {
                    *line = json!({"from":line["to"],"to":line["from"]});
                }
            }
            e.solve();
            e.draft.chamfer = true;
            e.draft.second = Some(super::Second { number: 30., angle: true, value: json!(30.) });
            let before = e.json["sketch"].clone();
            click_at(&mut e, [20., 0.], false).unwrap();
            let lines = new_ones(&e, "lines", &before);
            let reopened = SketchEdit::new(e.feature.clone(), e.context.clone(), e.json.clone(), e.params.clone(), None);
            assert!(!reopened.fill.is_empty());
            let mut tips = ends(&reopened, "lines", &lines[0]);
            tips.sort_by(|a, b| a[0].total_cmp(&b[0]));
            // A 3 mm base and a 30 degree cut meet the 45 degree side.
            assert_eq!(tips, [[17., 0.], [18.901924, 1.098076]]);
        }
    }

    /// A 20 x 10 rectangle held by its corner `a` and two dimensions.
    fn rectangle() -> SketchEdit {
        sized_rectangle(20, 10)
    }

    fn sized_rectangle(w: i32, h: i32) -> SketchEdit {
        let mut e = editor(
            json!({"points": {"a": [0, 0], "b": [w, 0], "c": [w, h], "d": [0, h]},
                   "lines": {"bottom": {"from": "a", "to": "b"}, "right": {"from": "b", "to": "c"}, "top": {"from": "c", "to": "d"}, "left": {"from": "d", "to": "a"}},
                   "constraints": [{"type": "fix", "point": "a"},
                                   {"type": "horizontal_distance", "points": ["a", "b"], "value": w},
                                   {"type": "vertical_distance", "points": ["a", "d"], "value": h}]}),
            false,
        );
        e.draft.tool = Tool::Fillet;
        e.draft.fillet = Some((json!(3), 3.0));
        e
    }

    /// Where point `n` of the solved sketch is, rounded to a millionth.
    fn at(e: &SketchEdit, n: &str) -> [f64; 2] {
        let v = e.placed.as_ref().unwrap().solved.points[n];
        [(v.x * 1e6).round() / 1e6, (v.y * 1e6).round() / 1e6]
    }

    fn round6(v: f64) -> f64 {
        (v * 1e6).round() / 1e6
    }

    /// Where the ends of curve `n` in `key` are.
    fn ends(e: &SketchEdit, key: &str, n: &str) -> [[f64; 2]; 2] {
        let c = &e.json["sketch"][key][n];
        [at(e, c["from"].as_str().unwrap()), at(e, c["to"].as_str().unwrap())]
    }

    /// The names of the curves in `key` that are not in `before`.
    fn new_ones(e: &SketchEdit, key: &str, before: &Json) -> Vec<String> {
        e.json["sketch"][key]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(n, _)| before[key].get(n.as_str()).is_none())
            .map(|(n, _)| n.clone())
            .collect()
    }

    fn constraints(e: &SketchEdit, kind: &str) -> Vec<Json> {
        e.json["sketch"]["constraints"].as_array().unwrap().iter().filter(|c| c["type"] == kind).cloned().collect()
    }

    fn has(e: &SketchEdit, c: Json) -> bool {
        e.json["sketch"]["constraints"].as_array().unwrap().contains(&c)
    }

    /// The radius of arc `n` in the solution.
    fn radius(e: &SketchEdit, n: &str) -> f64 {
        let a = &e.json["sketch"]["arcs"][n];
        let (c, f) = (at(e, a["center"].as_str().unwrap()), at(e, a["from"].as_str().unwrap()));
        round6(libm::hypot(f[0] - c[0], f[1] - c[1]))
    }

    /// A click on the right-hand bottom corner of the rectangle rounds it: an arc tangent to the
    /// bottom and the right side, the corner point still there, on both, the dimensions kept.
    #[test]
    fn one_corner_is_rounded() {
        let mut e = rectangle();
        let before = e.json["sketch"].clone();
        click_at(&mut e, [20.0, 0.0], false).unwrap();
        assert!(e.placed.is_ok(), "{:?}", e.placed.as_ref().err());
        let arcs = new_ones(&e, "arcs", &before);
        let [arc] = &arcs[..] else { panic!("one arc: {arcs:?}") };
        let a = &e.json["sketch"]["arcs"][arc];
        assert_eq!(at(&e, a["center"].as_str().unwrap()), [17.0, 3.0]);
        let mut tips = [at(&e, a["from"].as_str().unwrap()), at(&e, a["to"].as_str().unwrap())];
        tips.sort_by(|p, q| p.partial_cmp(q).unwrap());
        assert_eq!(tips, [[17.0, 0.0], [20.0, 3.0]]);
        assert_eq!(ends(&e, "lines", "bottom")[1], [17.0, 0.0]);
        assert_eq!(ends(&e, "lines", "right")[0], [20.0, 3.0]);
        assert_eq!(at(&e, "b"), [20.0, 0.0], "the corner stays");
        assert!(has(&e, json!({"type": "on", "point": "b", "curve": "bottom"})));
        assert!(has(&e, json!({"type": "on", "point": "b", "curve": "right"})));
        assert!(has(&e, json!({"type": "horizontal_distance", "points": ["a", "b"], "value": 20})));
        assert!(has(&e, json!({"type": "vertical_distance", "points": ["a", "d"], "value": 10})));
        assert!(has(&e, json!({"type": "tangent", "curves": ["bottom", arc]})));
        assert!(has(&e, json!({"type": "tangent", "curves": ["right", arc]})));
        assert!(has(&e, json!({"type": "radius", "arc": arc, "value": 3})));
    }

    /// A click inside the rectangle rounds all four corners: one radius to type, the rest equal
    /// to it; the region is still filled.
    #[test]
    fn a_click_inside_rounds_every_corner() {
        let mut e = rectangle();
        let before = e.json["sketch"].clone();
        click_at(&mut e, [10.0, 5.0], false).unwrap();
        assert!(e.placed.is_ok(), "{:?}", e.placed.as_ref().err());
        let arcs = new_ones(&e, "arcs", &before);
        assert_eq!(arcs.len(), 4, "{arcs:?}");
        let radii = constraints(&e, "radius");
        let [first] = &radii[..] else { panic!("one radius: {radii:?}") };
        assert_eq!(first["value"], json!(3));
        let first = first["arc"].as_str().unwrap();
        let equal = constraints(&e, "equal_radius");
        assert_eq!(equal.len(), 3, "{equal:?}");
        for c in &equal {
            assert_eq!(c["curves"][0], json!(first), "{c}");
        }
        assert!(!e.fill.is_empty(), "still a region");
        for a in &arcs {
            assert_eq!(radius(&e, a), 3.0, "{a}");
        }
    }

    /// The radius is a parameter, `r`: the constraint keeps its name, not the number.
    #[test]
    fn the_size_may_be_an_expression() {
        let mut e = rectangle();
        e.params.insert("r".into(), 3.0);
        e.solve();
        e.draft.fillet = Some((json!("r"), 3.0));
        click_at(&mut e, [20.0, 0.0], false).unwrap();
        assert!(e.placed.is_ok(), "{:?}", e.placed.as_ref().err());
        let radii = constraints(&e, "radius");
        let [r] = &radii[..] else { panic!("one radius: {radii:?}") };
        assert_eq!(r["value"], json!("r"));
    }

    /// Tab turned the tool to chamfers, size 2: a click on the corner cuts it with a straight line
    /// 2 along each side from the corner, no arc.
    #[test]
    fn one_corner_is_chamfered() {
        let mut e = rectangle();
        e.draft.chamfer = true;
        e.draft.fillet = Some((json!(2), 2.0));
        let before = e.json["sketch"].clone();
        click_at(&mut e, [20.0, 0.0], false).unwrap();
        assert!(e.placed.is_ok(), "{:?}", e.placed.as_ref().err());
        assert!(new_ones(&e, "arcs", &before).is_empty());
        let lines = new_ones(&e, "lines", &before);
        let [l] = &lines[..] else { panic!("one line: {lines:?}") };
        let mut tips = ends(&e, "lines", l);
        tips.sort_by(|p, q| p.partial_cmp(q).unwrap());
        assert_eq!(tips, [[18.0, 0.0], [20.0, 2.0]]);
        let distances: Vec<Json> = constraints(&e, "distance");
        assert_eq!(distances.len(), 2, "{distances:?}");
        for d in &distances {
            assert_eq!((d["points"][0].as_str(), &d["value"]), (Some("b"), &json!(2)), "{d}");
        }
    }

    pub(crate) fn dimensioned_rectangle() -> SketchEdit {
        let mut e = editor(
            json!({
                "points":{"p1":[0.,0.],"p2":[4.596273291925466,0.],"p3":[4.596273291925466,4.513457556935818],"p4":[0.,4.513457556935818]},
                "lines":{"l1":{"from":"p1","to":"p2"},"l2":{"from":"p4","to":"p1"},"l3":{"from":"p2","to":"p3"},"l4":{"from":"p3","to":"p4"}},
                "constraints":[{"type":"coincident","points":["p1","origin"]},
                    {"type":"horizontal","line":"l1"},{"type":"vertical","line":"l3"},{"type":"horizontal","line":"l4"},{"type":"vertical","line":"l2"},
                    {"type":"length","line":"l2","value":50.},{"type":"length","line":"l1","value":70.}]
            }),
            false,
        );
        e.json.as_object_mut().unwrap().remove("plane");
        e.solve();
        assert_eq!(at(&e, "p3"), [70., 50.]);
        e.draft.tool = Tool::Fillet;
        e.draft.chamfer = true;
        e.draft.fillet = Some((json!(2.), 2.));
        e.draft.second = Some(super::Second { number: 30., angle: true, value: json!(30.) });
        e
    }

    #[test]
    fn chamfer_keeps_the_dimensioned_rectangle() {
        let mut e = dimensioned_rectangle();
        let before = e.json.clone();
        for corner in [[0., 0.], [70., 0.], [0., 50.], [70., 50.]] {
            click_at(&mut e, corner, false).unwrap();
            assert!(e.placed.is_ok(), "{corner:?}: {:?}", e.placed.as_ref().err());
            assert_eq!(at(&e, "p3"), [70., 50.]);
            e.json = before.clone();
            e.solve();
        }
        click_at(&mut e, [35., 25.], false).unwrap();
        assert!(e.placed.is_ok(), "{:?}", e.placed.as_ref().err());
        assert_eq!(at(&e, "p3"), [70., 50.]);
        assert_eq!(ends(&e, "lines", "l1"), [[2., 0.], [68., 0.]]);
        assert_eq!(ends(&e, "lines", "l2"), [[0., 48.845299], [0., 1.154701]]);
        assert_eq!(constraints(&e, "angle").len(), 4);
        let reopened = SketchEdit::new(e.feature.clone(), e.context.clone(), e.json.clone(), e.params.clone(), None);
        assert_eq!(at(&reopened, "p3"), [70., 50.]);
        assert!(!reopened.fill.is_empty());
    }

    #[test]
    fn asymmetric_chamfer_edits_survive_history() {
        for angle in [false, true] {
            let mut e = dimensioned_rectangle();
            if !angle {
                e.draft.second = Some(super::Second { number: 5., angle, value: json!(5.) });
            }
            let mut session = mcadr_model::Session::default();
            session.execute("add", &e.json).unwrap();
            let cut = click_at(&mut e, [35., 25.], false).unwrap();
            session.execute("edit_sketch", &cut).unwrap();
            let mut history = Vec::new();
            for (kind, old, new) in [("distance", 70., "80"), ("distance", 2., "3"), if angle { ("angle", 30., "45") } else { ("distance", 5., "4") }]
            {
                let index = e.json["sketch"]["constraints"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .position(|c| c["type"] == kind && (c["value"] == old || c["degrees"] == old))
                    .unwrap();
                e.edit_label(&crate::sketch::Pick::Constraint(index), [0., 0.]);
                e.field.as_mut().unwrap().text = new.into();
                let patch = e.commit_field().unwrap();
                session.execute("edit_sketch", &patch).unwrap();
                assert_eq!(at(&e, "p1"), [0., 0.]);
                assert_eq!(at(&e, "p3"), [80., 50.]);
                history.push(session.inspect()["features"][0]["sketch"].clone());
            }
            let offsets = if angle { [[2., 1.154701], [3., 1.732051], [3., 3.]] } else { [[5., 2.], [5., 3.], [4., 3.]] };
            for (cmd, index) in [("undo", 1), ("undo", 0), ("redo", 1), ("redo", 2)] {
                session.execute(cmd, &json!({})).unwrap();
                let saved = session.inspect()["features"][0]["sketch"].clone();
                assert_eq!(saved, history[index]);
                let mut feature = e.json.clone();
                feature["sketch"] = saved;
                let reopened = SketchEdit::new(e.feature.clone(), e.context.clone(), feature, e.params.clone(), None);
                assert!(!reopened.fill.is_empty());
                let [x, y] = offsets[index];
                assert_eq!(at(&reopened, "p1"), [0., 0.]);
                assert_eq!(at(&reopened, "p3"), [80., 50.]);
                assert_eq!(ends(&reopened, "lines", "l1")[0], [x, 0.]);
                assert_eq!(ends(&reopened, "lines", "l2")[1], [0., y]);
            }
        }
    }

    #[test]
    fn contour_chamfers_match_side_lengths_before_trimming() {
        for (w, h) in [(30, 16), (16, 30), (16, 16)] {
            for (a, b, angle) in [(2., 5., false), (5., 2., false), (3., 30., true), (3., 60., true)] {
                for swap in [false, true] {
                    let mut e = sized_rectangle(w, h);
                    let (w, h) = (f64::from(w), f64::from(h));
                    e.draft.chamfer = true;
                    e.draft.fillet = Some((json!(a), a));
                    e.draft.second = Some(super::Second { value: json!(b), number: b, angle });
                    e.draft.swap_chamfer = swap;
                    click_at(&mut e, [w / 2., h / 2.], false).unwrap();
                    assert!(e.placed.is_ok(), "{:?}", e.placed.as_ref().err());
                    let (long, short) = if !angle {
                        (5., 2.)
                    } else if b == 30. {
                        (3., 1.732051)
                    } else {
                        (5.196152, 3.)
                    };
                    let (x, y) = if (w >= h) != swap { (long, short) } else { (short, long) };
                    assert_eq!(ends(&e, "lines", "bottom"), [[x, 0.], [round6(w - x), 0.]]);
                    assert_eq!(ends(&e, "lines", "top"), [[round6(w - x), h], [x, h]]);
                    assert_eq!(ends(&e, "lines", "left"), [[0., round6(h - y)], [0., y]]);
                    assert_eq!(ends(&e, "lines", "right"), [[w, y], [w, round6(h - y)]]);
                    assert_eq!(constraints(&e, "angle").len(), if angle { 4 } else { 0 });
                }
            }
        }
    }

    #[test]
    fn mirrored_contour_rejects_touching_cuts_atomically() {
        let mut e = rectangle();
        e.draft.chamfer = true;
        e.draft.fillet = Some((json!(2), 2.));
        e.draft.second = Some(super::Second { value: json!(5), number: 5., angle: false });
        e.draft.swap_chamfer = true;
        let before = e.json.clone();
        assert!(click_at(&mut e, [10., 5.], false).is_none());
        assert_eq!(e.json, before);
        e.draft.swap_chamfer = false;
        click_at(&mut e, [10., 5.], false).unwrap();
        assert_eq!(ends(&e, "lines", "bottom"), [[5., 0.], [15., 0.]]);
    }

    /// A chamfer of size 2 by a click inside: four new lines, two distances each.
    #[test]
    fn every_corner_is_chamfered() {
        let mut e = rectangle();
        e.draft.chamfer = true;
        e.draft.fillet = Some((json!(2), 2.0));
        let before = e.json["sketch"].clone();
        click_at(&mut e, [10.0, 5.0], false).unwrap();
        assert!(e.placed.is_ok(), "{:?}", e.placed.as_ref().err());
        assert_eq!(new_ones(&e, "lines", &before).len(), 4);
        assert_eq!(constraints(&e, "distance").len(), 8);
        assert!(!e.fill.is_empty(), "still a region");
    }

    /// A radius of 11 on a corner whose side is 10 long does not fit: the click does nothing.
    #[test]
    fn a_radius_too_large_does_nothing() {
        let mut e = rectangle();
        e.draft.fillet = Some((json!(11), 11.0));
        let before = e.json.clone();
        assert!(click_at(&mut e, [20.0, 0.0], false).is_none());
        assert_eq!(e.json, before);
    }

    /// The corner of a line and an arc: a half circle on a diameter, its right end rounded with R2,
    /// the fillet tangent to the circle inside and to the line.
    #[test]
    fn a_line_and_an_arc_meet_in_a_fillet() {
        let mut e = editor(
            json!({"points": {"o": [0, 0], "l": [-10, 0], "r": [10, 0]},
                   "lines": {"bottom": {"from": "l", "to": "r"}},
                   "arcs": {"cap": {"center": "o", "from": "r", "to": "l"}}}),
            false,
        );
        e.draft.tool = Tool::Fillet;
        e.draft.fillet = Some((json!(2), 2.0));
        let before = e.json["sketch"].clone();
        click_at(&mut e, [10.0, 0.0], false).unwrap();
        assert!(e.placed.is_ok(), "{:?}", e.placed.as_ref().err());
        let arcs = new_ones(&e, "arcs", &before);
        let [arc] = &arcs[..] else { panic!("one arc: {arcs:?}") };
        let a = &e.json["sketch"]["arcs"][arc];
        let s = round6(60f64.sqrt());
        assert_eq!(at(&e, a["center"].as_str().unwrap()), [s, 2.0]);
        let mut tips = [at(&e, a["from"].as_str().unwrap()), at(&e, a["to"].as_str().unwrap())];
        tips.sort_by(|p, q| p.partial_cmp(q).unwrap());
        assert_eq!(tips, [[s, 0.0], [round6(9.682_458_365_5), 2.5]]);
        assert!(has(&e, json!({"type": "tangent", "curves": ["bottom", arc]})));
        assert!(has(&e, json!({"type": "tangent", "curves": ["cap", arc]})));
    }

    /// A slot already smooth at all four joints: a click inside has no corner to round.
    #[test]
    fn a_slot_has_no_corners() {
        let mut e = editor(
            json!({"points": {"c1": [0, 0], "c2": [20, 0], "a": [0, -5], "b": [20, -5], "c": [20, 5], "d": [0, 5]},
                   "lines": {"bottom": {"from": "a", "to": "b"}, "top": {"from": "c", "to": "d"}},
                   "arcs": {"right": {"center": "c2", "from": "b", "to": "c"}, "left": {"center": "c1", "from": "d", "to": "a"}},
                   "constraints": [{"type": "tangent", "curves": ["bottom", "right"]}, {"type": "tangent", "curves": ["right", "top"]},
                                   {"type": "tangent", "curves": ["top", "left"]}, {"type": "tangent", "curves": ["left", "bottom"]}]}),
            false,
        );
        e.draft.tool = Tool::Fillet;
        e.draft.fillet = Some((json!(1), 1.0));
        let before = e.json.clone();
        assert!(click_at(&mut e, [10.0, 0.0], false).is_none());
        assert_eq!(e.json, before);
    }

    /// The right side of a rectangle rounded at both its corners, dragged left frame by frame as
    /// a hand drags it: the fillets go with it, each still a quarter turn inside the corner, not
    /// turned inside out round the line's end (sketch_test2: the solver started each frame from
    /// where the fillet was drawn, nearer the inside-out placement the further it went).
    #[test]
    fn fillets_follow_a_dragged_side() {
        let mut e = rectangle();
        // Its width free, for the side to move.
        let width = json!({"type": "horizontal_distance", "points": ["a", "b"], "value": 20});
        e.apply(serde_json::from_value(json!({"remove_constraints": [width]})).unwrap());
        click_at(&mut e, [20.0, 0.0], false).unwrap();
        click_at(&mut e, [20.0, 10.0], false).unwrap();
        e.draft.tool = Tool::Select;
        e.hover = Some(crate::sketch::Pick::Curve("right".into()));
        assert!(e.start_drag([20.0, 5.0]));
        for k in 1..=40 {
            e.drag_to([20.0 - 0.25 * k as f64, 5.0], 0.0);
        }
        e.end_drag();
        assert!(e.placed.is_ok(), "{:?}", e.placed.as_ref().err());
        assert_eq!(ends(&e, "lines", "right")[0][0], 10.0, "the side went to the cursor");
        for a in ["a1", "a2"] {
            let arc = &e.json["sketch"]["arcs"][a];
            let (c, f, t) = (at(&e, arc["center"].as_str().unwrap()), at(&e, arc["from"].as_str().unwrap()), at(&e, arc["to"].as_str().unwrap()));
            let turn = (libm::atan2(t[1] - c[1], t[0] - c[0]) - libm::atan2(f[1] - c[1], f[0] - c[0])).rem_euclid(std::f64::consts::TAU);
            assert!((turn - std::f64::consts::FRAC_PI_2).abs() < 1e-6, "{a} turns {turn}");
            assert!(c[0] < 10.0, "{a}'s centre inside the corner: {c:?}");
        }
    }

    /// An L-shaped outline rounded at every corner, the inner ones too; each side dragged to and
    /// fro by half a millimetre a frame, as a hand drags fast: no fillet ever turns inside out
    /// (D241), and the side gets where the cursor stops, but past where it can go (D242).
    #[test]
    fn fillets_hold_under_a_fast_drag() {
        let mut e = editor(
            json!({"points": {"a": [0, 0], "b": [30, 0], "c": [30, 10], "d": [12, 10], "f": [12, 25], "g": [0, 25]},
                   "lines": {"l1": {"from": "a", "to": "b"}, "l2": {"from": "b", "to": "c"}, "l3": {"from": "c", "to": "d"},
                             "l4": {"from": "d", "to": "f"}, "l5": {"from": "f", "to": "g"}, "l6": {"from": "g", "to": "a"}},
                   "constraints": [{"type": "fix", "point": "a"}, {"type": "horizontal", "line": "l1"}, {"type": "vertical", "line": "l2"},
                                   {"type": "horizontal", "line": "l3"}, {"type": "vertical", "line": "l4"}, {"type": "horizontal", "line": "l5"},
                                   {"type": "vertical", "line": "l6"}]}),
            false,
        );
        e.draft.tool = Tool::Fillet;
        e.draft.fillet = Some((json!(2), 2.0));
        click_at(&mut e, [5.0, 5.0], false).unwrap();
        e.draft.tool = Tool::Select;
        let minor = |e: &SketchEdit| {
            e.json["sketch"]["arcs"].as_object().unwrap().iter().all(|(_, arc)| {
                let p = e.placed.as_ref().unwrap();
                let q = |k: &str| p.solved.points[arc[k].as_str().unwrap()];
                let (c, f, t) = (q("center"), q("from"), q("to"));
                let turn = (libm::atan2(t.y - c.y, t.x - c.x) - libm::atan2(f.y - c.y, f.x - c.x)).rem_euclid(std::f64::consts::TAU);
                turn < std::f64::consts::PI
            })
        };
        assert!(minor(&e));
        for (line, along) in [("l4", [1.0, 0.0]), ("l3", [0.0, 1.0]), ("l2", [1.0, 0.0]), ("l5", [0.0, 1.0])] {
            let p = e.placed.as_ref().unwrap();
            let l = &p.lines[line];
            let (a, b) = (p.solved.points[&l.from], p.solved.points[&l.to]);
            let mid = [(a.x + b.x) / 2.0, (a.y + b.y) / 2.0];
            e.hover = Some(crate::sketch::Pick::Curve(line.into()));
            assert!(e.start_drag(mid), "{line}");
            let mut was = 0.0;
            for k in [3.0, 6.0, 2.0, -3.0, -6.0, 0.0] {
                // Half a millimetre a frame: fast for a part 30 long.
                let n = ((k - was) / 0.5_f64).abs().round() as usize;
                for j in 1..=n {
                    let x = was + (k - was) * j as f64 / n as f64;
                    e.drag_to([mid[0] + along[0] * x, mid[1] + along[1] * x], 0.0);
                    assert!(minor(&e), "{line} dragged by {x}: a fillet turned inside out");
                }
                was = k;
                // It goes to the cursor, but where two fillets would no longer fit on the side
                // between (`l3` down by 6 leaves 4 for two of radius 2): there it stops short.
                let p = e.placed.as_ref().unwrap();
                let now = p.solved.points[&p.lines[line].from];
                let moved = (now.x - a.x) * along[0] + (now.y - a.y) * along[1];
                if (line, k) == ("l3", -6.0) {
                    assert!(-6.0 < moved && moved < -5.0, "{moved}");
                } else {
                    assert!((moved - k).abs() < 1e-9, "{line} dragged by {k} went {moved}");
                }
            }
            e.end_drag();
        }
    }
}
