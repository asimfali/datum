use super::{DrawingView, SELECTED, dimensions::view_label};
use mcadr_math::Vec3;
use mcadr_model::drawing::{ProjectionPreview, SupportError, ViewReference, deletion::ViewDeletion};
use serde_json::json;
pub(crate) enum Control {
    Pick,
    Plane(DirectionPick),
    Delete(serde_json::Value),
}

use egui::{Pos2, Rect, Stroke};
use mcadr_model::drawing::{DrawingPage, DrawingView as View, ProjectionDirection, dimensions::DimensionView, resolve_view_links};

#[derive(Clone, Debug)]
pub(crate) enum DirectionPick {
    Cube([i8; 3]),
    Origin(mcadr_ops::OriginPlane),
    Work(String),
    Face { body: String, face: mcadr_brep::TopoId, point: Vec3 },
}

/// The compact origin and work plane menu, with the planes named by `work_planes`.
pub(super) fn plane_menu<'a>(ui: &mut egui::Ui, i18n: &crate::i18n::I18n, work_planes: impl IntoIterator<Item = &'a str>) -> Option<DirectionPick> {
    let mut picked = None;
    ui.menu_button(i18n.t("drawing-view-planes", "Planes"), |ui| {
        for base in mcadr_ops::OriginPlane::ALL {
            if ui.button(base.name()).clicked() {
                picked = Some(DirectionPick::Origin(base));
                ui.close();
            }
        }
        let mut planes = work_planes.into_iter().peekable();
        if planes.peek().is_some() {
            ui.separator();
        }
        for name in planes {
            if ui.button(name).clicked() {
                picked = Some(DirectionPick::Work(name.to_owned()));
                ui.close();
            }
        }
    });
    picked
}

struct Root {
    sheet: String,
    view: View,
    marker: Option<Vec3>,
    projection: std::sync::Arc<ProjectionPreview>,
}

#[derive(Default)]
pub(super) struct Tool {
    selected: Option<(String, DimensionView)>,
    picking: Option<(String, Option<DimensionView>)>,
    root: Option<Root>,
    deletion: Option<ViewDeletion>,
    error: Option<SupportError>,
    action: Option<Action>,
    pending_projection: Option<std::sync::Arc<ProjectionPreview>>,
    detached: bool,
}

#[derive(Clone, Copy)]
enum Action {
    Move,
    Add(ProjectionDirection),
}

