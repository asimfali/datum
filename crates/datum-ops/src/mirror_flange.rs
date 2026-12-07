//! Reflect a flange onto another edge of the same sheet, then reproduce its closed holes.

use datum_brep::{Body, BrepError, Surface, TopoId};
use datum_math::{Vec2, Vec3};

use crate::cut::{Frame, Reach, cut_profiles_in_frame};
use crate::mirror_cuts::added_holes_on;
use crate::sketch::{SketchPlane, nearly_parallel, within_rounding};
use crate::{Op, Value, face_plane, flange_edges, flange_loops};

pub(crate) fn mirror_flange(feature: TopoId, values: &[&Value], flange: &Op, plane: Option<SketchPlane>) -> Result<Value, BrepError> {
    if let Value::PathFlange(pf) = values[2]
        && pf.rim_base.is_some()
    {
        return Ok(Value::PathFlange(Box::new(crate::flange::path::mirror_rim_flange(feature, values, pf, plane)?)));
    }
    let sheet_body =
        |i: usize| values[i].blank().or_else(|| values[i].body()).ok_or_else(|| BrepError::Sketch("a flange mirror takes sheet bodies".into()));
    let (target, attachment, original) = (sheet_body(0)?, sheet_body(1)?, sheet_body(2)?);
    let mut replay = flange.clone();
    let Op::Flange { edges, extent: crate::flange::Extent::Edge, to_face: None, to, .. } = &mut replay else {
        return Err(BrepError::Unsupported("mirror a full-edge flange without external limits".into()));
    };
    if !to.is_empty() {
        return Err(BrepError::Unsupported("mirror a flange without external limits".into()));
    }
    let [edge] = edges.as_mut_slice() else {
        return Err(BrepError::Unsupported("a mirrored flange must have one attachment edge".into()));
    };
    let source = u128::from_str_radix(edge, 16).map(TopoId).map_err(|_| BrepError::Sketch(format!("`{edge}` is not an edge ID")))?;
    let source_loops = flange_loops(attachment);
    let (contour, ends) = source_loops
        .iter()
        .find_map(|l| l.edges.iter().find(|(id, _)| *id == source).map(|(_, ends)| (l, *ends)))
        .ok_or_else(|| BrepError::LostReference(format!("flange attachment edge {source:?} is missing")))?;
    let other_edges = flange_edges(target);
    let size = ends.iter().chain(other_edges.iter().flat_map(|(_, ends)| ends)).flat_map(|p| p.to_array()).fold(1.0_f64, |a, b| a.max(b.abs()));
    let zero = |v: Vec3| v.to_array().into_iter().all(|x| within_rounding(x, size));
    let matches = |a: [Vec3; 2], b: [Vec3; 2]| (zero(a[0] - b[0]) && zero(a[1] - b[1])) || (zero(a[0] - b[1]) && zero(a[1] - b[0]));
    let center = |[a, b]: [Vec3; 2]| (a + b) * 0.5;
    let line = ends[1] - ends[0];
    let plane = if let Some(plane) = plane {
        plane
    } else {
        let side = face_plane(attachment, &format!("{:?}", contour.face))?;
        let mut candidates = contour.edges.iter().filter_map(|&(id, points)| {
            let delta = center(points) - center(ends);
            if id == source
                || !other_edges.iter().any(|(other, _)| *other == id)
                || zero(delta)
                || !nearly_parallel(delta, line.cross(side.normal))
                || !matches(ends.map(|p| p + delta), points)
            {
                return None;
            }
            Some(SketchPlane { origin: center(ends) + delta * 0.5, x_axis: line, normal: delta })
        });
        let plane = candidates.next().ok_or_else(|| BrepError::Sketch("no matching opposite sheet edge: choose a mirror plane".into()))?;
        if candidates.next().is_some() {
            return Err(BrepError::Sketch("several opposite sheet edges match: choose a mirror plane".into()));
        }
        plane
    };
    let reflect_dir = |v: Vec3| v - plane.normal * (2.0 * v.dot(plane.normal) / plane.normal.dot(plane.normal));
    let reflect = |v: Vec3| plane.origin + reflect_dir(v - plane.origin);
    let reflected = ends.map(reflect);
    let mut edge_matches = other_edges.iter().filter(|(id, points)| *id != source && matches(reflected, *points));
    let (opposite, _) = edge_matches.next().ok_or_else(|| BrepError::Sketch("no sheet edge coincides with the reflected attachment".into()))?;
    if edge_matches.next().is_some() {
        return Err(BrepError::Sketch("several sheet edges coincide with the reflected attachment".into()));
    }
    *edge = format!("{opposite:?}");
    let value = replay.eval(feature, &[values[0]])?;
    if values.len() == 3 {
        return Ok(value);
    }
    let grown =
        value.blank().or_else(|| value.body()).ok_or_else(|| BrepError::Invalid("the mirrored flange did not produce a sheet body".into()))?;
    let drilled = sheet_body(values.len() - 1)?;
    let find_face = |body: &Body, id: TopoId| body.faces().binary_search_by_key(&id, |f| f.id).ok();
    let mut walls = original.faces().iter().filter(|wall| {
        matches!(wall.surface, Surface::Plane(_)) && find_face(drilled, wall.id).is_some_and(|f| drilled.faces()[f].loop_count > wall.loop_count)
    });
    let wall = walls.next().ok_or_else(|| BrepError::Unsupported("the selected cuts must add closed holes to the flange wall".into()))?;
    let [o, x, y, z] = face_plane(original, &format!("{:?}", wall.id))?.axes()?;
    if std::iter::once(wall)
        .chain(walls)
        .any(|f| find_face(attachment, f.id).is_some() || !f.surface.plane().is_some_and(|p| nearly_parallel(p.normal, z)))
    {
        return Err(BrepError::Unsupported("selected holes must lie on the same flange wall".into()));
    }
    let source_frame = Frame::Plane { o, x, y, z };
    let mut holes = added_holes_on(original, original, drilled, wall.id, source_frame)?;
    let reflected_normal = reflect_dir(z);
    let reflected_origin = reflect(o);
    let (i, target_face) = grown
        .faces()
        .iter()
        .enumerate()
        .find(|(_, f)| {
            find_face(target, f.id).is_none()
                && f.surface.plane().is_some_and(|p| {
                    p.normal.dot(reflected_normal) > 0.0
                        && nearly_parallel(p.normal, reflected_normal)
                        && within_rounding((p.origin - reflected_origin).dot(reflected_normal), size.max(p.origin.dot(p.origin).sqrt()))
                })
        })
        .ok_or_else(|| BrepError::LostReference("could not find the reflected flange wall".into()))?;
    let target_face_id = target_face.id;
    let [at, ex, ey, ez] = face_plane(grown, &format!("{target_face_id:?}"))?.axes()?;
    let project = |p: Vec2| {
        let d = reflect(o + x * p.x + y * p.y) - at;
        Vec2::new(d.dot(ex), d.dot(ey))
    };
    let id = |role, from| TopoId::derive(role).id(feature).id(from).finish();
    for ring in &mut holes {
        ring.vertices.iter_mut().for_each(|v| *v = [id("flange.mirror.front", v[0]), id("flange.mirror.back", v[0])]);
        ring.sides.iter_mut().for_each(|v| *v = id("flange.mirror.hole", *v));
        ring.points.iter_mut().for_each(|p| *p = project(*p));
        for arc in ring.arcs.iter_mut().flatten() {
            arc.center = project(arc.center);
            arc.ccw = !arc.ccw;
        }
        if !ring.counterclockwise() {
            *ring = ring.reversed();
        }
    }
    if let Value::Formed(sheet) = &value {
        let body_face =
            find_face(&sheet.body, target_face_id).ok_or_else(|| BrepError::LostReference("could not find the reflected flange wall".into()))?;
        let cut_body = cut_profiles_in_frame(&sheet.body, body_face, Frame::Plane { o: at, x: ex, y: ey, z: ez }, Reach::Sheet, &holes, &[])?;
        let cut_blank = cut_profiles_in_frame(&sheet.blank, i, Frame::Plane { o: at, x: ex, y: ey, z: ez }, Reach::Sheet, &holes, &[])?;
        return Ok(Value::Formed(Box::new(crate::rib::Formed {
            body: cut_body,
            blank: cut_blank,
            imprints: sheet.imprints.clone(),
            stamp_cuts: sheet.stamp_cuts.clone(),
        })));
    }
    Ok(Value::Body(cut_profiles_in_frame(grown, i, Frame::Plane { o: at, x: ex, y: ey, z: ez }, Reach::Sheet, &holes, &[])?))
}
