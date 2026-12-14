use super::{DrawingView, SELECTED, dimensions::view_label};
use datum_math::Vec3;
use datum_model::drawing::{FaceSupport, SupportError, deletion::ViewDeletion};
use serde_json::json;
pub(crate) enum Control {
    Pick,
    Delete(serde_json::Value),
}

use datum_model::drawing::{DrawingPage, DrawingView as View, ProjectionDirection, dimensions::DimensionView, resolve_view_links};
use egui::{Pos2, Rect, Stroke};

#[derive(Default)]
pub(super) struct Tool {
    selected: Option<(String, DimensionView)>,
    picking: Option<(String, Option<DimensionView>)>,
    root: Option<(String, View, Vec3)>,
    deletion: Option<ViewDeletion>,
    error: Option<SupportError>,
    action: Option<Action>,
    detached: bool,
}

#[derive(Clone, Copy)]
enum Action {
    Move,
    Add(ProjectionDirection),
}

impl DrawingView {
    pub(crate) fn placing_view(&self) -> bool {
        self.placement.is_some()
    }

    pub(crate) fn cancel_views(&mut self) {
        self.placement = None;
    }

    pub(crate) fn wants_face(&self) -> bool {
        self.placement.as_ref().is_some_and(|tool| tool.picking.is_some())
    }