impl DrawingView {
    /// The view picked on a sheet by the views tool, with its sheet.
    pub(crate) fn selected<'a>(&self, pages: &'a [DrawingPage]) -> Option<(&'a DrawingPage, View)> {
        let tool = self.placement.as_ref()?;
        pages.iter().find_map(|page| tool.selected_on(page).map(|view| (page, view)))
    }

    pub(crate) fn placing_view(&self) -> bool {
        self.placement.is_some()
    }

    pub(crate) fn cancel_views(&mut self) {
        self.placement = None;
    }

    pub(crate) fn wants_direction(&self) -> bool {
        self.placement.as_ref().is_some_and(|tool| tool.picking.is_some())
    }

    pub(crate) fn pick_direction(&mut self, pages: &[DrawingPage], pick: DirectionPick) -> Result<Option<serde_json::Value>, ()> {
        let scale = self.scale;
        let tool = self.placement.as_mut().ok_or(())?;
        let (sheet, existing) = tool.picking.as_ref().ok_or(())?;
        let page = pages.iter().find(|p| p.name == *sheet).ok_or(())?;
        let mut support = None;
        let mut plane = None;
        let mut marker = None;
        let direction = match pick {
            DirectionPick::Cube(d) => ProjectionDirection::from_cube(d),
            DirectionPick::Origin(base) => ProjectionDirection::from_plane(&base.plane()),
            DirectionPick::Work(name) => {
                let &(id, dir) = page.work_planes.get(&name).ok_or(())?;
                plane = Some(id);
                dir
            }
            DirectionPick::Face { body, face, point } => {
                if page.body_name.as_ref() != Some(&body) {
                    tool.error = Some(SupportError::WrongBody);
                    return Err(());
                }
                let id = ViewReference(face);
                support = Some(id);
                marker = Some(point);
                page.face_direction(id).map_err(|error| {
                    tool.error = Some(error);
                })?
            }
        };
        if let Some(key) = existing {
            let mut views = page.views.clone();
            let view = views.iter_mut().find(|v| v.key() == *key && v.parent.is_none()).ok_or(())?;
            if view.direction != direction {
                tool.error = Some(SupportError::DirectionChanged);
                return Err(());
            }
            view.support = support;
            view.plane = plane;
            self.placement = None;
            return Ok(Some(json!({"sheet":page.name,"views":views})));
        }
        let id = next_id(&page.views).ok_or(())?;
        let projection = page.prepare_projection(direction).map_err(|_| {
            tool.error = Some(SupportError::UnsupportedDirection);
        })?;
        let scale = scale.unwrap_or_else(|| projection.initial_scale(page));
        let view = View {
            id: Some(id),
            direction,
            parent: None,
            section: None,
            auxiliary: None,
            local: None,
            detail: None,
            side: None,
            legacy_key: None,
            detached: false,
            support,
            plane,
            scale,
            origin: [0.; 2],
        };
        tool.root = Some(Root { sheet: sheet.clone(), view, marker, projection });
        tool.picking = None;
        tool.error = None;
        Ok(None)
    }

    pub(crate) fn view_controls(&mut self, ui: &mut egui::Ui, i18n: &crate::i18n::I18n, pages: &[DrawingPage]) -> Option<Control> {
        if !pages.iter().any(|p| p.body_name.is_some()) {
            self.placement = None;
            return None;
        }
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.cancel_views();
        }
        for page in pages {
            for (&key, &reason) in &page.lost_supports {
                ui.colored_label(ui.visuals().error_fg_color, format!("{} · {} · {}", page.name, view_label(i18n, key), support_error(i18n, reason)));
            }
        }
        let mut command = None;
        ui.horizontal_wrapped(|ui| {
            if ui.selectable_label(self.placing_view(), i18n.t("drawing-views", "Views")).clicked() {
                self.placement = self.placement.is_none().then(Tool::default);
                self.dimension = None;
                self.repair = None;
            }
            let Some(tool) = &mut self.placement else { return };
            if let Some(deletion) = &tool.deletion {
                let mut cancel = false;
                let dialog = egui::Modal::new(egui::Id::new("drawing_delete_view")).show(ui.ctx(), |ui| {
                    ui.heading(&deletion.sheet);
                    ui.label(i18n.t("drawing-view-confirm", "Delete these views and dimensions? Dimension positions in mm"));
                    egui::ScrollArea::vertical().max_height(260.).show(ui, |ui| {
                        for view in &deletion.views {
                            ui.strong(view_label(i18n, view.key()));
                            for dim in deletion.dimensions.iter().filter(|d| d.view() == view.key()) {
                                let [x, y] = dim.placement();
                                ui.label(format!("({x:.1}, {y:.1})"));
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        cancel = ui.button(i18n.t("cancel", "Cancel")).clicked();
                        if ui.button(i18n.t("drawing-view-delete", "Delete")).clicked() {
                            command = Some(Control::Delete(json!({"sheet":deletion.sheet,"view":deletion.views[0].key(),"confirm":deletion})));
                        }
                    });
                });
                if cancel || dialog.should_close() {
                    tool.deletion = None;
                }
                return;
            }
            if let Some((sheet, _)) = &tool.picking {
                if let Some(body) = pages.iter().find(|page| page.name == *sheet).and_then(|p| p.body_name.as_ref()) {
                    ui.strong(format!("{sheet} · {body}"));
                }
                ui.label(i18n.t("drawing-view-pick", "Pick on the cube, a plane or a planar face · Esc to cancel"));
                let names = pages.iter().find(|p| p.name == *sheet).map(|page| page.work_planes.keys().map(String::as_str)).into_iter().flatten();
                if let Some(pick) = plane_menu(ui, i18n, names) {
                    command = Some(Control::Plane(pick));
                }
                if let Some(error) = tool.error {
                    ui.colored_label(ui.visuals().error_fg_color, support_error(i18n, error));
                }
                return;
            }
            if tool.root.is_some() {
                ui.label(i18n.t("drawing-view-place", "Click to place · Esc to cancel"));
                return;
            }
            let Some((page, view)) = pages.iter().find_map(|page| tool.selected_on(page).map(|v| (page, v))) else {
                *tool = Tool::default();
                ui.label(i18n.t("drawing-view-select", "Select a view on the sheet"));
                for page in pages.iter().filter(|p| p.body_name.is_some()) {
                    if ui.button(format!("{} · {}", i18n.t("drawing-view-root", "New view from 3D"), page.name)).clicked() {
                        tool.picking = Some((page.name.clone(), None));
                        command = Some(Control::Pick);
                    }
                }
                return;
            };
            ui.strong(view_label(i18n, view.key()));
            if view.parent.is_none() && ui.button(i18n.t("drawing-view-support", "Choose support in 3D")).clicked() {
                tool.action = None;
                tool.picking = Some((page.name.clone(), Some(view.key())));
                command = Some(Control::Pick);
            }
            if ui.button(i18n.t("drawing-view-delete", "Delete")).clicked() {
                tool.action = None;
                tool.deletion = page.view_deletion(view.key());
            }
            if ui.selectable_label(matches!(tool.action, Some(Action::Move)), i18n.t("drawing-view-move", "Move")).clicked() {
                tool.action = Some(Action::Move);
                tool.detached = view.detached;
            }
            for (direction, label) in super::creation::projection_options(view.direction, i18n) {
                if ui.selectable_label(matches!(tool.action, Some(Action::Add(d)) if d == direction), format!("+ {label}")).clicked() {
                    match page.prepare_projection(direction) {
                        Ok(projection) => {
                            tool.pending_projection = Some(projection);
                            tool.error = None;
                            tool.action = Some(Action::Add(direction));
                            tool.detached = false;
                        }
                        Err(_) => tool.error = Some(SupportError::UnsupportedDirection),
                    }
                }
            }
            if let Some(error) = tool.error {
                ui.colored_label(ui.visuals().error_fg_color, support_error(i18n, error));
            }
            if let Some(action) = tool.action {
                if view.parent.is_some() || matches!(action, Action::Add(_)) {
                    ui.checkbox(&mut tool.detached, i18n.t("drawing-view-detach", "Free placement"));
                }
                ui.label(i18n.t("drawing-view-place", "Click to place · Esc to cancel"));
            }
        });
        if matches!(command, Some(Control::Delete(_))) {
            self.cancel_views();
        }
        command
    }
}

