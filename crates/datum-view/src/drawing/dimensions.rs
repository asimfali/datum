use datum_brep::TopoId;
use datum_drawing::dimension::{LinearDirection, RadiusStyle};
use datum_drawing::pdf::Geometry;
use datum_model::drawing::DrawingPage;
use datum_model::drawing::dimensions::{
    Anchor, AnchorKind, AngularDimension, ArcLengthDimension, DimensionView, DrawingAnnotation, DrawingDimension, RadiusDimension,
};
use egui::Pos2;

use super::{DrawingView, SELECTED, arc_points, path_distance_sq};

const PICK_RADIUS_SQ: f32 = 100.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Linear(LinearDirection),
    Angular,
    ArcLength,
    Radius(RadiusStyle),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Anchor(TopoId, AnchorKind),
    Edge(TopoId),
    Arc(TopoId),
}

impl Target {
    fn is_segment(self) -> bool {
        matches!(self, Self::Edge(_) | Self::Arc(_) | Self::Anchor(_, AnchorKind::Bend))
    }
}

enum Step {
    First,
    Second { sheet: String, view: DimensionView, first: Target },
    Place { sheet: String, view: DimensionView, first: Target, second: Option<Target> },
    PlaceRadius { sheet: String, view: DimensionView, arc: TopoId, fraction: f64 },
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
                (Mode::ArcLength, i18n.t("drawing-dimension-arc-length", "Arc length")),
                (Mode::Radius(RadiusStyle::Short), i18n.t("drawing-dimension-radius", "Radius")),
            ] {
                let active =
                    self.dimension.as_ref().is_some_and(|tool| tool.mode == mode || matches!((tool.mode, mode), (Mode::Radius(_), Mode::Radius(_))));
                if ui.selectable_label(active, label).clicked() {
                    self.dimension = (!active).then_some(DimensionTool { mode, step: Step::First, invalid_pair: false });
                }
            }
        });
        if let Some(tool) = &mut self.dimension {
            if let Mode::Radius(style) = &mut tool.mode {
                ui.horizontal_wrapped(|ui| {
                    ui.label(i18n.t("drawing-radius-style", "Radius line"));
                    for (variant, label) in [
                        (RadiusStyle::Short, i18n.t("drawing-radius-short", "Short")),
                        (RadiusStyle::Center, i18n.t("drawing-radius-center", "To centre")),
                        (RadiusStyle::Jogged, i18n.t("drawing-radius-jog", "Jogged")),
                    ] {
                        ui.selectable_value(style, variant, label);
                    }
                });
            }
            let hint = match tool.step {
                Step::First if tool.mode == Mode::Linear(LinearDirection::Aligned) => {
                    i18n.t("drawing-dimension-first-point", "Click an orange point on a drawing view.")
                }
                Step::First if matches!(tool.mode, Mode::Radius(_)) => i18n.t("drawing-radius-first", "Click the arc where the arrow should point."),
                Step::First if tool.mode == Mode::ArcLength => i18n.t("drawing-arc-length-first", "Click a visible circular arc."),
                Step::First if tool.mode == Mode::Angular => i18n.t("drawing-angle-first", "Click a straight edge on a drawing view."),
                Step::First => i18n.t("drawing-dimension-first", "Click an orange point or a bend axis that highlights on hover."),
                Step::Second { .. } if tool.mode == Mode::Angular => {
                    i18n.t("drawing-angle-second", "Click a nonparallel straight edge on the same view.")
                }
                Step::Second { .. } if tool.invalid_pair => {
                    i18n.t("drawing-dimension-invalid", "Choose a different second anchor for this direction.")
                }
                Step::Second { .. } => i18n.t("drawing-dimension-second", "Click a second anchor on the same view."),
                Step::PlaceRadius { .. } => i18n.t("drawing-radius-place", "Position the radius label and click to place it."),
                Step::Place { .. } if tool.mode == Mode::ArcLength => {
                    i18n.t("drawing-arc-length-place", "Move the pointer to set the dimension arc radius, then click to place it.")
                }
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

    fn dimension(&self, view: DimensionView, first: Target, second: Option<Target>, placement: [f64; 2]) -> Option<DrawingAnnotation> {
        match (self.mode, first, second) {
            (Mode::Linear(direction), Target::Anchor(a, a_kind), Some(Target::Anchor(b, b_kind))) => {
                let anchors = [Anchor { id: format!("{a:?}"), kind: a_kind }, Anchor { id: format!("{b:?}"), kind: b_kind }];
                Some(DrawingAnnotation::Linear(DrawingDimension { view, anchors, direction, placement }))
            }
            (Mode::Angular, Target::Edge(a), Some(Target::Edge(b))) => {
                Some(DrawingAnnotation::Angular(AngularDimension { view, edges: [format!("{a:?}"), format!("{b:?}")], placement }))
            }
            (Mode::ArcLength, Target::Arc(id), None) => {
                Some(DrawingAnnotation::ArcLength(ArcLengthDimension { view, arc: format!("{id:?}"), placement }))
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
            Step::Place { sheet, view, first, second } if *sheet == page.name => (Some(*view), [Some(*first), *second]),
            Step::PlaceRadius { sheet, view, arc, .. } if *sheet == page.name => (Some(*view), [Some(Target::Arc(*arc)), None]),
            _ => return None,
        };
        let mut nearest = None;
        let mut score = (true, PICK_RADIUS_SQ);
        let placing = matches!(self.step, Step::Place { .. } | Step::PlaceRadius { .. });
        let mut target_at = |view, target: Target, path: &[Pos2]| {
            let from = path[0];
            let is_segment = target.is_segment();
            let is_selected = selected.contains(&Some(target));
            if is_selected && is_segment {
                let width = if matches!(target, Target::Anchor(..)) { 2.0 } else { 3.0 };
                highlight_path(painter, path, width);
            } else if !is_segment && painter.clip_rect().contains(from) {
                if is_selected {
                    painter.circle_filled(from, 5.0, SELECTED);
                    painter.circle_stroke(from, 6.0, egui::Stroke::new(1.0, SELECTED));
                } else if !placing {
                    painter.circle_filled(from, 3.0, SELECTED);
                }
            }

            if let Some((pointer, _)) = cursor.filter(|_| !placing) {
                let distance = if is_segment { path_distance_sq(pointer, path) } else { pointer.distance_sq(from) };
                // Prefer explicit points when a bend line passes near the same point.
                if distance < PICK_RADIUS_SQ && (is_segment, distance) < score {
                    score = (is_segment, distance);
                    nearest = Some((view, target, path.to_vec()));
                }
            }
        };
        for (&view, geometry) in page.dimension_views.iter().filter(|&(&view, _)| active_view.is_none_or(|active| active == view)) {
            match self.mode {
                Mode::Linear(direction) => {
                    for (id, kind, positions) in geometry.targets(direction) {
                        target_at(view, Target::Anchor(id, kind), &positions.map(&screen));
                    }
                }
                Mode::Angular => {
                    for (id, positions) in geometry.angular_targets() {
                        target_at(view, Target::Edge(id), &positions.map(&screen));
                    }
                }
                Mode::ArcLength | Mode::Radius(_) => {
                    for (id, arc) in geometry.arc_targets() {
                        let target = Target::Arc(id);
                        if placing && !selected.contains(&Some(target)) {
                            continue;
                        }
                        match arc {
                            Geometry::Line { from, to } => target_at(view, target, &[screen(from), screen(to)]),
                            Geometry::Arc { center, radius_mm, start_rad, sweep_rad } => {
                                let path = arc_points(center, radius_mm, start_rad, sweep_rad, &screen);
                                target_at(view, target, &path);
                            }
                            Geometry::Triangle { .. } => {}
                        }
                    }
                }
            }
        }
        if let Some((_, target, path)) = &nearest {
            if target.is_segment() {
                let width = if matches!(target, Target::Anchor(..)) { 2.5 } else { 3.5 };
                highlight_path(painter, path, width);
            } else {
                painter.circle_stroke(path[0], 6.0, egui::Stroke::new(2.0, SELECTED));
            }
        }
        let (_, placement) = cursor?;
        let target = || nearest.map(|(view, target, _)| (view, target));
        match &self.step {
            Step::First if clicked => {
                let (view, first) = target()?;
                let sheet = page.name.clone();
                self.step = match (self.mode, first) {
                    (Mode::Radius(_), Target::Arc(arc)) => {
                        let fraction = page.dimension_views[&view].radius_fraction(arc, placement)?;
                        Step::PlaceRadius { sheet, view, arc, fraction }
                    }
                    (Mode::ArcLength, _) => Step::Place { sheet, view, first, second: None },
                    _ => Step::Second { sheet, view, first },
                };
            }
            Step::Second { first, .. } if clicked => {
                let (view, second) = target()?;
                let second = Some(second);
                let dimension = self.dimension(view, *first, second, placement)?;
                let geometry = &page.dimension_views[&view];
                self.invalid_pair = match &dimension {
                    DrawingAnnotation::Linear(dimension) => geometry.resolve(dimension).is_none(),
                    DrawingAnnotation::Angular(dimension) => !geometry.angular_pair(&dimension.edges),
                    DrawingAnnotation::ArcLength(_) | DrawingAnnotation::Radius(_) => return None,
                };
                if !self.invalid_pair {
                    self.step = Step::Place { sheet: page.name.clone(), view, first: *first, second };
                    return Some(Placement { dimension, confirmed: false });
                }
            }
            Step::PlaceRadius { view, arc, fraction, .. } => {
                let Mode::Radius(line_style) = self.mode else { return None };
                let dimension =
                    DrawingAnnotation::Radius(RadiusDimension { view: *view, arc: format!("{arc:?}"), fraction: *fraction, placement, line_style });
                return Some(Placement { dimension, confirmed: clicked });
            }
            Step::Place { view, first, second, .. } => {
                let dimension = self.dimension(*view, *first, *second, placement)?;
                return Some(Placement { dimension, confirmed: clicked });
            }
            _ => {}
        }
        None
    }
}

fn highlight_path(painter: &egui::Painter, path: &[Pos2], width: f32) {
    let stroke = egui::Stroke::new(width, SELECTED);
    if let &[from, to] = path {
        painter.line_segment([from, to], stroke);
    } else {
        painter.add(egui::Shape::line(path.to_vec(), stroke));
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
    fn clicking_an_arc_and_the_paper_places_length_and_radius_dimensions() {
        let mut model: serde_json::Value = serde_json::from_str(include_str!("../../../../tests/models/edge-finish.json")).unwrap();
        model["features"].as_array_mut().unwrap().push(serde_json::json!({
            "name": "drawing", "op": "drawing_sheet", "inputs": ["fillet"], "standard": "ESKD", "format": "A4"
        }));
        let graph = datum_model::parse(&model.to_string()).unwrap();
        let evaluation = datum_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = datum_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
        let page = &pages[0];
        let (&view, id, point) = page
            .dimension_views
            .iter()
            .find_map(|(view, geometry)| {
                let (id, arc) = geometry.arc_targets().next()?;
                let Geometry::Line { from, to } = arc else { return None };
                Some((view, id, std::array::from_fn(|i| (from[i] + to[i]) / 2.0)))
            })
            .expect("visible projected fillet arc");
        let (_, _, [center, _]) = page.dimension_views[&view]
            .targets(LinearDirection::Aligned)
            .find(|&(target, kind, _)| target == id && kind == AnchorKind::Center)
            .expect("center of the projected arc");
        let direction: [f64; 2] = std::array::from_fn(|i| point[i] - center[i]);
        let length = libm::hypot(direction[0], direction[1]);
        let radius_label = std::array::from_fn(|i| point[i] + 20.0 * direction[i] / length);
        let screen = |[x, y]: [f64; 2]| egui::pos2((x * 10.0) as f32, (y * 10.0) as f32);
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for (mode, placement) in [(Mode::ArcLength, point.map(|coordinate| coordinate + 12.0)), (Mode::Radius(RadiusStyle::Center), radius_label)]
            {
                let mut tool = DimensionTool { mode, step: Step::First, invalid_pair: false };
                let mut pick = |at, clicked| tool.on_page(page, ui.painter(), screen, Some((screen(at), at)), clicked);
                assert!(pick(point, false).is_none());
                assert!(pick(point, true).is_none());
                let Some(Placement { dimension, confirmed: false }) = pick(placement, false) else {
                    panic!("expected a preview after selecting one arc");
                };
                let overlay = page.preview_annotation(&dimension, &fonts).unwrap();
                match mode {
                    Mode::ArcLength => {
                        assert!(
                            page.preview_strokes(&overlay).any(|(stroke, _, preview)| preview && matches!(stroke.geometry, Geometry::Arc { .. }))
                        );
                    }
                    Mode::Radius(_) => {
                        assert!(overlay.can_place(page));
                        assert!(page.preview_texts(&overlay).any(|(label, preview)| preview && label.text == "R2"));
                    }
                    _ => unreachable!(),
                }
                let Some(Placement { dimension, confirmed: true }) = pick(placement, true) else {
                    panic!("expected a confirmed dimension");
                };
                assert_eq!(dimension.view(), view);
                assert_eq!(dimension.placement(), placement);
                match (mode, dimension) {
                    (Mode::ArcLength, DrawingAnnotation::ArcLength(dimension)) => assert_eq!(dimension.arc, format!("{id:?}")),
                    (Mode::Radius(style), DrawingAnnotation::Radius(dimension)) => {
                        assert_eq!(dimension.arc, format!("{id:?}"));
                        assert!((0.0..=1.0).contains(&dimension.fraction));
                        assert_eq!(dimension.line_style, style);
                    }
                    _ => panic!("expected the selected dimension type"),
                }
                tool.finish();
                assert!(matches!(tool.step, Step::First));
            }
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
