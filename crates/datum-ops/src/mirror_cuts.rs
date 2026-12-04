//! Mirror closed holes made by planar through-sheet cuts.

use std::collections::BTreeSet;

use datum_brep::{Body, BrepError, Ix, ProfileLoop, Surface, TopoId};
use datum_math::Vec2;

use crate::Value;
use crate::cut::{Frame, Reach, cut_profiles, outline};
use crate::sketch::{Placed, SketchPlane};

pub(crate) fn mirror_cuts(feature: TopoId, target: &Body, sources: &[&Value], plane: &SketchPlane) -> Result<Body, BrepError> {
    let (sources, remainder) = sources.as_chunks::<3>();
    if sources.is_empty() || !remainder.is_empty() {
        return Err(BrepError::Invalid("mirror cuts: each source takes the cut result, input body and sketch".into()));
    }

    let mut result = None;
    for [after, before, sketch] in sources {
        let (Some(after), Some(before), Some(sketch)) = (after.body(), before.body(), sketch.sketch()) else {
            return Err(BrepError::Invalid("mirror cuts: each source takes the cut result, input body and sketch".into()));
        };
        let current = result.as_ref().unwrap_or(target);
        let profiles = mirrored_profiles(feature, current, before, after, sketch, plane)?;
        result = Some(cut_profiles(current, sketch, Reach::Sheet, &profiles, &[])?);
    }
    result.ok_or_else(|| BrepError::Invalid("mirror cuts: select at least one cut".into()))
}

fn mirrored_profiles(
    feature: TopoId,
    target: &Body,
    before: &Body,
    after: &Body,
    sketch: &Placed,
    plane: &SketchPlane,
) -> Result<Vec<ProfileLoop>, BrepError> {
    let [o, x, y, z] = sketch.frame;
    let normal = plane.normal;
    let normal_squared = normal.dot(normal);
    if !normal_squared.is_finite() || normal_squared <= 0.0 {
        return Err(BrepError::Degenerate("mirror cuts: the reflection plane has no normal".into()));
    }
    if normal.dot(z) != 0.0 {
        return Err(BrepError::Unsupported("mirror cuts: the reflection plane must be perpendicular to the sheet face".into()));
    }

    let project = |p: Vec2| {
        let at = o + x * p.x + y * p.y;
        let reflected = at - normal * (2.0 * normal.dot(at - plane.origin) / normal_squared);
        let relative = reflected - o;
        Vec2::new(relative.dot(x), relative.dot(y))
    };
    let derive = |role, id| TopoId::derive(role).id(feature).id(id).finish();
    let mut profiles = added_holes(target, before, after, sketch)?;
    for ring in &mut profiles {
        ring.vertices.iter_mut().for_each(|v| *v = [derive("mirror.cut.entry", v[0]), derive("mirror.cut.exit", v[0])]);
        ring.sides.iter_mut().for_each(|id| *id = derive("mirror.cut.wall", *id));
        ring.points.iter_mut().for_each(|p| *p = project(*p));
        for arc in ring.arcs.iter_mut().flatten() {
            arc.center = project(arc.center);
            arc.ccw = !arc.ccw;
        }
        if !ring.counterclockwise() {
            *ring = ring.reversed();
        }
    }
    Ok(profiles)
}

/// Closed holes a feature added on the sketch's plane, with their existing topology IDs.
pub(crate) fn added_holes(target: &Body, before: &Body, after: &Body, sketch: &Placed) -> Result<Vec<ProfileLoop>, BrepError> {
    let face_id = sketch
        .face
        .filter(|_| sketch.developed.is_none())
        .ok_or_else(|| BrepError::Unsupported("the source must lie on a planar sheet face".into()))?;
    let [o, x, y, z] = sketch.frame;
    added_holes_on(target, before, after, face_id, Frame::Plane { o, x, y, z })
}