pub(super) fn support_error(i18n: &crate::i18n::I18n, reason: SupportError) -> &str {
    match reason {
        SupportError::WrongBody => i18n.t("drawing-view-body", "Pick a face of the sheet's source body."),
        SupportError::MissingPlane => i18n.t("drawing-view-no-plane", "Work plane missing. Choose a new support."),
        SupportError::MissingFace => i18n.t("drawing-view-missing", "Support face missing. Select the view and choose another face."),
        SupportError::NotPlanar => i18n.t("drawing-view-plane", "The support face must be planar."),
        SupportError::UnsupportedDirection => i18n.t("drawing-view-direction", "Cannot project in this direction."),
        SupportError::DirectionChanged => i18n.t("drawing-view-changed", "The face direction differs from the view. Choose a matching face."),
        SupportError::MissingParent => {
            i18n.t("drawing-section-missing-parent", "The parent view of the section contour is missing. Restore it or delete the section contour.")
        }
        SupportError::ParentSupportLost => i18n.t("drawing-section-parent-lost", "The parent view lost its support."),
        SupportError::UnsupportedParent => {
            i18n.t("drawing-section-unsupported-parent", "Section contours require a Front, Back, Left or Right parent view.")
        }
        SupportError::UnsupportedSectionDirection => i18n.t("drawing-section-direction", "Section contours are viewed from Top or Bottom only."),
        SupportError::MissingAnchor => {
            i18n.t("drawing-section-missing-anchor", "A section support disappeared from the parent view. Pick two new supports.")
        }
        SupportError::AnchorsMismatch => {
            i18n.t("drawing-section-anchors-mismatch", "Choose two different supports on one horizontal line of the parent view.")
        }
        SupportError::InvalidOffset => i18n.t("drawing-section-offset-error", "The section offset must be a finite length."),
        SupportError::UnsupportedSectionBody => {
            i18n.t("drawing-section-body", "Section contours require a body with parallel cylindrical holes and round caps.")
        }
        SupportError::MissingSectionBody => {
            i18n.t("drawing-section-missing-body", "The parent view's body cannot be determined on this sheet. Restore the parent's source.")
        }
        SupportError::TangentSection => i18n.t("drawing-section-tangent", "The cutting plane touches the body. Move the offset away from faces."),
        SupportError::EmptySection => i18n.t("drawing-section-empty", "The cutting plane does not intersect the body."),
        SupportError::AsymmetricHalfView => {
            i18n.t("drawing-section-asymmetric-half", "Combined half-view / half-section requires a part symmetric about the cutting plane.")
        }
    }
}

