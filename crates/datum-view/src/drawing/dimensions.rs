use datum_brep::TopoId;
use datum_drawing::dimension::LinearDirection;
use datum_model::drawing::DrawingPage;
use datum_model::drawing::dimensions::{Anchor, AnchorKind, AngularDimension, DimensionView, DrawingAnnotation, DrawingDimension};
use egui::Pos2;

use super::{DrawingView, SELECTED, path_distance_sq};

const PICK_RADIUS_SQ: f32 = 100.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Linear(LinearDirection),
    Angular,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Anchor(TopoId, AnchorKind),
    Edge(TopoId),
}

impl Target {
    fn is_segment(self) -> bool {
        matches!(self, Self::Edge(_) | Self::Anchor(_, AnchorKind::Bend))
    }
}

enum Step {
    First,
    Second { sheet: String, view: DimensionView, first: Target },
    Place { sheet: String, view: DimensionView, targets: [Target; 2] },
}

pub(super) struct Placement {
    pub dimension: DrawingAnnotation,
    pub confirmed: bool,
}

pub(super) struct DimensionTool {
    mode: Mode,
    step: Step,
    invalid_pair: bool,
}

impl DrawingView {
    pub(crate) fn dimension_controls(&mut self, ui: &mut egui::Ui, i18n: &crate::i18n::I18n) {
        if self.dimension.is_some() && ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.dimension = None;
        }
        ui.horizontal_wrapped(|ui| {
            for (mode, label) in [
                (Mode::Linear(LinearDirection::Horizontal), i18n.t("drawing-dimension-horizontal", "Horizontal dimension")),
                (Mode::Linear(LinearDirection::Vertical), i18n.t("drawing-dimension-vertical", "Vertical dimension")),
                (Mode::Linear(LinearDirection::Aligned), i18n.t("drawing-dimension-aligned", "Aligned dimension")),
                (Mode::Angular, i18n.t("drawing-dimension-angular", "Angular dimension")),
            ] {
                let active = self.dimension.as_ref().is_some_and(|tool| tool.mode == mode);
                if ui.selectable_label(active, label).clicked() {
                    self.dimension = (!active).then_some(DimensionTool { mode, step: Step::First, invalid_pair: false });
                }
            }
        });
        if let Some(tool) = &self.dimension {
            let hint = match tool.step {
                Step::First if tool.mode == Mode::Linear(LinearDirection::Aligned) => {
                    i18n.t("drawing-dimension-first-point", "Click an orange point on a drawing view.")
                }
                Step::First if tool.mode == Mode::Angular => i18n.t("drawing-angle-first", "Click a straight edge on a drawing view."),
                Step::First => i18n.t("drawing-dimension-first", "Click an orange point or a bend axis that highlights on hover."),
                Step::Second { .. } if tool.mode == Mode::Angular => {
                    i18n.t("drawing-angle-second", "Click a nonparallel straight edge on the same view.")
                }
                Step::Second { .. } if tool.invalid_pair => {
                    i18n.t("drawing-dimension-invalid", "Choose a different second anchor for this direction.")
                }
                Step::Second { .. } => i18n.t("drawing-dimension-second", "Click a second anchor on the same view."),
                Step::Place { .. } if tool.mode == Mode::Angular => {
                    i18n.t("drawing-angle-place", "Move the pointer into the sector to measure and click to place the arc.")
                }
                Step::Place { .. } => i18n.t("drawing-dimension-place", "Move the pointer to position the dimension, then click to place it."),
            };
            ui.label(hint);
        }
    }
}

impl DimensionTool {
    pub(super) fn finish(&mut self) {
        self.step = Step::First;
        self.invalid_pair = false;
    }

    fn dimension(&self, view: DimensionView, targets: [Target; 2], placement: [f64; 2]) -> Option<DrawingAnnotation> {
        match (self.mode, targets) {
            (Mode::Linear(direction), [Target::Anchor(a, a_kind), Target::Anchor(b, b_kind)]) => {
                let anchors = [Anchor { id: format!("{a:?}"), kind: a_kind }, Anchor { id: format!("{b:?}"), kind: b_kind }];
                Some(DrawingAnnotation::Linear(DrawingDimension { view, anchors, direction, placement }))
            }
            (Mode::Angular, [Target::Edge(a), Target::Edge(b)]) => {
                Some(DrawingAnnotation::Angular(AngularDimension { view, edges: [format!("{a:?}"), format!("{b:?}")], placement }))
            }
            _ => None,
        }
    }

