use datum_brep::TopoId;
use datum_drawing::dimension::{DiameterStyle, LinearDirection, RadiusStyle, SlopeFormat, SpherePrefix};
use datum_drawing::pdf::Geometry;
use datum_model::drawing::DrawingPage;
use datum_model::drawing::dimensions::{
    Anchor, AnchorKind, AngularDimension, ArcLengthDimension, ChamferDimension, DiameterDimension, DimensionView, DrawingAnnotation,
    DrawingDimension, RadiusAnchor, RadiusDimension, RectSectionDimension, SlopeDimension,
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
    SharedRadius,
    Diameter(DiameterStyle),
    Chamfer,
    RectSection,
    Slope(SlopeFormat),
}

const MODES: [Mode; 11] = [
    Mode::Linear(LinearDirection::Horizontal),
    Mode::Linear(LinearDirection::Vertical),
    Mode::Linear(LinearDirection::Aligned),
    Mode::Angular,
    Mode::ArcLength,
    Mode::Radius(RadiusStyle::Short),
    Mode::Diameter(DiameterStyle::Inside),
    Mode::Slope(SlopeFormat::Ratio),
    Mode::Slope(SlopeFormat::Taper),
    Mode::Chamfer,
    Mode::RectSection,
];

impl Mode {
    fn of(dimension: &DrawingAnnotation) -> Self {
        match dimension {
            DrawingAnnotation::Linear(d) => Mode::Linear(d.direction),
            DrawingAnnotation::Angular(_) => Mode::Angular,
            DrawingAnnotation::ArcLength(_) => Mode::ArcLength,
            DrawingAnnotation::Radius(d) if d.shared_arcs.is_empty() => Mode::Radius(d.line_style),
            DrawingAnnotation::Radius(_) => Mode::SharedRadius,
            DrawingAnnotation::Diameter(d) => Mode::Diameter(d.diameter_style),
            DrawingAnnotation::Chamfer(_) => Mode::Chamfer,
            DrawingAnnotation::RectSection(_) => Mode::RectSection,
            DrawingAnnotation::Slope(d) => Mode::Slope(d.format),
        }
    }

    fn label(self, i18n: &crate::i18n::I18n) -> &str {
        match self {
            Mode::Linear(LinearDirection::Horizontal) => i18n.t("drawing-dimension-horizontal", "Horizontal dimension"),
            Mode::Linear(LinearDirection::Vertical) => i18n.t("drawing-dimension-vertical", "Vertical dimension"),
            Mode::Linear(LinearDirection::Aligned) => i18n.t("drawing-dimension-aligned", "Aligned dimension"),
            Mode::Angular => i18n.t("drawing-dimension-angular", "Angular dimension"),
            Mode::ArcLength => i18n.t("drawing-dimension-arc-length", "Arc length"),
            Mode::Radius(_) | Mode::SharedRadius => i18n.t("drawing-dimension-radius", "Radius"),
            Mode::Diameter(_) => i18n.t("drawing-dimension-diameter", "Diameter"),
            Mode::Slope(SlopeFormat::Ratio | SlopeFormat::Percent | SlopeFormat::PerMille) => i18n.t("drawing-slope", "Slope"),
            Mode::Slope(SlopeFormat::Taper) => i18n.t("drawing-taper", "Taper"),
            Mode::Chamfer => i18n.t("drawing-chamfer", "Chamfer 45°"),
            Mode::RectSection => i18n.t("drawing-dimension-rect-section", "Rectangle"),
        }
    }
}

pub(super) fn annotation_label<'a>(lang: &'a crate::i18n::I18n, annotation: &DrawingAnnotation) -> &'a str {
    Mode::of(annotation).label(lang)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Anchor(TopoId, AnchorKind),
    Edge(TopoId),
    Arc(TopoId),
    Diameter(TopoId),
    LeaderEdge(TopoId),
}

impl Target {
    fn is_segment(self) -> bool {
        matches!(self, Self::Edge(_) | Self::Arc(_) | Self::Diameter(_) | Self::LeaderEdge(_) | Self::Anchor(_, AnchorKind::Bend))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Series {
    Single,
    Baseline,
    Ordinate,
    Chain,
}

enum Step {
    First,
    Second { sheet: String, view: DimensionView, first: Target },
    SecondRadius { sheet: String, view: DimensionView, arc: TopoId, fraction: f64 },
    SecondLeader { sheet: String, view: DimensionView, first_edge: TopoId, fraction: f64 },
    Place { sheet: String, view: DimensionView, first: Target, second: Option<Target> },
    PlaceRadius { sheet: String, view: DimensionView, arc: TopoId, fraction: f64 },
    PlaceSharedRadius { sheet: String, view: DimensionView, first: (TopoId, f64), second: (TopoId, f64) },
    PlaceDiameter { sheet: String, view: DimensionView, target: TopoId, fraction: f64 },
    PlaceSlope { sheet: String, view: DimensionView, edge: TopoId, opposite: Option<TopoId>, fraction: f64 },
    PlaceRect { sheet: String, view: DimensionView, edges: [TopoId; 2], fraction: f64 },
}

pub(super) struct Placement {
    pub dimension: DrawingAnnotation,
    pub confirmed: bool,
}

pub(super) struct DimensionTool {
    mode: Mode,
    repair_view: Option<DimensionView>,
    reference: bool,
    series: Series,
    ordinate_placement: Option<[f64; 2]>,
    step: Step,
    invalid_pair: bool,
    square: bool,
    omitted: bool,
    direct: bool,
    sphere: SpherePrefix,
}

impl DimensionTool {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            repair_view: None,
            reference: false,
            series: Series::Single,
            ordinate_placement: None,
            step: Step::First,
            invalid_pair: false,
            square: false,
            omitted: false,
            direct: false,
            sphere: SpherePrefix::None,
        }
    }

    fn repair(dimension: &DrawingAnnotation) -> Self {
        let mut tool = Self::new(Mode::of(dimension));
        tool.repair_view = Some(dimension.view());
        match dimension {
            DrawingAnnotation::Linear(d) => {
                tool.square = d.square;
                tool.reference = d.reference;
                if d.from_zero {
                    tool.series = Series::Ordinate;
                }
            }
            DrawingAnnotation::Angular(d) => {
                tool.reference = d.reference;
                if d.from_zero {
                    tool.series = Series::Ordinate;
                }
            }
            DrawingAnnotation::Radius(d) => tool.sphere = d.sphere,
            DrawingAnnotation::Diameter(d) => tool.sphere = d.sphere,
            DrawingAnnotation::Slope(d) => tool.direct = d.direct,
            DrawingAnnotation::Chamfer(d) => tool.omitted = d.omitted,
            DrawingAnnotation::ArcLength(_) | DrawingAnnotation::RectSection(_) => {}
        }
        tool
    }
}