pub(super) fn preview_stroke(valid: bool) -> Stroke {
    Stroke::new(1.5, if valid { egui::Color32::from_rgb(0, 125, 190) } else { egui::Color32::RED })
}

fn next_id(views: &[View]) -> Option<u32> {
    next_instance(views.iter().filter_map(|v| v.id))
}

pub(super) fn next_instance(ids: impl Iterator<Item = u32>) -> Option<u32> {
    ids.max().unwrap_or(0).checked_add(1)
}

impl Tool {
    fn selected_on(&self, page: &DrawingPage) -> Option<View> {
        let (sheet, key) = self.selected.as_ref()?;
        page.views.iter().find(|v| sheet == &page.name && v.key() == *key).cloned()
    }

    fn candidate(&self, page: &DrawingPage, selected: View, action: Action, at: [f64; 2]) -> Option<Vec<View>> {
        let mut views = page.views.clone();
        let target = match action {
            Action::Move => views.iter_mut().find(|v| v.key() == selected.key())?,
            Action::Add(direction) => {
                let id = next_id(&views)?;
                let key = selected.key();
                let side = selected.direction.side_of(direction);
                let origin = selected.origin;
                let scale = selected.scale;
                let detached = selected.detached;
                views.push(View {
                    id: Some(id),
                    support: None,
                    plane: None,
                    parent: Some(key),
                    section: None,
                    auxiliary: None,
                    local: None,
                    detail: None,
                    side,
                    legacy_key: None,
                    direction,
                    origin,
                    scale,
                    detached,
                });
                views.last_mut()?
            }
        };
        target.detached = self.detached;
        if target.is_section() {
            if !page.center_view(target, at) {
                return None;
            }
        } else {
            page.projection(target.direction).or(self.pending_projection.as_ref())?.center_on(target, at);
        }
        if matches!(action, Action::Add(_))
            && let Some(centers) = page.centers
            && let Some(placed) = page.centered_views(&views, centers)
        {
            return Some(placed);
        }
        resolve_view_links(&mut views).ok()?;
        Some(views)
    }