pub(crate) fn added_holes_on(target: &Body, before: &Body, after: &Body, face_id: TopoId, frame: Frame) -> Result<Vec<ProfileLoop>, BrepError> {
    let (old_index, _) = planar_face(before, face_id)?;
    let (new_index, source) = planar_face(after, face_id)?;
    let (_, entry) = planar_face(target, face_id)?;
    if source.normal != entry.normal || source.normal.dot(source.origin - entry.origin) != 0.0 {
        return Err(BrepError::Unsupported("mirror cuts: the source face has moved since the cut".into()));
    }

    let old_edges: BTreeSet<_> = before.face_loops(old_index).flat_map(|l| ring_edges(before, l)).collect();
    let new_edges: BTreeSet<_> = after.face_loops(new_index).flat_map(|l| ring_edges(after, l)).collect();
    if !old_edges.is_subset(&new_edges) {
        return Err(BrepError::Unsupported("mirror cuts: the source cut changes a boundary of the sheet face".into()));
    }

    let mut profiles = Vec::new();
    for (l, mut ring) in after.face_loops(new_index).zip(outline(after, new_index, &frame)?).skip(1) {
        let edges: Vec<_> = ring_edges(after, l).collect();
        if edges.iter().any(|id| old_edges.contains(id)) {
            if edges.iter().any(|id| !old_edges.contains(id)) {
                return Err(BrepError::Unsupported("mirror cuts: the source cut changes an existing hole".into()));
            }
            continue;
        }
        if ring.points.len() != edges.len() {
            return Err(BrepError::Degenerate("mirror cuts: a contour collapses in the sheet plane".into()));
        }

        ring.vertices = after
            .loop_half_edges(l)
            .map(|h| {
                let id = after.vertices()[after.half_edges()[h as usize].origin as usize].id;
                [id, id]
            })
            .collect();
        ring.sides = edges;
        profiles.push(ring);
    }
    if profiles.is_empty() {
        return Err(BrepError::Unsupported("mirror cuts: the source cut adds no closed holes on its planar face".into()));
    }
    Ok(profiles)
}

fn planar_face(body: &Body, face: TopoId) -> Result<(Ix, datum_brep::Plane), BrepError> {
    let index = body
        .faces()
        .binary_search_by_key(&face, |f| f.id)
        .map_err(|_| BrepError::LostReference(format!("mirror cuts: sheet face {face:?} is missing")))?;
    let Surface::Plane(plane) = body.faces()[index].surface else {
        return Err(BrepError::Unsupported("mirror cuts: the source cut must start on a planar face".into()));
    };
    Ok((index as Ix, plane))
}

fn ring_edges(body: &Body, ring: Ix) -> impl Iterator<Item = TopoId> + '_ {
    body.loop_half_edges(ring).map(|h| body.edges()[body.half_edges()[h as usize].edge as usize].id)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{FlatPiece, Op, OriginPlane, unfold};
    use datum_brep::cuboid;
    use datum_math::Vec3;
    use serde_json::json;

    #[test]
    fn mirrors_two_sheet_cuts_as_distinct_circles_in_the_blank() {
        fn id(name: &str) -> TopoId {
            TopoId::derive(name).finish()
        }
        let top_normal = Vec3::new(0.0, 0.0, 1.0);
        let plate = cuboid(id("plate"), Vec3::new(-25.0, -20.0, -2.0), Vec3::new(25.0, 20.0, 0.0)).unwrap();
        let top = plate.faces().iter().find(|f| f.surface.plane().is_some_and(|p| p.normal == top_normal)).unwrap().id;
        let top = format!("{top:?}");
        let plate = Value::Body(plate);
        let cut: Op = serde_json::from_value(json!({"op":"extrude", "mode":"cut", "wall":true, "through":true})).unwrap();
        let drill = |name: &str, input: &Value, center: [f64; 2]| {
            let sketch_name = format!("{name}.sketch");
            let op: Op = serde_json::from_value(json!({
                "op":"sketch", "face":top, "sketch": {
                    "points":{"c":center}, "circles":{"hole":{"center":"c", "diameter":4}}
                }
            }))
            .unwrap();
            let sketch = op.eval(id(&sketch_name), &[input]).unwrap();
            let body = cut.eval(id(name), &[input, &sketch]).unwrap();
            (body, sketch)
        };
        let (first, sketch_a) = drill("cut_a", &plate, [-10.0, -6.0]);
        let (second, sketch_b) = drill("cut_b", &first, [-8.0, 6.0]);
        let target = second.body().unwrap();
        let sources = [&first, &plate, &sketch_a, &second, &first, &sketch_b];
        let reflected = mirror_cuts(id("mirror"), target, &sources, &OriginPlane::Yz.plane()).unwrap();
        reflected.validate().unwrap();
        assert!(target.faces().iter().all(|f| reflected.faces().iter().any(|g| f.id == g.id)));

        let flat = unfold(&reflected, &top, 0.44).unwrap();
        let mut circles: Vec<_> = flat
            .pieces
            .iter()
            .filter_map(|p| match p {
                FlatPiece::Circle { center, radius } => Some((center.x, center.y, *radius)),
                _ => None,
            })
            .collect();
        circles.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(circles.iter().map(|&(x, y, _)| (x, y)).collect::<Vec<_>>(), [(15.0, 14.0), (17.0, 26.0), (33.0, 26.0), (35.0, 14.0)]);
        assert!(circles.iter().all(|&(_, _, radius)| (radius - 2.0).abs() < 1e-9));
        assert!(matches!(mirror_cuts(id("invalid_plane"), target, &sources, &OriginPlane::Xy.plane()), Err(BrepError::Unsupported(_))));
    }
}