pub(super) fn view_label(i18n: &crate::i18n::I18n, key: DimensionView) -> String {
    match key {
        DimensionView::Flat => i18n.t("pane-flat", "Flat pattern").to_owned(),
        DimensionView::Front => i18n.t("cube-front", "FRONT").to_owned(),
        DimensionView::Top => i18n.t("cube-top", "TOP").to_owned(),
        DimensionView::Left => i18n.t("cube-left", "LEFT").to_owned(),
        DimensionView::Instance(id) => format!("#{id}"),
    }
}

impl DrawingView {
    pub(crate) fn repair_controls(&mut self, ui: &mut egui::Ui, i18n: &crate::i18n::I18n, pages: &[DrawingPage]) {
        let mut current = false;
        let mut start = None;
        for page in pages.iter().filter(|p| !p.unresolved_dimensions.is_empty()) {
            for dimension in page.lost_dimensions() {
                let view = dimension.view();
                let [x, y] = dimension.placement();
                let exists = page.dimension_views.contains_key(&view);
                let selected = exists
                    && self.repair.as_ref().is_some_and(|(sheet, original)| {
                        sheet == &page.name
                            && original.view() == view
                            && original.placement() == [x, y]
                            && serde_json::to_value(original).ok() == serde_json::to_value(dimension).ok()
                    });
                current |= selected;
                ui.horizontal_wrapped(|ui| {
                    let reason = if exists {
                        i18n.t("drawing-repair-anchor", "Dimension anchors unavailable on this view")
                    } else {
                        i18n.t("drawing-repair-view", "Dimension view missing")
                    };
                    let label = view_label(i18n, view);
                    ui.colored_label(ui.visuals().error_fg_color, format!("{reason} · {} · {label} · ({x:.2}, {y:.2})", page.name));
                    if selected {
                        ui.label(i18n.t("drawing-repair-active", "Picking anchors · Esc to cancel"));
                    } else if exists && ui.button(i18n.t("drawing-repair-start", "Pick anchors")).clicked() {
                        start = Some((page.name.clone(), dimension.clone()));
                    }
                });
            }
        }
        if let Some((sheet, dimension)) = start {
            self.dimension = Some(DimensionTool::repair(&dimension));
            self.repair = Some((sheet, dimension));
        } else if !current && self.repair.take().is_some() {
            self.dimension = None;
        }
    }