    pub(super) fn show(
        &mut self,
        page: &DrawingPage,
        painter: &egui::Painter,
        point: impl Fn([f64; 2]) -> Pos2,
        hover: Option<[f64; 2]>,
        click: Option<[f64; 2]>,
    ) -> Option<Vec<View>> {
        let bounds = |v: &View| {
            let [x, y] = v.origin;
            let [w, h] = page.view_size(v)?;
            Some(Rect::from_two_pos(point([x, y]), point([x + w, y + h])))
        };
        if self.deletion.is_some() || self.picking.is_some() {
            return None;
        }
        if self.root.is_none()
            && self.action.is_none()
            && let Some(at) = click
            && let Some(v) = page.views.iter().rev().find(|v| bounds(v).is_some_and(|r| r.contains(point(at))))
        {
            self.selected = Some((page.name.clone(), v.key()));
        }
        let views = if let Some(root) = &self.root {
            if root.sheet != page.name {
                return None;
            }
            let at = click.or(hover)?;
            let mut view = root.view.clone();
            let center = page.centers.filter(|_| page.views.is_empty()).map_or(at, |c| c.single);
            root.projection.center_on(&mut view, center);
            if let Some(anchor) = root.marker {
                painter.circle_filled(point(root.projection.project_point(&view, anchor)), 3., SELECTED);
            }
            let mut views = page.views.clone();
            views.push(view);
            views
        } else {
            let selected = self.selected_on(page)?;
            painter.rect_stroke(bounds(&selected)?.expand(3.), 0., Stroke::new(1., SELECTED), egui::StrokeKind::Outside);
            self.candidate(page, selected, self.action?, click.or(hover)?)?
        };
        let projection =
            |v: &View| page.projection(v.direction).or_else(|| self.root.as_ref().map(|root| &root.projection)).or(self.pending_projection.as_ref());
        let valid = views.iter().all(|v| if v.is_section() { page.view_fits(v) } else { projection(v).is_some_and(|p| p.fits(page, v)) });
        let stroke = preview_stroke(valid);
        for (i, v) in views.iter().enumerate() {
            if page.views.get(i) == Some(v) {
                continue;
            }
            if v.is_section() {
                page.for_each_view_segment(v, |line| {
                    painter.line_segment(line.map(&point), stroke);
                });
                continue;
            }
            for line in projection(v)?.view_lines(v) {
                painter.line_segment(line.map(&point), stroke);
            }
        }
        (valid && click.is_some()).then_some(views)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn flange_view_preview_and_links_follow_the_parent_across_undo() {
        let mut session = mcadr_model::Session::default();
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/models/drawing-flange.json");
        session.execute("open", &json!({"path":path})).unwrap();
        let mut cache = super::super::Cache::default();
        let original = cache.update(&session);
        let page = &original.as_ref().as_ref().unwrap().pages[0];
        let front = page.views[0].clone();
        let mut tool = Tool::default();
        let mut placed = None;
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let painter = ui.painter();
            let point = |[x, y]: [f64; 2]| egui::pos2(x as f32, y as f32);
            tool.show(page, painter, point, None, Some(front.origin.map(|v| v + 1.)));
            assert_eq!(tool.selected_on(page), Some(front.clone()));
            tool.action = Some(Action::Add(ProjectionDirection::Top));
            let at = [50., 45.];
            assert!(tool.show(page, painter, point, Some(at), None).is_none());
            assert!(tool.show(page, painter, point, None, Some([50., 1.])).is_none());
            placed = tool.show(page, painter, point, None, Some(at));
        });
        output.textures_delta.clear();
        assert!(output.shapes.len() > 5);
        let views = placed.unwrap();
        assert_eq!(views[3].origin[0], front.origin[0]);
        session.execute("set_drawing_views", &json!({"sheet":page.name,"views":views})).unwrap();
        let edited = cache.update(&session);
        let page = &edited.as_ref().as_ref().unwrap().pages[0];
        assert_eq!(page.views, views);
        let moved = tool.candidate(page, front.clone(), Action::Move, [90., 180.]).unwrap();
        assert_eq!(moved[3].origin[0], moved[0].origin[0]);
        assert_eq!(moved[2].origin[1], moved[0].origin[1]);
        tool.detached = true;
        let free = tool.candidate(page, views[3].clone(), Action::Move, [50., 45.]).unwrap();
        assert_ne!(free[3].origin[0], front.origin[0]);
        tool.detached = false;
        let mut restored = tool.candidate(page, free[3].clone(), Action::Move, [50., 45.]).unwrap();
        assert_eq!(restored, views);
        restored[0].parent = Some(restored[3].key());
        assert!(resolve_view_links(&mut restored).is_err());
        restored[0].parent = Some(DimensionView::Instance(99));
        assert!(resolve_view_links(&mut restored).is_err());
        session.execute("undo", &json!({})).unwrap();
        assert_eq!(cache.update(&session).as_ref().as_ref().unwrap().pages[0].views.len(), 3);
    }
}