    pub(super) fn on_page(
        &mut self,
        page: &DrawingPage,
        painter: &egui::Painter,
        screen: impl Fn([f64; 2]) -> Pos2,
        cursor: Option<(Pos2, [f64; 2])>,
        clicked: bool,
    ) -> Option<Placement> {
        let (active_view, selected) = match &self.step {
            Step::First => (None, [None, None]),
            Step::Second { sheet, view, first } if *sheet == page.name => (Some(*view), [Some(*first), None]),
            Step::Place { sheet, view, targets } if *sheet == page.name => (Some(*view), targets.map(Some)),
            _ => return None,
        };
        let mut nearest = None;
        let mut score = (true, PICK_RADIUS_SQ);
        let placing = matches!(self.step, Step::Place { .. });
        let mut target_at = |view, target: Target, positions: [[f64; 2]; 2]| {
            let [from, to] = positions.map(&screen);
            let is_segment = target.is_segment();
            let is_selected = selected.contains(&Some(target));
            if is_selected && is_segment {
                let width = if matches!(target, Target::Edge(_)) { 3.0 } else { 2.0 };
                painter.line_segment([from, to], egui::Stroke::new(width, SELECTED));
            } else if !is_segment && painter.clip_rect().contains(from) {
                if is_selected {
                    painter.circle_filled(from, 5.0, SELECTED);
                    painter.circle_stroke(from, 6.0, egui::Stroke::new(1.0, SELECTED));
                } else if !placing {
                    painter.circle_filled(from, 3.0, SELECTED);
                }
            }

            if let Some((pointer, _)) = cursor.filter(|_| !placing) {
                let distance = if is_segment { path_distance_sq(pointer, &[from, to]) } else { pointer.distance_sq(from) };
                // Prefer explicit points when a bend line passes near the same point.
                if distance < PICK_RADIUS_SQ && (is_segment, distance) < score {
                    score = (is_segment, distance);
                    nearest = Some((view, target, from, to));
                }
            }
        };
        for (&view, geometry) in page.dimension_views.iter().filter(|&(&view, _)| active_view.is_none_or(|active| active == view)) {
            match self.mode {
                Mode::Linear(direction) => {
                    for (id, kind, positions) in geometry.targets(direction) {
                        target_at(view, Target::Anchor(id, kind), positions);
                    }
                }
                Mode::Angular => {
                    for (id, positions) in geometry.angular_targets() {
                        target_at(view, Target::Edge(id), positions);
                    }
                }
            }
        }
        if let Some((_, target, from, to)) = nearest {
            if target.is_segment() {
                let width = if matches!(target, Target::Edge(_)) { 3.5 } else { 2.5 };
                painter.line_segment([from, to], egui::Stroke::new(width, SELECTED));
            } else {
                painter.circle_stroke(from, 6.0, egui::Stroke::new(2.0, SELECTED));
            }
        }
        let (_, placement) = cursor?;
        let target = || nearest.map(|(view, target, _, _)| (view, target));
        match &self.step {
            Step::First if clicked => {
                let (view, first) = target()?;
                self.step = Step::Second { sheet: page.name.clone(), view, first };
            }
            Step::Second { first, .. } if clicked => {
                let (view, second) = target()?;
                let targets = [*first, second];
                let dimension = self.dimension(view, targets, placement)?;
                let geometry = &page.dimension_views[&view];
                self.invalid_pair = match &dimension {
                    DrawingAnnotation::Linear(dimension) => geometry.resolve(dimension).is_none(),
                    DrawingAnnotation::Angular(dimension) => !geometry.angular_pair(&dimension.edges),
                };
                if !self.invalid_pair {
                    self.step = Step::Place { sheet: page.name.clone(), view, targets };
                    return Some(Placement { dimension, confirmed: false });
                }
            }
            Step::Place { view, targets, .. } => {
                let dimension = self.dimension(*view, *targets, placement)?;
                return Some(Placement { dimension, confirmed: clicked });
            }
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datum_drawing::font::FontStore;

    #[test]
    fn places_a_dimension_between_two_bend_axes() {
        let graph = datum_model::parse(include_str!("../../../../examples/sheet_drawing_a4.json")).unwrap();
        let evaluation = datum_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = datum_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
        let page = &pages[1];
        let geometry = page.dimension_views.get(&DimensionView::Flat).unwrap();
        let mut axes = geometry
            .targets(LinearDirection::Vertical)
            .filter(|(_, kind, _)| *kind == AnchorKind::Bend)
            .map(|(_, _, [a, b])| [(a[0] + b[0]) / 2.0, a[1]])
            .collect::<Vec<_>>();
        axes.sort_by(|a, b| a[1].total_cmp(&b[1]));
        let first = axes[0];
        let second = *axes.last().unwrap();
        let placement = [220.0, 100.0];

        let mut tool = DimensionTool { mode: Mode::Linear(LinearDirection::Vertical), step: Step::First, invalid_pair: false };
        let screen = |[x, y]: [f64; 2]| egui::pos2((x * 10.0) as f32, (y * 10.0) as f32);
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(tool.on_page(page, ui.painter(), screen, Some((screen(first), first)), false).is_none());
            assert!(matches!(tool.step, Step::First));
            assert!(tool.on_page(page, ui.painter(), screen, Some((screen(first), first)), true).is_none());
            assert!(matches!(
                tool.on_page(page, ui.painter(), screen, Some((screen(second), second)), true),
                Some(Placement { confirmed: false, .. })
            ));
            let Some(Placement { dimension: DrawingAnnotation::Linear(dimension), confirmed: true }) =
                tool.on_page(page, ui.painter(), screen, Some((screen(placement), placement)), true)
            else {
                panic!("expected a confirmed dimension");
            };
            assert_eq!(dimension.anchors.map(|anchor| anchor.kind), [AnchorKind::Bend; 2]);
            assert_eq!(dimension.placement, placement);
            tool.finish();
            assert!(matches!(tool.step, Step::First));
        });
        output.textures_delta.clear();
    }