    pub(crate) fn pick_support(
        &mut self,
        pages: &[DrawingPage],
        body_name: &str,
        body: &datum_brep::Body,
        face: datum_brep::TopoId,
        point: Vec3,
    ) -> Result<Option<serde_json::Value>, ()> {
        let tool = self.placement.as_mut().ok_or(())?;
        let (sheet, existing) = tool.picking.as_ref().ok_or(())?;
        let page = pages.iter().find(|p| p.name == *sheet && p.body_name.as_deref() == Some(body_name)).ok_or(())?;
        let support = FaceSupport(face);
        let direction = support.direction(body).map_err(|reason| {
            tool.error = Some(reason);
        })?;
        if let Some(key) = existing {
            let mut views = page.views.clone();
            let view = views.iter_mut().find(|v| v.key() == *key && v.parent.is_none()).ok_or(())?;
            if view.direction != direction {
                tool.error = Some(SupportError::DirectionChanged);
                return Err(());
            }
            view.support = Some(support);
            self.placement = None;
            return Ok(Some(json!({"sheet":page.name,"views":views})));
        }
        let id = next_id(&page.views).ok_or(())?;
        let scale = page.initial_scale(direction);
        let view = View { id: Some(id), direction, parent: None, detached: false, support: Some(support), scale, origin: [0.; 2] };
        tool.root = Some((sheet.clone(), view, point));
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
                ui.label(i18n.t("drawing-view-pick", "Pick a front, top or left planar face in 3D · Esc to cancel"));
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
            use ProjectionDirection::*;
            for (direction, label) in [
                (Front, i18n.t("drawing-view-front", "+ Front")),
                (Top, i18n.t("drawing-view-top", "+ Top")),
                (Left, i18n.t("drawing-view-left", "+ Left")),
            ] {
                if view.direction.shared_axis(direction).is_some()
                    && ui.selectable_label(matches!(tool.action, Some(Action::Add(d)) if d == direction), label).clicked()
                {
                    tool.action = Some(Action::Add(direction));
                    tool.detached = false;
                }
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

fn support_error(i18n: &crate::i18n::I18n, reason: SupportError) -> &str {
    match reason {
        SupportError::MissingFace => i18n.t("drawing-view-missing", "Support face missing. Select the view and choose another face."),
        SupportError::NotPlanar => i18n.t("drawing-view-plane", "The support face must be planar."),
        SupportError::UnsupportedDirection => i18n.t("drawing-view-direction", "Only front, top and left faces are supported."),
        SupportError::DirectionChanged => i18n.t("drawing-view-changed", "The face direction differs from the view. Choose a matching face."),
    }
}

fn next_id(views: &[View]) -> Option<u32> {
    views.iter().filter_map(|v| v.id).max().unwrap_or(0).checked_add(1)
}

impl Tool {
    fn selected_on(&self, page: &DrawingPage) -> Option<View> {
        let (sheet, key) = self.selected.as_ref()?;
        page.views.iter().find(|v| sheet == &page.name && v.key() == *key).copied()
    }

    fn candidate(&self, page: &DrawingPage, selected: View, action: Action, at: [f64; 2]) -> Option<Vec<View>> {
        let mut views = page.views.clone();
        let target = match action {
            Action::Move => views.iter_mut().find(|v| v.key() == selected.key())?,
            Action::Add(direction) => {
                let id = next_id(&views)?;
                views.push(View { id: Some(id), support: None, parent: Some(selected.key()), direction, ..selected });
                views.last_mut()?
            }
        };
        target.detached = self.detached;
        let size = page.view_size(*target);
        target.origin = std::array::from_fn(|i| at[i] - size[i] / 2.);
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
        let bounds = |v: View| {
            let [x, y] = v.origin;
            let [w, h] = page.view_size(v);
            Rect::from_two_pos(point([x, y]), point([x + w, y + h]))
        };
        if self.deletion.is_some() || self.picking.is_some() {
            return None;
        }
        if self.root.is_none()
            && self.action.is_none()
            && let Some(at) = click
            && let Some(v) = page.views.iter().rev().find(|&&v| bounds(v).contains(point(at)))
        {
            self.selected = Some((page.name.clone(), v.key()));
        }
        let views = if let Some((sheet, root, anchor)) = &self.root {
            if sheet != &page.name {
                return None;
            }
            let at = click.or(hover)?;
            let mut view = *root;
            let size = page.view_size(view);
            view.origin = std::array::from_fn(|i| at[i] - size[i] / 2.);
            let marker = page.project_point(view, *anchor);
            painter.circle_filled(point(marker), 3., SELECTED);
            let mut views = page.views.clone();
            views.push(view);
            views
        } else {
            let selected = self.selected_on(page)?;
            painter.rect_stroke(bounds(selected).expand(3.), 0., Stroke::new(1., SELECTED), egui::StrokeKind::Outside);
            self.candidate(page, selected, self.action?, click.or(hover)?)?
        };
        let valid = views.iter().all(|&v| page.view_fits(v));
        let stroke = Stroke::new(1.5, if valid { egui::Color32::from_rgb(0, 125, 190) } else { egui::Color32::RED });
        for (i, &v) in views.iter().enumerate() {
            if page.views.get(i) == Some(&v) {
                continue;
            }
            for line in page.view_lines(v) {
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
        let mut session = datum_model::Session::default();
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/models/drawing-flange.json");
        session.execute("open", &json!({"path":path})).unwrap();
        let mut cache = super::super::Cache::default();
        let original = cache.update(&session);
        let page = &original.as_ref().as_ref().unwrap().pages[0];
        let front = page.views[0];
        let mut tool = Tool::default();
        let mut placed = None;
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let painter = ui.painter();
            let point = |[x, y]: [f64; 2]| egui::pos2(x as f32, y as f32);
            tool.show(page, painter, point, None, Some(front.origin.map(|v| v + 1.)));
            assert_eq!(tool.selected_on(page), Some(front));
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
        let moved = tool.candidate(page, front, Action::Move, [90., 180.]).unwrap();
        assert_eq!(moved[3].origin[0], moved[0].origin[0]);
        assert_eq!(moved[2].origin[1], moved[0].origin[1]);
        tool.detached = true;
        let free = tool.candidate(page, views[3], Action::Move, [50., 45.]).unwrap();
        assert_ne!(free[3].origin[0], front.origin[0]);
        tool.detached = false;
        let mut restored = tool.candidate(page, free[3], Action::Move, [50., 45.]).unwrap();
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
    use datum_model::Session;

    fn pick(session: &Session, key: Option<DimensionView>, origin: Vec3, ray: Vec3) -> (DrawingView, Option<serde_json::Value>) {
        let pages = session.drawing_pages().unwrap().0;
        let value = session.evaluation().results[0].as_ref().unwrap();
        let scene = Scene::new(&[value], &mut Default::default());
        let hit = scene.pick(origin, ray).unwrap();
        let mut editor = DrawingView { placement: Some(Tool { picking: Some(("drawing".into(), key)), ..Default::default() }), ..Default::default() };
        let command = editor.pick_support(&pages, "part", value.body().unwrap(), hit.face, origin + ray * hit.distance).unwrap();
        (editor, command)
    }

    #[test]
    fn plane_click_projects_to_the_paper_and_repairs_only_by_explicit_pick() {
        let mut session = Session::default();
        session.execute("add", &json!({"name":"part","op":"prism","polygon":[[0,0],[40,0],[40,30],[0,30]],"z0":0,"z1":10})).unwrap();
        session.execute("add", &json!({"name":"drawing","op":"drawing_sheet","inputs":["part"],"standard":"ESKD","format":"A4"})).unwrap();
        let pages = session.drawing_pages().unwrap().0;
        let page = &pages[0];
        let eye = Vec3::new(12., -50., 4.);
        let ray = Vec3::new(0., 1., 0.);
        for (origin, dir, direction, expected) in [
            (eye, ray, ProjectionDirection::Front, [12., 4.]),
            (Vec3::new(12., 8., 50.), Vec3::new(0., 0., -1.), ProjectionDirection::Top, [12., 8.]),
            (Vec3::new(-50., 8., 4.), Vec3::new(1., 0., 0.), ProjectionDirection::Left, [-8., 4.]),
        ] {
            let (editor, params) = pick(&session, None, origin, dir);
            assert!(params.is_none());
            let (_, mut view, anchor) = editor.placement.unwrap().root.unwrap();
            assert_eq!(view.direction, direction);
            view.origin = [32., 63.];
            for scale in [0.5, 2.] {
                view.scale = scale;
                let paper = page.project_point(view, anchor);
                assert_eq!(page.view_coordinates(view, paper), expected);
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
        let error = datum_model::drawing::write_pdf(session.graph(), session.evaluation(), None, &path).unwrap_err();
        assert!(error.contains("lost its face"));
        let (_, params) = pick(&session, Some(DimensionView::Front), eye, ray);
        session.execute("set_drawing_views", &params.unwrap()).unwrap();
        let fixed = session.drawing_pages().unwrap().0;
        assert!(fixed[0].lost_supports.is_empty());
        assert_ne!(fixed[0].views[0].support, Some(old));
        session.execute("undo", &json!({})).unwrap();
        assert_eq!(session.drawing_pages().unwrap().0[0].lost_supports, changed[0].lost_supports);
    }
}