#[cfg(test)]
mod support_tests {
    use super::*;
    use crate::scene::Scene;
    use mcadr_model::Session;

    fn pick(session: &Session, key: Option<DimensionView>, origin: Vec3, ray: Vec3) -> (DrawingView, Option<serde_json::Value>) {
        let pages = session.drawing_pages().unwrap().0;
        let value = session.evaluation().results[0].as_ref().unwrap();
        let scene = Scene::new(&[value], &mut Default::default());
        let hit = scene.pick(origin, ray).unwrap();
        let mut editor = DrawingView { placement: Some(Tool { picking: Some(("drawing".into(), key)), ..Default::default() }), ..Default::default() };
        let command =
            editor.pick_direction(&pages, DirectionPick::Face { body: "part".into(), face: hit.face, point: origin + ray * hit.distance }).unwrap();
        (editor, command)
    }

    #[test]
    fn cube_and_origin_are_fixed_while_a_work_plane_follows_its_feature() {
        use ProjectionDirection::*;
        use mcadr_ops::OriginPlane;
        let mut session = Session::default();
        session.execute("add", &json!({"name":"part","op":"prism","polygon":[[0,0],[40,0],[40,30],[0,30]],"z0":0,"z1":10})).unwrap();
        session.execute("add", &json!({"name":"section","op":"plane","base":"xz","offset":2})).unwrap();
        session.execute("add", &json!({"name":"drawing","op":"drawing_sheet","inputs":["part"],"standard":"ESKD","format":"A4"})).unwrap();
        let mut cache = crate::drawing::Cache::default();
        let snapshot = cache.update(&session);
        let pages = &snapshot.as_ref().as_ref().unwrap().pages;
        let create = |pick| {
            let mut editor =
                DrawingView { placement: Some(Tool { picking: Some(("drawing".into(), None)), ..Default::default() }), ..Default::default() };
            editor.pick_direction(pages, pick).unwrap();
            let root = editor.placement.unwrap().root.unwrap();
            assert!(root.projection.view_lines(&root.view).count() > 0);
            root.view
        };
        for (axis, expected) in
            [([0, -1, 0], Front), ([0, 1, 0], Back), ([-1, 0, 0], Left), ([1, 0, 0], Right), ([0, 0, 1], Top), ([0, 0, -1], Bottom)]
        {
            let view = create(DirectionPick::Cube(axis));
            assert_eq!(view.direction, expected);
            assert!(view.support.is_none() && view.plane.is_none());
        }
        for (base, expected) in OriginPlane::ALL.into_iter().zip([Top, Front, Right]) {
            assert_eq!(create(DirectionPick::Origin(base)).direction, expected);
        }
        let mut views = pages[0].views.clone();
        for (index, pick) in
            [DirectionPick::Work("section".into()), DirectionPick::Cube([0, -1, 0]), DirectionPick::Cube([1, -1, 1])].into_iter().enumerate()
        {
            let mut view = create(pick);
            view.id = Some(index as u32 + 1);
            view.origin = [20., 30. + index as f64 * 60.];
            views.push(view);
        }
        assert!(matches!(views[5].direction, Inclined { .. }));
        assert_eq!(views[3].direction, Front);
        assert!(views[3].plane.is_some());
        session.execute("set_drawing_views", &json!({"sheet":"drawing","views":views})).unwrap();
        let original = cache.update(&session);
        assert_eq!(original.as_ref().as_ref().unwrap().pages[0].views, views);
        session.execute("edit", &json!({"name":"section","base":"yz"})).unwrap();
        let changed = cache.update(&session);
        let page = &changed.as_ref().as_ref().unwrap().pages[0];
        assert_eq!(page.views[3].direction, Right);
        assert_eq!(page.views[3].plane, views[3].plane);
        assert_eq!(page.views[4..], views[4..]);
        session.execute("undo", &json!({})).unwrap();
        assert_eq!(cache.update(&session).as_ref().as_ref().unwrap().pages[0].views, views);
    }