    #[test]
    fn angular_tool_requires_two_directions_on_the_same_view() {
        let mut model: serde_json::Value = serde_json::from_str(include_str!("../../../../tests/models/edge-finish.json")).unwrap();
        model["features"].as_array_mut().unwrap().push(serde_json::json!({
            "name": "drawing", "op": "drawing_sheet", "inputs": ["box"], "standard": "ESKD", "format": "A4"
        }));
        let graph = datum_model::parse(&model.to_string()).unwrap();
        let evaluation = datum_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = datum_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
        let page = &pages[0];
        let geometry = &page.dimension_views[&DimensionView::Top];
        let middle = |[a, b]: [[f64; 2]; 2]| [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
        let (horizontal_id, horizontal) = geometry.angular_targets().find(|(_, [a, b])| a[1] == b[1]).unwrap();
        let (vertical_id, vertical) = geometry.angular_targets().find(|(_, [a, b])| a[0] == b[0]).unwrap();
        let (first, second) = (middle(horizontal), middle(vertical));
        let other_view = middle(page.dimension_views[&DimensionView::Front].angular_targets().next().unwrap().1);
        let placement = [85.0, 74.0];
        let mut tool = DimensionTool { mode: Mode::Angular, step: Step::First, invalid_pair: false };
        let screen = |[x, y]: [f64; 2]| egui::pos2((x * 10.0) as f32, (y * 10.0) as f32);
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut pick = |point| tool.on_page(page, ui.painter(), screen, Some((screen(point), point)), true);
            assert!(pick(first).is_none());
            assert!(pick(other_view).is_none());
            assert!(pick(first).is_none());
            assert!(matches!(pick(second), Some(Placement { confirmed: false, .. })));
            let Some(Placement { dimension: DrawingAnnotation::Angular(dimension), confirmed: true }) = pick(placement) else {
                panic!("expected a confirmed angular dimension");
            };
            assert_eq!(dimension.view, DimensionView::Top);
            assert_eq!(dimension.edges, [format!("{horizontal_id:?}"), format!("{vertical_id:?}")]);
            assert_eq!(dimension.placement, placement);
        });
        output.textures_delta.clear();
    }

    #[test]
    fn clicking_two_points_and_the_paper_places_a_horizontal_dimension() {
        use super::super::{DrawingAction, Preview};

        let graph = datum_model::parse(include_str!("../../../../examples/sheet_drawing_a4.json")).unwrap();
        let evaluation = datum_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = datum_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
        let preview = Preview { pages, fonts };
        let page = &preview.pages[1];
        let mut points = page
            .dimension_views
            .get(&DimensionView::Flat)
            .unwrap()
            .targets(LinearDirection::Horizontal)
            .filter(|(_, kind, _)| *kind != AnchorKind::Bend)
            .map(|(_, _, [point, _])| point)
            .collect::<Vec<_>>();
        points.sort_by(|a, b| a[0].total_cmp(&b[0]));

        let mut view = DrawingView {
            dimension: Some(DimensionTool { mode: Mode::Linear(LinearDirection::Horizontal), step: Step::First, invalid_pair: false }),
            ..DrawingView::default()
        };
        let ctx = egui::Context::default();
        let bounds = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(1100.0, 650.0));
        let input = |events| egui::RawInput { screen_rect: Some(bounds), events, ..Default::default() };
        let mut action = None;
        let mut first_frame = ctx.run_ui(input(Vec::new()), |ui| {
            action = preview.show(ui, &mut view, |_, _| false);
        });
        let paper = first_frame
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.fill == egui::Color32::WHITE => Some(rect.rect),
                _ => None,
            })
            .max_by(|a, b| a.left().total_cmp(&b.left()))
            .unwrap();
        first_frame.textures_delta.clear();
        assert!(action.is_none());

        let screen = |[x, y]: [f64; 2]| {
            egui::pos2(
                paper.left() + x as f32 * paper.width() / page.sheet.size_mm[0] as f32,
                paper.bottom() - y as f32 * paper.height() / page.sheet.size_mm[1] as f32,
            )
        };
        let mut frame = |events| {
            let mut output = ctx.run_ui(input(events), |ui| {
                action = preview.show(ui, &mut view, |_, _| false);
            });
            output.textures_delta.clear();
            (output.shapes, action.take())
        };
        let click =
            |pressed, pos| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        let preview_at = |shapes: &[egui::epaint::ClippedShape], y: f32| {
            assert!(shapes.iter().any(|shape| matches!(
                &shape.shape,
                egui::Shape::LineSegment { points, stroke } if stroke.color == SELECTED && points.iter().all(|p| (p.y - y).abs() < 0.01)
            )));
            assert!(shapes.iter().any(|shape| matches!(
                &shape.shape, egui::Shape::Path(path) if path.fill == SELECTED && path.points.len() == 3
            )));
        };
        for at in [points[0], *points.last().unwrap()] {
            let pos = screen(at);
            assert!(frame(vec![egui::Event::PointerMoved(pos), click(true, pos)]).1.is_none());
            let (shapes, action) = frame(vec![click(false, pos)]);
            assert!(action.is_none());
            if at == *points.last().unwrap() {
                preview_at(&shapes, pos.y);
            }
        }

        let x = page.sheet.size_mm[0] / 2.0;
        let placement = [x, page.sheet.size_mm[1] * 0.9];
        for at in [[x, page.sheet.size_mm[1] * 0.8], placement] {
            let pos = screen(at);
            let (shapes, action) = frame(vec![egui::Event::PointerMoved(pos)]);
            assert!(action.is_none());
            preview_at(&shapes, pos.y);
            assert!(shapes.iter().any(|shape| matches!(
                &shape.shape, egui::Shape::Text(text) if text.fallback_color == SELECTED
            )));
        }

        let (shapes, action) = frame(vec![egui::Event::PointerGone]);
        assert!(action.is_none());
        assert!(!shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Path(path) if path.fill == SELECTED && path.points.len() == 3
        )));

        let pos = screen(placement);
        assert!(frame(vec![egui::Event::PointerMoved(pos), click(true, pos)]).1.is_none());
        let (_, action) = frame(vec![click(false, pos)]);
        let Some(DrawingAction::AddDimension(target, DrawingAnnotation::Linear(dimension))) = action else { panic!("expected a new dimension") };
        assert_eq!(target.name, page.name);
        assert_eq!(dimension.direction, LinearDirection::Horizontal);
        assert!((dimension.placement[1] - placement[1]).abs() < 1e-3);
    }
}
