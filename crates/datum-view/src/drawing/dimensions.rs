use datum_brep::TopoId;
use datum_drawing::dimension::LinearDirection;
use datum_model::drawing::DrawingPage;
use datum_model::drawing::dimensions::{Anchor, AnchorKind, DimensionView, DrawingDimension};
use egui::Pos2;

use super::{DrawingView, SELECTED, path_distance_sq};

const PICK_RADIUS_SQ: f32 = 100.0;

enum Step {
    First,
    Second { sheet: String, view: DimensionView, first: Anchor },
    Place { sheet: String, view: DimensionView, anchors: [Anchor; 2] },
}

pub(super) struct Placement {
    pub dimension: DrawingDimension,
    pub confirmed: bool,
}

pub(super) struct DimensionTool {
    direction: LinearDirection,
    step: Step,
    invalid_pair: bool,
}

impl DrawingView {
    pub(crate) fn dimension_controls(&mut self, ui: &mut egui::Ui, i18n: &crate::i18n::I18n) {
        if self.dimension.is_some() && ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.dimension = None;
        }
        ui.horizontal_wrapped(|ui| {
            for (direction, label) in [
                (LinearDirection::Horizontal, i18n.t("drawing-dimension-horizontal", "Horizontal dimension")),
                (LinearDirection::Vertical, i18n.t("drawing-dimension-vertical", "Vertical dimension")),
                (LinearDirection::Aligned, i18n.t("drawing-dimension-aligned", "Aligned dimension")),
            ] {
                let active = self.dimension.as_ref().is_some_and(|tool| tool.direction == direction);
                if ui.selectable_label(active, label).clicked() {
                    self.dimension = (!active).then_some(DimensionTool { direction, step: Step::First, invalid_pair: false });
                }
            }
        });
        if let Some(tool) = &self.dimension {
            let hint = match tool.step {
                Step::First if tool.direction == LinearDirection::Aligned => {
                    i18n.t("drawing-dimension-first-point", "Click an orange point on a drawing view.")
                }
                Step::First => i18n.t("drawing-dimension-first", "Click an orange point or a bend axis that highlights on hover."),
                Step::Second { .. } if tool.invalid_pair => {
                    i18n.t("drawing-dimension-invalid", "Choose a different second anchor for this direction.")
                }
                Step::Second { .. } => i18n.t("drawing-dimension-second", "Click a second anchor on the same view."),
                Step::Place { .. } => i18n.t("drawing-dimension-place", "Move the pointer to position the dimension, then click to place it."),
            };
            ui.label(hint);
        }
    }
}

impl DimensionTool {
    pub(super) fn finish(&mut self) {
        self.step = Step::First;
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
            Step::Second { sheet, view, first } if *sheet == page.name => (Some(*view), [Some(first), None]),
            Step::Place { sheet, view, anchors } if *sheet == page.name => (Some(*view), anchors.each_ref().map(Some)),
            _ => return None,
        };
        let selected = selected.map(|anchor| anchor.and_then(|a| Some((TopoId::parse(&a.id)?, a.kind))));
        let mut nearest = None;
        let mut score = (true, PICK_RADIUS_SQ);
        let placing = matches!(self.step, Step::Place { .. });
        let targets = page
            .dimension_views
            .iter()
            .filter(|&(&view, _)| active_view.is_none_or(|active| active == view))
            .flat_map(|(&view, geometry)| geometry.targets(self.direction).map(move |(id, kind, positions)| (view, id, kind, positions)));
        for (view, id, kind, positions) in targets {
            let [from, to] = positions.map(&screen);
            let is_bend = kind == AnchorKind::Bend;
            let is_selected = selected.contains(&Some((id, kind)));
            if is_selected && is_bend {
                painter.line_segment([from, to], egui::Stroke::new(2.0, SELECTED));
            } else if !is_bend && painter.clip_rect().contains(from) {
                if is_selected {
                    painter.circle_filled(from, 5.0, SELECTED);
                    painter.circle_stroke(from, 6.0, egui::Stroke::new(1.0, SELECTED));
                } else if !placing {
                    painter.circle_filled(from, 3.0, SELECTED);
                }
            }

            if let Some((pointer, _)) = cursor.filter(|_| !placing) {
                let distance = if is_bend { path_distance_sq(pointer, &[from, to]) } else { pointer.distance_sq(from) };
                // Prefer explicit points when a bend line passes near the same point.
                if distance < PICK_RADIUS_SQ && (is_bend, distance) < score {
                    score = (is_bend, distance);
                    nearest = Some((view, id, kind, from, to));
                }
            }
        }
        if let Some((_, _, kind, from, to)) = nearest {
            if kind == AnchorKind::Bend {
                painter.line_segment([from, to], egui::Stroke::new(2.5, SELECTED));
            } else {
                painter.circle_stroke(from, 6.0, egui::Stroke::new(2.0, SELECTED));
            }
        }
        let (_, placement) = cursor?;
        let anchor = || nearest.map(|(view, id, kind, _, _)| (view, Anchor { id: format!("{id:?}"), kind }));
        match &self.step {
            Step::First if clicked => {
                let (view, first) = anchor()?;
                self.step = Step::Second { sheet: page.name.clone(), view, first };
            }
            Step::Second { first, .. } if clicked => {
                let (view, second) = anchor()?;
                let dimension = DrawingDimension { view, anchors: [first.clone(), second], direction: self.direction, placement };
                self.invalid_pair = page.dimension_views[&view].resolve(&dimension).is_none();
                if !self.invalid_pair {
                    self.step = Step::Place { sheet: page.name.clone(), view, anchors: dimension.anchors.clone() };
                    return Some(Placement { dimension, confirmed: false });
                }
            }
            Step::Place { view, anchors, .. } => {
                let dimension = DrawingDimension { view: *view, anchors: anchors.clone(), direction: self.direction, placement };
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

        let mut tool = DimensionTool { direction: LinearDirection::Vertical, step: Step::First, invalid_pair: false };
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
            let Some(Placement { dimension, confirmed: true }) = tool.on_page(page, ui.painter(), screen, Some((screen(placement), placement)), true)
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
            dimension: Some(DimensionTool { direction: LinearDirection::Horizontal, step: Step::First, invalid_pair: false }),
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
        let Some(DrawingAction::AddDimension(target, dimension)) = action else { panic!("expected a new dimension") };
        assert_eq!(target.name, page.name);
        assert_eq!(dimension.direction, LinearDirection::Horizontal);
        assert!((dimension.placement[1] - placement[1]).abs() < 1e-3);
    }
}