    #[test]
    fn plane_click_projects_to_the_paper_and_repairs_only_by_explicit_pick() {
        let mut session = Session::default();
        session.execute("add", &json!({"name":"part","op":"prism","polygon":[[0,0],[40,0],[40,30],[0,30]],"z0":0,"z1":10})).unwrap();
        session.execute("add", &json!({"name":"drawing","op":"drawing_sheet","inputs":["part"],"standard":"ESKD","format":"A4"})).unwrap();
        let eye = Vec3::new(12., -50., 4.);
        let ray = Vec3::new(0., 1., 0.);
        for (origin, dir, direction, expected) in [
            (eye, ray, ProjectionDirection::Front, [12., 4.]),
            (Vec3::new(12., 8., 50.), Vec3::new(0., 0., -1.), ProjectionDirection::Top, [12., 8.]),
            (Vec3::new(-50., 8., 4.), Vec3::new(1., 0., 0.), ProjectionDirection::Left, [-8., 4.]),
        ] {
            let (editor, params) = pick(&session, None, origin, dir);
            assert!(params.is_none());
            let Root { mut view, marker, projection, .. } = editor.placement.unwrap().root.unwrap();
            assert_eq!(view.direction, direction);
            view.origin = [32., 63.];
            for scale in [0.5, 2.] {
                view.scale = scale;
                let paper = projection.project_point(&view, marker.unwrap());
                assert_eq!(projection.view_coordinates(&view, paper), expected);
            }
        }
        let (_, params) = pick(&session, Some(DimensionView::Front), eye, ray);
        session.execute("set_drawing_views", &params.unwrap()).unwrap();
        let old = session.drawing_pages().unwrap().0[0].views[0].support.unwrap();
        session.execute("edit", &json!({"name":"part","polygon":[[0,30],[0,0],[40,0],[40,30]]})).unwrap();
        let changed = session.drawing_pages().unwrap().0;
        assert_eq!(changed[0].views[0].support, Some(old));
        assert!(changed[0].lost_supports.contains_key(&DimensionView::Front));
        let path = std::env::temp_dir().join("datum-invalid-view-support.pdf");
        let error = mcadr_model::drawing::write_pdf(session.graph(), session.evaluation(), None, &path).unwrap_err();
        assert!(error.contains("lost its support"));
        let (_, params) = pick(&session, Some(DimensionView::Front), eye, ray);
        session.execute("set_drawing_views", &params.unwrap()).unwrap();
        let fixed = session.drawing_pages().unwrap().0;
        assert!(fixed[0].lost_supports.is_empty());
        assert_ne!(fixed[0].views[0].support, Some(old));
        session.execute("undo", &json!({})).unwrap();
        assert_eq!(session.drawing_pages().unwrap().0[0].lost_supports, changed[0].lost_supports);
    }

    #[test]
    fn chosen_scale_replaces_the_automatic_one_for_a_new_view() {
        let mut session = Session::default();
        session.execute("add", &json!({"name":"part","op":"prism","polygon":[[0,0],[40,0],[40,30],[0,30]],"z0":0,"z1":10})).unwrap();
        session.execute("add", &json!({"name":"drawing","op":"drawing_sheet","inputs":["part"],"standard":"ESKD","format":"A4"})).unwrap();
        let pages = session.drawing_pages().unwrap().0;
        let create = |scale: Option<f64>| {
            let mut editor =
                DrawingView { scale, placement: Some(Tool { picking: Some(("drawing".into(), None)), ..Default::default() }), ..Default::default() };
            editor.pick_direction(&pages, DirectionPick::Cube([0, -1, 0])).unwrap();
            editor.placement.unwrap().root.unwrap().view.scale
        };
        let automatic = create(None);
        let chosen = if automatic == 2.0 { 0.5 } else { 2.0 };
        assert_eq!(create(Some(chosen)), chosen);
    }
}