    pub(crate) fn dimension_controls(&mut self, ui: &mut egui::Ui, i18n: &crate::i18n::I18n) {
        if self.dimension.is_some() && ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.dimension = None;
            self.repair = None;
        }
        ui.horizontal_wrapped(|ui| {
            for mode in MODES {
                let label = mode.label(i18n);
                let active = self.dimension_active(mode);
                if ui.selectable_label(active, label).clicked() {
                    self.repair = None;
                    self.dimension = (!active).then(|| DimensionTool::new(mode));
                }
            }
        });
        self.dimension_parameters(ui, i18n);
    }

    fn dimension_active(&self, mode: Mode) -> bool {
        self.dimension.as_ref().is_some_and(|tool| {
            tool.mode == mode
                || matches!((tool.mode, mode), (Mode::Radius(_) | Mode::SharedRadius, Mode::Radius(_)))
                || matches!((tool.mode, mode), (Mode::Slope(SlopeFormat::Percent | SlopeFormat::PerMille), Mode::Slope(SlopeFormat::Ratio)))
                || matches!((tool.mode, mode), (Mode::Diameter(_), Mode::Diameter(_)))
        })
    }

    pub(super) fn dimension_toolbar(&mut self, ui: &mut egui::Ui, lang: &crate::i18n::I18n) {
        use crate::icons::{self, Icon};
        ui.separator();
        ui.label(lang.t("drawing-dimensions", "Dimensions"));
        let linear = Mode::Linear(self.linear.unwrap_or(LinearDirection::Horizontal));
        let mut chosen = None;
        for mode in [linear, Mode::Angular, Mode::Radius(RadiusStyle::Short), Mode::Diameter(DiameterStyle::Inside)] {
            let label = mode.label(lang);
            let active = self.dimension_active(mode);
            let name = if mode == linear { lang.t("drawing-dimension-linear", "Linear dimension") } else { label };
            if icons::tile(ui, name, label, active, ui.is_enabled(), |p, c, color| {
                let line = egui::Stroke::new(1.5, color);
                let at = |x, y| c + egui::vec2(x, y);
                match mode {
                    Mode::Angular => {
                        p.line_segment([at(-6., 5.), at(6., 5.)], line);
                        p.line_segment([at(-6., 5.), at(3., -6.)], line);
                        p.line_segment([at(-1., -1.), at(1., 2.)], line);
                        p.line_segment([at(1., 2.), at(2., 5.)], line);
                    }
                    Mode::Diameter(_) | Mode::Radius(_) => {
                        p.circle_stroke(c, 5.5, line);
                        let start = if matches!(mode, Mode::Radius(_)) { c } else { at(-6., 6.) };
                        p.line_segment([start, at(6., -6.)], line);
                    }
                    _ => icons::paint(p, c, Icon::Dimension, color),
                }
            })
            .clicked()
            {
                chosen = Some(mode);
            }
            if mode == linear {
                ui.menu_button("▾", |ui| {
                    for variant in MODES.into_iter().filter(|m| matches!(m, Mode::Linear(_))) {
                        if ui.selectable_label(variant == linear, variant.label(lang)).clicked() {
                            chosen = Some(variant);
                            ui.close();
                        }
                    }
                });
            }
        }
        ui.menu_button("▾", |ui| {
            for mode in MODES {
                if matches!(mode, Mode::Linear(_) | Mode::Angular | Mode::Radius(_) | Mode::Diameter(_)) {
                    continue;
                }
                if ui.selectable_label(self.dimension_active(mode), mode.label(lang)).clicked() {
                    chosen = Some(mode);
                    ui.close();
                }
            }
        });
        if let Some(mode) = chosen {
            if let Mode::Linear(direction) = mode {
                self.linear = Some(direction);
            }
            self.dimension = (!self.dimension_active(mode)).then(|| DimensionTool::new(mode));
        }
    }

    pub(super) fn dimension_panel(&mut self, ui: &mut egui::Ui, lang: &crate::i18n::I18n) {
        if let Some(tool) = &self.dimension {
            egui::CollapsingHeader::new(tool.mode.label(lang))
                .id_salt("dimension-settings")
                .default_open(true)
                .show(ui, |ui| self.dimension_parameters(ui, lang));
        }
    }

    pub(super) fn continuing_series(&self) -> bool {
        self.dimension.as_ref().is_some_and(|tool| matches!(tool.step, Step::Second { .. }))
    }

    fn dimension_parameters(&mut self, ui: &mut egui::Ui, i18n: &crate::i18n::I18n) {
        if let Some(tool) = &mut self.dimension {
            if let Mode::Slope(format) = tool.mode {
                ui.horizontal_wrapped(|ui| {
                    let direct_label = if format == SlopeFormat::Taper {
                        i18n.t("drawing-taper-direct", "Above axis")
                    } else {
                        for (format, label) in [(SlopeFormat::Ratio, "1:n"), (SlopeFormat::Percent, "%"), (SlopeFormat::PerMille, "‰")] {
                            ui.selectable_value(&mut tool.mode, Mode::Slope(format), label);
                        }
                        ui.separator();
                        i18n.t("drawing-slope-direct", "At surface")
                    };
                    ui.selectable_value(&mut tool.direct, false, i18n.t("drawing-slope-shelf", "On shelf"));
                    ui.selectable_value(&mut tool.direct, true, direct_label);
                });
            } else if tool.mode == Mode::Chamfer {
                if ui.checkbox(&mut tool.omitted, i18n.t("drawing-chamfer-omit", "Omit chamfer (leg ≤ 1 mm on paper)")).changed() {
                    tool.reset();
                }
            } else if matches!(tool.mode, Mode::Linear(_) | Mode::Angular) {
                ui.horizontal_wrapped(|ui| {
                    let previous = tool.series;
                    ui.selectable_value(&mut tool.series, Series::Single, i18n.t("drawing-series-single", "Single"));
                    ui.selectable_value(&mut tool.series, Series::Baseline, i18n.t("drawing-series-base", "Common base"));
                    if matches!(tool.mode, Mode::Linear(LinearDirection::Horizontal | LinearDirection::Vertical) | Mode::Angular) {
                        ui.selectable_value(&mut tool.series, Series::Ordinate, i18n.t("drawing-series-ordinate", "From zero"));
                    }
                    ui.selectable_value(&mut tool.series, Series::Chain, i18n.t("drawing-series-chain", "Chain"));
                    if previous != tool.series {
                        tool.ordinate_placement = None;
                    }
                    if ui.add_enabled(!matches!(tool.step, Step::First), egui::Button::new(i18n.t("drawing-series-restart", "Start over"))).clicked()
                    {
                        tool.reset();
                    }
                    if matches!(tool.mode, Mode::Linear(_)) && tool.series != Series::Ordinate {
                        ui.checkbox(&mut tool.square, i18n.t("drawing-dimension-square", "Square"));
                    }
                });
            } else if matches!(tool.mode, Mode::Radius(_) | Mode::SharedRadius) {
                ui.horizontal_wrapped(|ui| {
                    ui.label(i18n.t("drawing-radius-style", "Radius line"));
                    for (variant, label) in [
                        (Mode::Radius(RadiusStyle::Short), i18n.t("drawing-radius-short", "Short")),
                        (Mode::Radius(RadiusStyle::Center), i18n.t("drawing-radius-center", "To centre")),
                        (Mode::Radius(RadiusStyle::Jogged), i18n.t("drawing-radius-jog", "Jogged")),
                        (Mode::SharedRadius, i18n.t("drawing-radius-shared", "Shared shelf")),
                    ] {
                        if ui.selectable_label(tool.mode == variant, label).clicked() && tool.mode != variant {
                            tool.mode = variant;
                            tool.step = Step::First;
                            tool.invalid_pair = false;
                        }
                    }
                    if matches!(tool.mode, Mode::Radius(_)) {
                        ui.separator();
                        ui.label(i18n.t("drawing-sphere-prefix", "Sphere"));
                        for (prefix, label) in [
                            (SpherePrefix::None, i18n.t("drawing-sphere-none", "None")),
                            (SpherePrefix::Word, i18n.t("drawing-sphere-word", "Sphere")),
                            (SpherePrefix::Symbol, i18n.t("drawing-sphere-symbol", "○")),
                        ] {
                            ui.selectable_value(&mut tool.sphere, prefix, label);
                        }
                    }
                });
            } else if let Mode::Diameter(style) = &mut tool.mode {
                ui.horizontal_wrapped(|ui| {
                    ui.label(i18n.t("drawing-diameter-style", "Diameter style"));
                    for (variant, label) in [
                        (DiameterStyle::Inside, i18n.t("drawing-diameter-inside", "Inside")),
                        (DiameterStyle::Outside, i18n.t("drawing-diameter-outside", "Outside")),
                        (DiameterStyle::Broken, i18n.t("drawing-diameter-broken", "Broken")),
                        (DiameterStyle::Holes, i18n.t("drawing-diameter-holes", "Hole group")),
                        (DiameterStyle::Stepped, i18n.t("drawing-diameter-stepped", "Stepped")),
                    ] {
                        if ui.selectable_value(style, variant, label).changed() {
                            tool.step = Step::First;
                            tool.invalid_pair = false;
                        }
                    }
                    if *style == DiameterStyle::Holes {
                        tool.sphere = SpherePrefix::None;
                        return;
                    }
                    ui.separator();
                    ui.label(i18n.t("drawing-sphere-prefix", "Sphere"));
                    for (prefix, label) in [
                        (SpherePrefix::None, i18n.t("drawing-sphere-none", "None")),
                        (SpherePrefix::Word, i18n.t("drawing-sphere-word", "Sphere")),
                        (SpherePrefix::Symbol, i18n.t("drawing-sphere-symbol", "○")),
                    ] {
                        ui.selectable_value(&mut tool.sphere, prefix, label);
                    }
                });
            }
            let hint = match tool.step {
                Step::First if tool.mode == Mode::Linear(LinearDirection::Aligned) => {
                    i18n.t("drawing-dimension-first-point", "Click an orange point on a drawing view.")
                }
                Step::First if matches!(tool.mode, Mode::Radius(_)) => i18n.t("drawing-radius-first", "Click the arc where the arrow should point."),
                Step::First if tool.mode == Mode::SharedRadius => i18n.t("drawing-radius-shared-first", "Click the first circular arc."),
                Step::First if matches!(tool.mode, Mode::Diameter(_)) => i18n.t("drawing-diameter-first", "Click a circle, arc, or cylinder edge."),
                Step::First if tool.direct && matches!(tool.mode, Mode::Slope(_)) => {
                    i18n.t("drawing-slope-direct-first", "Select an inclined straight edge.")
                }
                Step::First if matches!(tool.mode, Mode::Slope(_)) => {
                    i18n.t("drawing-slope-first", "Click an inclined straight edge at the arrow tip.")
                }
                Step::SecondLeader { .. } if tool.mode == Mode::Slope(SlopeFormat::Taper) => {
                    i18n.t("drawing-taper-second", "Select the opposite generator of the horizontal cone.")
                }
                Step::First if tool.mode == Mode::Chamfer => i18n.t("drawing-chamfer-first", "Select a visible 45° chamfer edge."),
                Step::First if tool.mode == Mode::RectSection => {
                    i18n.t("drawing-rect-first", "Click the first side of the rectangular cross-section.")
                }
                Step::First if tool.mode == Mode::ArcLength => i18n.t("drawing-arc-length-first", "Click a visible circular arc."),
                Step::First if tool.mode == Mode::Angular => i18n.t("drawing-angle-first", "Click a straight edge or a pitch circle axis."),
                Step::First => i18n.t("drawing-dimension-first", "Click an orange point or a bend axis that highlights on hover."),
                Step::SecondRadius { .. } if tool.invalid_pair => {
                    i18n.t("drawing-radius-shared-invalid", "Choose a different arc with the same radius.")
                }
                Step::SecondRadius { .. } => i18n.t("drawing-radius-shared-second", "Click a second arc of equal radius on the same view."),
                Step::SecondLeader { .. } if tool.invalid_pair => {
                    i18n.t("drawing-rect-invalid", "Choose a perpendicular straight edge on the same view.")
                }
                Step::SecondLeader { .. } => i18n.t("drawing-rect-second", "Click the perpendicular side of the rectangle."),
                Step::Second { .. } if tool.mode == Mode::Angular => {
                    i18n.t("drawing-angle-second", "Click a nonparallel edge or axis on the same view.")
                }
                Step::Second { .. } if tool.invalid_pair => {
                    i18n.t("drawing-dimension-invalid", "Choose a different second anchor for this direction.")
                }
                Step::Second { .. } => i18n.t("drawing-dimension-second", "Click a second anchor on the same view."),
                Step::PlaceRadius { .. } | Step::PlaceSharedRadius { .. } => {
                    i18n.t("drawing-radius-place", "Position the radius label and click to place it.")
                }
                Step::PlaceDiameter { .. } => i18n.t("drawing-diameter-place", "Move the pointer to position the diameter and click to place it."),
                Step::PlaceSlope { .. } if tool.direct => {
                    i18n.t("drawing-slope-direct-place", "Move the pointer along the segment and click to place the label.")
                }
                Step::PlaceSlope { .. } | Step::PlaceRect { .. } => i18n.t("drawing-rect-place", "Position the callout shelf and click to place it."),
                Step::Place { .. } if tool.mode == Mode::Chamfer && tool.omitted => {
                    i18n.t("drawing-rect-place", "Position the callout shelf and click to place it.")
                }
                Step::Place { .. } if tool.mode == Mode::ArcLength => {
                    i18n.t("drawing-arc-length-place", "Move the pointer to set the dimension arc radius, then click to place it.")
                }
                Step::Place { .. } if tool.mode == Mode::Angular => {
                    i18n.t("drawing-angle-place", "Move the pointer into the sector to measure and click to place the arc.")
                }
                Step::Place { .. } if tool.ordinate_placement.is_some() => {
                    i18n.t("drawing-ordinate-place", "Click to confirm the dimension on the common line.")
                }
                Step::Place { .. } => i18n.t("drawing-dimension-place", "Move the pointer to position the dimension, then click to place it."),
            };
            ui.label(hint);
        }
    }
}

