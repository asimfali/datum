use std::collections::BTreeMap;

use datum_brep::{
    Arc, Body, BrepError, Curve, CurveSpec, Cylinder, Development, FaceSpec, Plane, ProfileArc, Rolled, Surface, TopoId, Vertex, build_with_curves,
};
use datum_math::{Rigid, Vec2, Vec3};

use super::{BendDims, bend_imprint, bend_outline, flat};
use crate::sketch::Placed;

#[derive(Clone, Copy, PartialEq)]
enum Region {
    Fixed,
    Bend,
    Moving,
}

fn key(p: Vec2) -> [u64; 2] {
    [p.x, p.y].map(|x| if x == 0.0 { 0 } else { x.to_bits() })
}

pub(crate) fn form(feature: TopoId, body: &Body, sketch: &Placed, line: &str, dims: BendDims, flip: bool) -> Result<Body, BrepError> {
    let imprint = bend_imprint(body, sketch, line, dims)?;
    let blank = &imprint.blank;
    let (_, axis) = bend_outline(body, sketch, line)?;
    let left = blank.moving.first().is_some_and(|p| p.left);
    let [o, x, y, z] = sketch.frame;
    let along = x * axis.along.x + y * axis.along.y;
    let toward = z.cross(along) * if left { 1.0 } else { -1.0 };
    let origin = imprint.layers(axis.a)[0] - toward * (blank.allowance * 0.5);
    let radius = crate::sheet::bend_radius(dims.angle, dims.radius, dims.thickness);
    let radii = if flip { [radius + dims.thickness, radius] } else { [radius, radius + dims.thickness] };
    let start = if flip { z } else { -z };
    let angle = dims.angle.to_radians();
    let dev = Development {
        origin: origin - start * radii[0],
        axis: start.cross(toward),
        start,
        neutral: crate::unfold::neutral(radii[0], radii[1], dims.k_factor),
    };
    let exit = blank.allowance;
    let rot = Rigid::rotation(dev.axis, angle);
    let half_turn = dims.angle == 180.0;
    let exit_radial = if half_turn { -start } else { dev.radial(exit) };
    let moving_start = dev.origin + exit_radial * radii[0];
    let moving_normal = if half_turn { -z } else { rot.apply_vector(z) };
    let moving_direction = if half_turn { -toward } else { rot.apply_vector(toward) };
    let original = |p: Vec3| {
        let q = p - o;
        key(Vec2::new(q.dot(x), q.dot(y)))
    };
    let vertex = |id: TopoId| body.vertices().binary_search_by_key(&id, |v| v.id).ok().map(|i| body.vertices()[i].point);
    let mut ids = BTreeMap::new();
    let invalid = || BrepError::Degenerate("bend: invalid boundary correspondence".into());
    for rim in imprint.rims.iter().flatten() {
        for end in 0..2 {
            let pair = rim.vertices.map(|v| v[end]);
            ids.insert(original(vertex(pair[0]).ok_or_else(invalid)?), pair);
        }
    }
    let mut tangencies = BTreeMap::new();
    for (panels, u, tag) in [(&blank.fixed, 0.0, "bend.entry"), (&blank.moving, exit, "bend.exit")] {
        for panel in panels {
            let n = panel.outer.points.len();
            for (i, &seam) in panel.seams.iter().enumerate() {
                if seam.is_none() {
                    continue;
                }
                for (end, (v, edge)) in [(i, (i + n - 1) % n), ((i + 1) % n, (i + 1) % n)].into_iter().enumerate() {
                    let k = key(panel.outer.points[v]);
                    let rim = imprint.rim(panel, 0, edge).ok_or_else(invalid)?;
                    tangencies.insert(k, u);
                    ids.entry(k).or_insert_with(|| {
                        [0, 1].map(|layer| TopoId::derive(tag).id(feature).id(rim.edges[layer as usize]).index(end as u64).finish())
                    });
                }
            }
        }
    }

    let regions = [(Region::Fixed, &blank.fixed), (Region::Moving, &blank.moving), (Region::Bend, &blank.bands)];
    // Pieces along one original wall retain its direction and lineage on the blank.
    let mut walls = BTreeMap::new();
    let mut links: BTreeMap<_, BTreeMap<_, _>> = BTreeMap::new();
    for (_, panels) in regions {
        for panel in panels {
            for (ring, profile) in std::iter::once(&panel.outer).chain(&panel.holes).enumerate() {
                for (i, &p) in profile.points.iter().enumerate() {
                    if let Some(rim) = imprint.rim(panel, ring, i) {
                        let q = profile.points[(i + 1) % profile.points.len()];
                        if links.entry(rim.wall).or_default().insert(key(p), key(q)).is_some() {
                            return Err(invalid());
                        }
                    }
                }
            }
        }
    }
    for rim in imprint.rims.iter().flatten() {
        let [a, b] = rim.vertices[0].map(|v| vertex(v).map(original));
        let (Some(mut p), Some(end)) = (a, b) else { return Err(invalid()) };
        let mut id = rim.wall;
        let mut path = links.remove(&rim.wall).ok_or_else(invalid)?;
        while let Some(q) = path.remove(&p) {
            walls.insert((rim.wall, p), id);
            p = q;
            id = crate::unfold::next_piece(id);
        }
        if p != end || !path.is_empty() {
            return Err(invalid());
        }
    }

    let uv = |p: Vec2| {
        let f = flat(&axis, p);
        let u = tangencies.get(&key(p)).copied().unwrap_or(blank.allowance * 0.5 + if left { f.y } else { -f.y });
        Vec2::new(u, f.x * if dev.axis.dot(along) > 0.0 { 1.0 } else { -1.0 })
    };
    let position = |region: Region, p: Vec2, layer: usize| match region {
        Region::Fixed => imprint.layers(p)[layer],
        Region::Bend => dev.point(uv(p), radii[layer]),
        Region::Moving => {
            let q = uv(p);
            let at = dev.origin + dev.axis * q.y + exit_radial * radii[layer];
            at + moving_direction * (q.x - exit)
        }
    };
    let mut vertices = BTreeMap::new();
    let mut faces = Vec::new();
    let mut face_sources = Vec::new();
    let mut curves = Vec::new();
    for (region, panels) in regions {
        for (panel_index, panel) in panels.iter().enumerate() {
            let rings = std::iter::once(&panel.outer).chain(&panel.holes);
            let mut loops = [Vec::new(), Vec::new()];
            let normal = if region == Region::Fixed { z } else { moving_normal };
            for (ring, profile) in rings.enumerate() {
                let points: Vec<_> = profile.points.iter().map(|&p| ids.get(&key(p)).copied().ok_or_else(invalid)).collect::<Result<_, _>>()?;
                let n = points.len();
                for (i, &p) in profile.points.iter().enumerate() {
                    for (layer, &id) in points[i].iter().enumerate() {
                        vertices.entry(id).or_insert_with(|| position(region, p, layer));
                    }
                    let next = (i + 1) % n;
                    let q = profile.points[next];
                    if let Some(rim) = imprint.rim(panel, ring, i) {
                        let id = *walls.get(&(rim.wall, key(p))).ok_or_else(invalid)?;
                        let [a, b] = [points[i], points[next]];
                        let surface = if region == Region::Bend {
                            let mirrored = toward.cross(dev.axis).dot(z) < 0.0;
                            let piece = Rolled {
                                dev,
                                from: uv(p),
                                to: uv(q),
                                arc: profile.arc(i).map(|a| ProfileArc { center: uv(a.center), ccw: a.ccw != mirrored }),
                                trace: None,
                            };
                            for layer in 0..2 {
                                curves.push(CurveSpec { from: a[layer], to: b[layer], curve: Curve::Rolled { piece, radius: radii[layer] } });
                            }
                            Surface::Wall(if mirrored { piece } else { piece.reversed() })
                        } else if let Some(arc) = profile.arc(i) {
                            let radius = libm::hypot(p.x - arc.center.x, p.y - arc.center.y);
                            let axis = normal * if arc.ccw { 1.0 } else { -1.0 };
                            for layer in 0..2 {
                                let center = position(region, arc.center, layer);
                                curves.push(CurveSpec { from: a[layer], to: b[layer], curve: Curve::Arc(Arc { center, axis, radius }) });
                            }
                            Surface::Cylinder(Cylinder { origin: position(region, arc.center, 0), axis: normal, radius, convex: arc.ccw })
                        } else {
                            let from = position(region, p, 0);
                            let to = position(region, q, 0);
                            Surface::Plane(Plane { origin: from, normal: (to - from).cross(normal) })
                        };
                        face_sources.push((id, (region == Region::Fixed).then_some(rim.wall)));
                        faces.push(FaceSpec { id, surface, loops: vec![vec![a[0], a[1], b[1], b[0]]] });
                    }
                }
                for layer in 0..2 {
                    let mut boundary: Vec<_> = points.iter().map(|p| p[layer]).collect();
                    if layer == 1 {
                        boundary.reverse();
                    }
                    loops[layer].push(boundary);
                }
            }
            for (layer, loops) in loops.into_iter().enumerate() {
                let source = imprint.faces[layer];
                let id = if region == Region::Fixed && panel_index == 0 {
                    source
                } else {
                    let first = loops[0].iter().min().copied().ok_or_else(|| BrepError::Degenerate("bend: empty panel".into()))?;
                    let tag = match region {
                        Region::Fixed => "bend.fixed",
                        Region::Moving => "bend.panel",
                        Region::Bend => "bend.cylinder",
                    };
                    TopoId::derive(tag).id(feature).id(source).id(first).finish()
                };
                let surface = if region == Region::Bend {
                    Surface::Cylinder(Cylinder { origin: dev.origin, axis: dev.axis, radius: radii[layer], convex: (layer == 1) != flip })
                } else {
                    let origin = if region == Region::Moving { moving_start } else { origin };
                    let thickness = dims.thickness;
                    Surface::Plane(Plane {
                        origin: if layer == 0 { origin } else { origin - normal * thickness },
                        normal: if layer == 0 { normal } else { -normal },
                    })
                };
                face_sources.push((id, (region == Region::Fixed).then_some(source)));
                faces.push(FaceSpec { id, surface, loops });
            }
        }
    }
    Ok(build_with_curves(vertices.into_iter().map(|(id, point)| Vertex { id, point }).collect(), faces, curves)?.with_face_sources(face_sources))
}