impl DimensionTool {
    pub(super) fn finish(&mut self, placement: [f64; 2]) {
        let step = self.reset();
        if let Step::Place { sheet, view, first, second: Some(second) } = step {
            let first = match self.series {
                Series::Single => return,
                Series::Baseline => first,
                Series::Ordinate => {
                    self.ordinate_placement = Some(placement);
                    first
                }
                Series::Chain => second,
            };
            self.step = Step::Second { sheet, view, first };
        }
    }

    fn reset(&mut self) -> Step {
        self.ordinate_placement = None;
        self.invalid_pair = false;
        std::mem::replace(&mut self.step, Step::First)
    }

    fn dimension(&self, view: DimensionView, first: Target, second: Option<Target>, placement: [f64; 2]) -> Option<DrawingAnnotation> {
        match (self.mode, first, second) {
            (Mode::Linear(direction), Target::Anchor(a, a_kind), Some(Target::Anchor(b, b_kind))) => {
                let anchors = [Anchor { id: format!("{a:?}"), kind: a_kind }, Anchor { id: format!("{b:?}"), kind: b_kind }];
                let from_zero = self.series == Series::Ordinate;
                let placement = self.ordinate_placement.unwrap_or(placement);
                Some(DrawingAnnotation::Linear(DrawingDimension {
                    view,
                    anchors,
                    direction,
                    placement,
                    square: self.square && !from_zero,
                    from_zero,
                    reference: self.reference,
                }))
            }
            (Mode::Angular, Target::Edge(a), Some(Target::Edge(b))) => {
                let from_zero = self.series == Series::Ordinate;
                let placement = self.ordinate_placement.unwrap_or(placement);
                Some(DrawingAnnotation::Angular(AngularDimension {
                    view,
                    edges: [format!("{a:?}"), format!("{b:?}")],
                    placement,
                    from_zero,
                    reference: self.reference,
                }))
            }
            (Mode::Chamfer, Target::Edge(id), None) => {
                Some(DrawingAnnotation::Chamfer(ChamferDimension { view, omitted: self.omitted, chamfer_edge: format!("{id:?}"), placement }))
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
            Step::First => (self.repair_view, [None, None]),
            Step::Second { sheet, view, first } if *sheet == page.name => (Some(*view), [Some(*first), None]),
            Step::SecondRadius { sheet, view, arc, .. } if *sheet == page.name => (Some(*view), [Some(Target::Arc(*arc)), None]),
            Step::SecondLeader { sheet, view, first_edge, .. } if *sheet == page.name => (Some(*view), [Some(Target::LeaderEdge(*first_edge)), None]),
            Step::Place { sheet, view, first, second } if *sheet == page.name => (Some(*view), [Some(*first), *second]),
            Step::PlaceRadius { sheet, view, arc, .. } if *sheet == page.name => (Some(*view), [Some(Target::Arc(*arc)), None]),
            Step::PlaceSharedRadius { sheet, view, first, second } if *sheet == page.name => {
                (Some(*view), [Some(Target::Arc(first.0)), Some(Target::Arc(second.0))])
            }
            Step::PlaceDiameter { sheet, view, target, .. } if *sheet == page.name => (Some(*view), [Some(Target::Diameter(*target)), None]),
            Step::PlaceSlope { sheet, view, edge, opposite, .. } if *sheet == page.name => {
                (Some(*view), [Some(Target::LeaderEdge(*edge)), opposite.map(Target::LeaderEdge)])
            }
            Step::PlaceRect { sheet, view, edges, .. } if *sheet == page.name => {
                (Some(*view), [Some(Target::LeaderEdge(edges[0])), Some(Target::LeaderEdge(edges[1]))])
            }
            _ => return None,
        };
        let mut nearest = None;
        let mut score = (true, PICK_RADIUS_SQ);
        let placing = matches!(
            self.step,
            Step::Place { .. }
                | Step::PlaceRadius { .. }
                | Step::PlaceSharedRadius { .. }
                | Step::PlaceDiameter { .. }
                | Step::PlaceRect { .. }
                | Step::PlaceSlope { .. }
        );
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
                Mode::Slope(_) => {
                    for (id, positions) in geometry.slope_targets() {
                        target_at(view, Target::LeaderEdge(id), &positions.map(&screen));
                    }
                }
                Mode::Chamfer => {
                    for (id, positions) in geometry.chamfer_targets(self.omitted) {
                        target_at(view, Target::Edge(id), &positions.map(&screen));
                    }
                }
                Mode::RectSection => {
                    for (id, positions) in geometry.straight_targets() {
                        target_at(view, Target::LeaderEdge(id), &positions.map(&screen));
                    }
                }
                Mode::ArcLength | Mode::Radius(_) | Mode::SharedRadius => {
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
                Mode::Diameter(style) => {
                    for (id, shape) in geometry.diameter_targets(style) {
                        let target = Target::Diameter(id);
                        if placing && !selected.contains(&Some(target)) {
                            continue;
                        }
                        match shape {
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
                    (Mode::SharedRadius, Target::Arc(arc)) => {
                        let fraction = page.dimension_views[&view].radius_fraction(arc, placement)?;
                        Step::SecondRadius { sheet, view, arc, fraction }
                    }
                    (Mode::Diameter(style), Target::Diameter(id)) => {
                        let fraction = page.dimension_views[&view].diameter_fraction(id, style, placement)?;
                        Step::PlaceDiameter { sheet, view, target: id, fraction }
                    }
                    (Mode::Slope(format), Target::LeaderEdge(edge)) => {
                        let fraction = page.dimension_views[&view].slope_fraction(edge, placement)?;
                        if format == SlopeFormat::Taper {
                            Step::SecondLeader { sheet, view, first_edge: edge, fraction }
                        } else {
                            Step::PlaceSlope { sheet, view, edge, opposite: None, fraction }
                        }
                    }
                    (Mode::RectSection, Target::LeaderEdge(first_edge)) => {
                        let fraction = page.dimension_views[&view].edge_fraction(first_edge, placement)?;
                        Step::SecondLeader { sheet, view, first_edge, fraction }
                    }
                    (Mode::ArcLength | Mode::Chamfer, _) => Step::Place { sheet, view, first, second: None },
                    _ => Step::Second { sheet, view, first },
                };
            }
            Step::SecondLeader { view, first_edge, fraction, .. } if clicked => {
                let (picked_view, Target::LeaderEdge(second_edge)) = target()? else { return None };
                let geometry = &page.dimension_views[&picked_view];
                if self.mode == Mode::Slope(SlopeFormat::Taper) {
                    self.invalid_pair = picked_view != *view || geometry.taper_gradient(*first_edge, second_edge).is_none();
                    if !self.invalid_pair {
                        self.step = Step::PlaceSlope {
                            sheet: page.name.clone(),
                            view: *view,
                            edge: *first_edge,
                            opposite: Some(second_edge),
                            fraction: *fraction,
                        };
                    }
                    return None;
                }
                let pair = [format!("{first_edge:?}"), format!("{second_edge:?}")];
                self.invalid_pair = picked_view != *view || second_edge == *first_edge || !geometry.rect_section_pair(&pair);
                if !self.invalid_pair {
                    self.step = Step::PlaceRect { sheet: page.name.clone(), view: *view, edges: [*first_edge, second_edge], fraction: *fraction };
                }
            }
            Step::SecondRadius { view, arc: first_arc, fraction: first_fraction, .. } if clicked => {
                let (picked_view, Target::Arc(second_arc)) = target()? else { return None };
                let geometry = &page.dimension_views[&picked_view];
                let r1 = geometry.arc_radius(*first_arc);
                let r2 = geometry.arc_radius(second_arc);
                self.invalid_pair =
                    picked_view != *view || second_arc == *first_arc || !matches!((r1, r2), (Some(a), Some(b)) if (a - b).abs() <= 1e-6 * a.max(1.0));
                if !self.invalid_pair {
                    let second_fraction = geometry.radius_fraction(second_arc, placement)?;
                    self.step = Step::PlaceSharedRadius {
                        sheet: page.name.clone(),
                        view: *view,
                        first: (*first_arc, *first_fraction),
                        second: (second_arc, second_fraction),
                    };
                }
            }
            Step::Second { first, .. } if clicked => {
                let (view, second) = target()?;
                let second = Some(second);
                let dimension = self.dimension(view, *first, second, placement)?;
                let geometry = &page.dimension_views[&view];
                self.invalid_pair = match &dimension {
                    DrawingAnnotation::Linear(dimension) => geometry.resolve(dimension).is_none(),
                    DrawingAnnotation::Angular(dimension) => !geometry.angular_pair(&dimension.edges),
                    DrawingAnnotation::ArcLength(_)
                    | DrawingAnnotation::Radius(_)
                    | DrawingAnnotation::Diameter(_)
                    | DrawingAnnotation::Slope(_)
                    | DrawingAnnotation::Chamfer(_)
                    | DrawingAnnotation::RectSection(_) => return None,
                };
                if !self.invalid_pair {
                    self.step = Step::Place { sheet: page.name.clone(), view, first: *first, second };
                    return Some(Placement { dimension, confirmed: false });
                }
            }
            Step::PlaceRadius { view, arc, fraction, .. } => {
                let Mode::Radius(line_style) = self.mode else { return None };
                let dimension = DrawingAnnotation::Radius(RadiusDimension {
                    view: *view,
                    arc: format!("{arc:?}"),
                    fraction: *fraction,
                    placement,
                    line_style,
                    shared_arcs: Vec::new(),
                    sphere: self.sphere,
                });
                return Some(Placement { dimension, confirmed: clicked });
            }
            Step::PlaceSharedRadius { view, first, second, .. } => {
                let dimension = DrawingAnnotation::Radius(RadiusDimension {
                    view: *view,
                    arc: format!("{:?}", first.0),
                    fraction: first.1,
                    placement,
                    line_style: RadiusStyle::Short,
                    shared_arcs: vec![RadiusAnchor { arc: format!("{:?}", second.0), fraction: second.1 }],
                    sphere: SpherePrefix::None,
                });
                return Some(Placement { dimension, confirmed: clicked });
            }
            Step::PlaceDiameter { view, target: id, fraction, .. } => {
                let Mode::Diameter(diameter_style) = self.mode else { return None };
                let dimension = DrawingAnnotation::Diameter(DiameterDimension {
                    view: *view,
                    diameter_target: format!("{id:?}"),
                    fraction: *fraction,
                    placement,
                    diameter_style,
                    sphere: self.sphere,
                });
                return Some(Placement { dimension, confirmed: clicked });
            }
            Step::PlaceSlope { view, edge, opposite, fraction, .. } => {
                let Mode::Slope(format) = self.mode else { return None };
                let dimension = DrawingAnnotation::Slope(SlopeDimension {
                    view: *view,
                    direct: self.direct,
                    slope_edge: format!("{edge:?}"),
                    opposite: opposite.map(|id| format!("{id:?}")),
                    fraction: *fraction,
                    placement,
                    format,
                });
                return Some(Placement { dimension, confirmed: clicked });
            }
            Step::PlaceRect { view, edges, fraction, .. } => {
                let dimension = DrawingAnnotation::RectSection(RectSectionDimension {
                    view: *view,
                    rect_edges: edges.map(|id| format!("{id:?}")),
                    fraction: *fraction,
                    placement,
                });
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
    fn ordinate_keeps_the_origin_and_snapped_placement_until_reset() {
        let anchor = |name| Target::Anchor(TopoId::derive(name).finish(), AnchorKind::Center);
        let origin = anchor("origin");
        let view = DimensionView::Top;
        for direction in [LinearDirection::Horizontal, LinearDirection::Vertical] {
            let mut tool = DimensionTool::new(Mode::Linear(direction));
            tool.series = Series::Ordinate;
            tool.square = true;
            tool.step = Step::Place { sheet: "drawing".into(), view, first: origin, second: Some(anchor("first")) };
            let snapped = [120.0, 60.0];
            tool.finish(snapped);
            let Step::Second { first, .. } = tool.step else { panic!("expected the previous origin") };
            assert!(first == origin);
            let cursor = [95.0, 48.0];
            let next = |tool: &DimensionTool| {
                let Some(DrawingAnnotation::Linear(dimension)) = tool.dimension(view, first, Some(anchor("next")), cursor) else {
                    panic!("expected an ordinate")
                };
                assert!(dimension.from_zero && !dimension.square);
                dimension.placement
            };
            assert_eq!(next(&tool), snapped);
            tool.reset();
            assert_eq!(next(&tool), cursor);
        }
    }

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

        let mut tool = DimensionTool::new(Mode::Linear(LinearDirection::Vertical));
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
            tool.finish(placement);
            assert!(matches!(tool.step, Step::First));
        });
        output.textures_delta.clear();
    }

    #[test]
    fn slope_and_taper_follow_visible_generators_after_json_roundtrip() {
        let model = serde_json::json!({"format":"datum/1","features":[
            {"name":"outline","op":"sketch","sketch":{
                "points":{"a":[0,-2],"b":[40,0],"c":[40,20],"d":[0,22]},
                "lines":{"ab":{"from":"a","to":"b"},"bc":{"from":"b","to":"c"},"cd":{"from":"c","to":"d"},"da":{"from":"d","to":"a"}}}},
            {"name":"body","op":"extrude","inputs":["outline"],"mode":"new","z0":0,"z1":2},
            {"name":"drawing","op":"drawing_sheet","inputs":["body"],"standard":"ESKD","format":"A4"}
        ]});
        let mut graph = datum_model::parse(&model.to_string()).unwrap();
        let evaluation = datum_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = datum_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
        let page = &pages[0];
        let geometry = &page.dimension_views[&DimensionView::Top];
        let mut edges: Vec<_> = geometry.slope_targets().collect();
        assert!(geometry.chamfer_targets(false).next().is_none());
        assert_eq!(edges.len(), 2);
        edges.sort_by(|(_, a), (_, b)| b[0][1].total_cmp(&a[0][1]));
        let middle = |[a, b]: [[f64; 2]; 2]| [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
        let first = middle(edges[0].1);
        let second = middle(edges[1].1);
        assert_eq!(geometry.taper_gradient(edges[1].0, edges[0].0), Some(-0.1));
        assert_eq!(geometry.taper_gradient(edges[0].0, edges[0].0), None);
        let screen = |[x, y]: [f64; 2]| egui::pos2((x * 10.0) as f32, (y * 10.0) as f32);
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for direct in [false, true] {
                for (format, text) in
                    [(SlopeFormat::Ratio, "⌳1:20"), (SlopeFormat::Percent, "⌳5%"), (SlopeFormat::PerMille, "⌳50‰"), (SlopeFormat::Taper, "⌲1:10")]
                {
                    let mut tool = DimensionTool::new(Mode::Slope(format));
                    assert!(!tool.direct);
                    tool.direct = direct;
                    let mut pick = |point| tool.on_page(page, ui.painter(), screen, Some((screen(point), point)), true);
                    assert!(pick(first).is_none());
                    if format == SlopeFormat::Taper {
                        assert!(pick(second).is_none());
                    }
                    let start = if direct {
                        let hover = tool.on_page(page, ui.painter(), screen, Some((screen(first), first)), false).unwrap();
                        let preview = page.preview_annotation(&hover.dimension, &fonts).unwrap();
                        let (label, _) = page.preview_texts(&preview).find(|(_, active)| *active).unwrap();
                        Some(label.anchor)
                    } else {
                        None
                    };
                    let cursor = if direct { [first[0] + 2.0, first[1]] } else { [first[0] + 10.0, first[1] + 10.0] };
                    let placement = tool.on_page(page, ui.painter(), screen, Some((screen(cursor), cursor)), true).unwrap();
                    assert!(placement.confirmed);
                    let json = serde_json::to_string(&placement.dimension).unwrap();
                    let dimension: DrawingAnnotation = serde_json::from_str(&json).unwrap();
                    let DrawingAnnotation::Slope(slope) = &dimension else { panic!("expected slope or taper") };
                    assert_eq!(slope.direct, direct);
                    assert_eq!(slope.placement, cursor);
                    let preview = page.preview_annotation(&dimension, &fonts).unwrap();
                    let (label, _) = page.preview_texts(&preview).find(|(t, active)| *active && t.text == text).unwrap();
                    if let Some(start) = start {
                        assert!(label.anchor[0] > start[0]);
                        assert_eq!(label.anchor[1] == start[1], format == SlopeFormat::Taper);
                    }
                    if direct && format != SlopeFormat::Taper {
                        assert_eq!(format!("{:.2}", label.style.angle_deg), "-2.86");
                    } else {
                        assert_eq!(label.style.angle_deg, 0.0);
                    }
                    let metadata = std::collections::BTreeMap::from([(
                        datum_model::drawing::dimensions::METADATA_KEY.to_owned(),
                        serde_json::json!([dimension]),
                    )]);
                    graph.set_metadata(graph.find("drawing").unwrap(), metadata);
                    let saved = datum_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
                    let saved = &saved[0];
                    assert!(saved.sheet.texts.contains(label));
                    let strokes: Vec<_> = page.preview_strokes(&preview).map(|(stroke, _, _)| stroke).collect();
                    let export = |strokes| datum_drawing::pdf::export(&[datum_drawing::pdf::Page { sheet: &saved.sheet, strokes }], &fonts).unwrap();
                    assert_eq!(export(&strokes), export(&saved.strokes));
                }
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn switch_chamfer_and_slope_modes_in_the_toolbar() {
        use egui_kittest::kittest::Queryable;
        let i18n = crate::i18n::I18n::of("en");
        let mut h = egui_kittest::Harness::builder()
            .with_size([900., 400.])
            .build_ui_state(|ui, view: &mut DrawingView| view.dimension_controls(ui, &i18n), DrawingView::default());
        for (label, enabled) in [
            ("Chamfer 45°", false),
            ("Omit chamfer (leg ≤ 1 mm on paper)", true),
            ("Omit chamfer (leg ≤ 1 mm on paper)", false),
            ("Slope", false),
            ("At surface", true),
            ("On shelf", false),
            ("Taper", false),
            ("Above axis", true),
        ] {
            h.get_by_label(label).click();
            h.run();
            let tool = h.state().dimension.as_ref().unwrap();
            assert_eq!(if tool.mode == Mode::Chamfer { tool.omitted } else { tool.direct }, enabled);
        }
    }

    #[test]
    fn chamfer_measures_leg_on_both_axes() {
        check_chamfer(2.0, 1.0, false, "2×45°");
    }

    #[test]
    fn omitted_chamfer_restores_corner_up_to_one_paper_mm() {
        check_chamfer(0.6, 1.0, true, "0,6×45°");
        check_chamfer(1.0, 1.0, true, "1×45°");
        check_chamfer(2.0, 2.0, true, "2×45°");
    }

    fn check_chamfer(leg: f64, scale: f64, omitted: bool, text: &str) {
        let mut model: serde_json::Value = serde_json::from_str(include_str!("../../../../tests/models/edge-finish.json")).unwrap();
        let feature = model["features"].as_array_mut().unwrap().iter_mut().find(|f| f["name"] == "chamfer").unwrap();
        feature["size"] = serde_json::json!(leg);
        if scale == 2.0 {
            // Force the A4 view to 1:2 without changing the bevel in the top view.
            model["features"][1]["z1"] = serde_json::json!(245);
        }
        model["features"].as_array_mut().unwrap().push(serde_json::json!({
            "name": "drawing", "op": "drawing_sheet", "inputs": ["chamfer"], "standard": "ESKD", "format": "A4"
        }));
        let mut graph = datum_model::parse(&model.to_string()).unwrap();
        let evaluation = datum_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = datum_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
        let page = &pages[0];
        let (view, geometry) = page.dimension_views.iter().find(|(_, g)| g.chamfer_targets(false).next().is_some()).expect("visible chamfer");
        assert_eq!(geometry.chamfer_targets(true).next().is_some(), leg / scale <= 1.0);
        let (_, [a, b]) = geometry.chamfer_targets(omitted).next().unwrap();
        assert_eq!(format!("{:.1}", (a[0] - b[0]).abs()), format!("{:.1}", leg / scale));
        let center = [(a[0] + b[0]) / 2., (a[1] + b[1]) / 2.];
        let screen = |[x, y]: [f64; 2]| egui::pos2((x * 10.) as f32, (y * 10.) as f32);
        let mut output = egui::Context::default().run_ui(Default::default(), |ui| {
            let cursors = if omitted {
                &[[center[0] - 10., center[1] - 10.], [center[0] - 20., center[1] - 15.]][..]
            } else {
                &[[center[0] + 15., center[1]], [center[0], center[1] + 15.]][..]
            };
            for &cursor in cursors {
                let mut tool = DimensionTool::new(Mode::Chamfer);
                tool.omitted = omitted;
                let mut pick = |point| tool.on_page(page, ui.painter(), screen, Some((screen(point), point)), true);
                assert!(pick(center).is_none());
                let placed = pick(cursor).unwrap();
                assert!(placed.confirmed);
                let dimension: DrawingAnnotation = serde_json::from_value(serde_json::json!(placed.dimension)).unwrap();
                assert_eq!(dimension.view(), *view);
                let preview = page.preview_annotation(&dimension, &fonts).unwrap();
                let (label, _) = page.preview_texts(&preview).find(|(t, active)| *active && t.text == text).unwrap();
                if omitted {
                    assert!(preview.can_place(page));
                    let tip = [a[0].min(b[0]), a[1].min(b[1])];
                    let segment = |p, q| {
                        page.preview_strokes(&preview).any(|(stroke, _, active)| {
                            !active && matches!(stroke.geometry, Geometry::Line{from,to} if [from,to]==[p,q] || [from,to]==[q,p])
                        })
                    };
                    assert!(!segment(a, b));
                    assert!(segment(a, tip) && segment(b, tip));
                } else {
                    // Short dimensions can use horizontal shelves on either axis.
                    let (extension, _, _) = page.preview_strokes(&preview).find(|(_, _, active)| *active).unwrap();
                    let Geometry::Line { from, to } = extension.geometry else { panic!("expected extension line") };
                    assert_eq!(from[0] == to[0], cursor[0] == center[0]);
                    assert_eq!(from[1] == to[1], cursor[1] == center[1]);
                }
                graph.set_metadata(
                    graph.find("drawing").unwrap(),
                    std::collections::BTreeMap::from([(datum_model::drawing::dimensions::METADATA_KEY.to_owned(), serde_json::json!([dimension]))]),
                );
                let saved = datum_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
                let saved = &saved[0];
                assert!(saved.sheet.texts.contains(label));
                let strokes: Vec<_> = page.preview_strokes(&preview).map(|(stroke, _, _)| stroke).collect();
                let export = |strokes| datum_drawing::pdf::export(&[datum_drawing::pdf::Page { sheet: &saved.sheet, strokes }], &fonts).unwrap();
                assert_eq!(export(&strokes), export(&saved.strokes));
            }
        });
        // The cap edge keeps its ID across edits. The annotation must disappear
        // for unequal offsets and reattach on return to 45°, including at 1 mm.
        if leg == 1.0 {
            let ix = graph.find("chamfer").unwrap();
            for (distance, angle, valid) in [(Some(2.), None, false), (Some(leg), None, true), (None, Some(30.), false), (None, Some(45.), true)] {
                let mut op = graph.nodes()[ix as usize].op.clone();
                let datum_ops::Op::EdgeFinish { edge, second, angle_deg, base_faces, .. } = &mut op else { unreachable!() };
                base_faces.insert(edge.clone(), "41f252b3b4add083b31c6912273e650b".into());
                *second = distance.map(datum_math::expr::Num::Value);
                *angle_deg = angle.map(datum_math::expr::Num::Value);
                graph.set_op(ix, op).unwrap();
                let evaluation = datum_graph::Evaluator::default().evaluate(&graph);
                let sheets = datum_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
                assert_eq!(sheets[0].unresolved_dimensions.is_empty(), valid);
                assert_eq!(sheets[0].sheet.texts.iter().any(|t| t.text == text), valid);
            }
        }
        output.textures_delta.clear();
    }

    fn flange_instances(dimensions: serde_json::Value) -> Vec<DrawingPage> {
        use serde_json::json;
        let mut graph = datum_model::parse(include_str!("../../../../tests/models/drawing-flange.json")).unwrap();
        let views = json!([
            {"direction":"front","origin":[89.,238.],"scale":2.},
            {"id":17,"direction":"front","origin":[36.,77.],"scale":0.5}
        ]);
        graph.set_metadata(
            graph.find("drawing").unwrap(),
            [(datum_model::drawing::VIEWS_KEY.to_owned(), views), (datum_model::drawing::dimensions::METADATA_KEY.to_owned(), dimensions)].into(),
        );
        let evaluation = datum_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        datum_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap()
    }

    fn flange_screen([x, y]: [f64; 2]) -> Pos2 {
        egui::pos2((x * 5.) as f32, ((297. - y) * 5.) as f32)
    }

    #[test]
    fn lost_diameter_repair_stays_on_its_instance_until_cancelled() {
        use egui_kittest::kittest::Queryable;
        let pages = flange_instances(serde_json::json!([{
            "view":{"instance":17}, "diameter_target":"lost", "fraction":0.25, "placement":[143.,177.]
        }]));
        let i18n = crate::i18n::I18n::of("en");
        let mut h = egui_kittest::Harness::builder().with_size([900., 400.]).build_ui_state(
            |ui, view: &mut DrawingView| {
                view.repair_controls(ui, &i18n, &pages);
                view.dimension_controls(ui, &i18n);
            },
            DrawingView::default(),
        );
        h.get_by_label("Pick anchors").click();
        h.run();
        assert_eq!(h.state().repair.as_ref().unwrap().1.view(), DimensionView::Instance(17));
        let tool = h.state_mut().dimension.as_mut().unwrap();
        let mut output = egui::Context::default().run_ui(Default::default(), |ui| {
            for (point, allowed) in [([106.5, 273.], false), ([106., 217.], true)] {
                tool.on_page(&pages[0], ui.painter(), flange_screen, Some((flange_screen(point), point)), true);
                assert_eq!(matches!(tool.step, Step::PlaceDiameter { view: DimensionView::Instance(17), .. }), allowed);
            }
        });
        output.textures_delta.clear();
        h.key_press(egui::Key::Escape);
        h.run();
        assert!(h.state().repair.is_none() && h.state().dimension.is_none());
        h.get_by_label("Pick anchors").click();
        h.run();
        h.get_by_label("Angular dimension").click();
        h.run();
        assert!(h.state().repair.is_none());
        assert!(h.state().dimension.as_ref().unwrap().mode == Mode::Angular);
    }

    #[test]
    fn diameter_clicks_select_the_instance_at_each_scale() {
        let pages = flange_instances(serde_json::json!([]));
        let page = &pages[0];
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut target = None;
            for (view, point) in [(DimensionView::Front, [106.5, 273.]), (DimensionView::Instance(17), [106., 217.])] {
                let mut tool = DimensionTool::new(Mode::Diameter(DiameterStyle::Inside));
                let mut pick = |point| tool.on_page(page, ui.painter(), flange_screen, Some((flange_screen(point), point)), true);
                pick(point);
                let Some(Placement { dimension: DrawingAnnotation::Diameter(d), confirmed: true }) = pick([point[0] + 10., point[1] + 5.]) else {
                    panic!("expected a diameter on {view:?}");
                };
                assert_eq!(d.view, view);
                assert_eq!(d.fraction, 0.25);
                assert_eq!(target.get_or_insert(d.diameter_target.clone()), &d.diameter_target);
            }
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
        let mut tool = DimensionTool::new(Mode::Angular);
        tool.series = Series::Baseline;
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
            tool.finish(placement);
            assert!(tool.on_page(page, ui.painter(), screen, Some((screen(other_view), other_view)), true).is_none());
            assert!(matches!(&tool.step, Step::Second { sheet, view: DimensionView::Top, first: Target::Edge(id) }
                if sheet == &page.name && *id == horizontal_id));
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
                let mut tool = DimensionTool::new(mode);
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
                tool.finish(placement);
                assert!(matches!(tool.step, Step::First));
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn clicking_two_points_and_the_paper_places_a_horizontal_dimension() {
        for series in [Series::Single, Series::Baseline, Series::Chain] {
            horizontal_dimension(series);
        }
    }

    fn horizontal_dimension(series: Series) {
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

        let mut view = DrawingView { dimension: Some(DimensionTool::new(Mode::Linear(LinearDirection::Horizontal))), ..DrawingView::default() };
        view.dimension.as_mut().unwrap().series = series;
        let ctx = egui::Context::default();
        let bounds = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(1100.0, 650.0));
        let input = |events| egui::RawInput { screen_rect: Some(bounds), events, ..Default::default() };
        let mut action = None;
        let mut first_frame = ctx.run_ui(input(Vec::new()), |ui| {
            action = preview.show(ui, &mut view, &Default::default(), |_, _| false);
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
                action = preview.show(ui, &mut view, &Default::default(), |_, _| false);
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

        let tool = view.dimension.as_mut().unwrap();
        let previous = match series {
            Series::Single => {
                assert!(matches!(tool.step, Step::First));
                return;
            }
            Series::Baseline | Series::Ordinate => 0,
            Series::Chain => 1,
        };
        let middle = points.iter().copied().find(|p| p[0] > points[0][0] && p[0] < points.last().unwrap()[0]).unwrap();
        let _ = ctx.run_ui(input(Vec::new()), |ui| {
            let pick = |tool: &mut DimensionTool, at| tool.on_page(page, ui.painter(), screen, Some((screen(at), at)), true);
            let repeated = if previous == 0 { points[0] } else { *points.last().unwrap() };
            assert!(pick(tool, repeated).is_none());
            assert!(tool.invalid_pair);
            let Some(Placement { dimension: DrawingAnnotation::Linear(next), confirmed: false }) = pick(tool, middle) else {
                panic!("expected a second dimension preview");
            };
            assert_eq!(next.anchors[0].id, dimension.anchors[previous].id);
            assert_eq!(next.view, dimension.view);
            tool.reset();
            assert!(matches!(tool.step, Step::First));
            assert!(!tool.invalid_pair);
        });
    }

    #[test]
    fn diameter_and_shared_radius_tools_place_annotations() {
        let graph = datum_model::parse(include_str!("../../../../examples/sheet_drawing_a4.json")).unwrap();
        let evaluation = datum_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = datum_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
        let page = &pages[1];
        let view = DimensionView::Flat;
        let geometry = &page.dimension_views[&view];
        let screen = |[x, y]: [f64; 2]| egui::pos2((x * 10.0) as f32, (y * 10.0) as f32);
        let ctx = egui::Context::default();

        if let Some((circle_id, Geometry::Arc { center, radius_mm, .. })) = geometry.diameter_targets(DiameterStyle::Inside).into_iter().next() {
            let pick_pt = [center[0] + radius_mm, center[1]];
            let place_pt = [center[0] + radius_mm + 10.0, center[1]];
            let mut tool = DimensionTool::new(Mode::Diameter(DiameterStyle::Inside));
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                assert!(tool.on_page(page, ui.painter(), screen, Some((screen(pick_pt), pick_pt)), true).is_none());
                let Some(Placement { dimension: DrawingAnnotation::Diameter(dim), confirmed: true }) =
                    tool.on_page(page, ui.painter(), screen, Some((screen(place_pt), place_pt)), true)
                else {
                    panic!("expected confirmed diameter");
                };
                assert_eq!(dim.diameter_target, format!("{circle_id:?}"));
                assert_eq!(dim.diameter_style, DiameterStyle::Inside);
            });
            output.textures_delta.clear();
        }
    }
}
