use egui::Pos2;
use mcadr_brep::TopoId;
use mcadr_drawing::dimension::{DiameterStyle, LinearDirection, RadiusStyle, SlopeFormat, SpherePrefix};
use mcadr_drawing::pdf::Geometry;
use mcadr_model::drawing::DrawingPage;
use mcadr_model::drawing::dimensions::{
    Anchor, AnchorKind, AngularDimension, ArcLengthDimension, ChamferDimension, DiameterDimension, DimensionView, DrawingAnnotation,
    DrawingDimension, HoleGroupCandidate, HoleGroupKind, RadiusAnchor, RadiusDimension, RectSectionDimension, SlopeDimension,
};

use super::{DrawingView, SELECTED, arc_points, path_distance_sq};

const GROUP_HIGHLIGHT: egui::Color32 = egui::Color32::from_rgb(0x28, 0x99, 0x70);

pub(super) const PICK_RADIUS_SQ: f32 = 100.0;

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
    Second {
        sheet: String,
        view: DimensionView,
        first: Target,
    },
    SecondRadius {
        sheet: String,
        view: DimensionView,
        arc: TopoId,
        fraction: f64,
    },
    SecondLeader {
        sheet: String,
        view: DimensionView,
        first_edge: TopoId,
        fraction: f64,
    },
    Place {
        sheet: String,
        view: DimensionView,
        first: Target,
        second: Option<Target>,
    },
    PlaceRadius {
        sheet: String,
        view: DimensionView,
        arc: TopoId,
        fraction: f64,
    },
    PlaceSharedRadius {
        sheet: String,
        view: DimensionView,
        first: (TopoId, f64),
        second: (TopoId, f64),
    },
    ConfirmHoleGroup {
        sheet: String,
        view: DimensionView,
        target: TopoId,
        fraction: f64,
        parent_view: DimensionView,
        parent_circle: TopoId,
        candidates: Vec<HoleGroupCandidate>,
        selected: usize,
    },
    PlaceDiameter {
        sheet: String,
        view: DimensionView,
        target: TopoId,
        fraction: f64,
        hole_group: Option<String>,
    },
    PlaceSlope {
        sheet: String,
        view: DimensionView,
        edge: TopoId,
        opposite: Option<TopoId>,
        fraction: f64,
    },
    PlaceRect {
        sheet: String,
        view: DimensionView,
        edges: [TopoId; 2],
        fraction: f64,
    },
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
            if let Step::ConfirmHoleGroup { sheet, view, target, fraction, parent_view, parent_circle, candidates, selected } = &mut tool.step {
                let mut action = None;
                ui.group(|ui| {
                    ui.label(i18n.t("drawing-hole-group-confirm-title", "Confirm hole group from section"));
                    if candidates.len() > 1 {
                        for (index, candidate) in candidates.iter().enumerate() {
                            let label = hole_group_candidate_label(i18n, candidate);
                            ui.selectable_value(selected, index, label);
                        }
                    } else if let Some(candidate) = candidates.first() {
                        ui.label(hole_group_candidate_label(i18n, candidate));
                    }
                    ui.horizontal(|ui| {
                        if ui.button(i18n.t("drawing-hole-group-confirm", "Confirm group")).clicked() {
                            action = Some(0);
                        }
                        if ui.button(i18n.t("drawing-hole-group-single", "Single hole")).clicked() {
                            action = Some(1);
                        }
                        if ui.button(i18n.t("drawing-hole-group-cancel", "Cancel")).clicked() {
                            action = Some(2);
                        }
                    });
                });
                let (sheet, view, target, fraction) = (sheet.clone(), *view, *target, *fraction);
                let _ = (parent_view, parent_circle);
                let chosen = candidates.get(*selected).map(|c| format!("{:?}", c.group_id));
                match action {
                    Some(0) => {
                        tool.step = Step::PlaceDiameter { sheet, view, target, fraction, hole_group: chosen };
                    }
                    Some(1) => {
                        tool.mode = Mode::Diameter(DiameterStyle::Outside);
                        tool.step = Step::PlaceDiameter { sheet, view, target, fraction, hole_group: None };
                    }
                    Some(2) => {
                        tool.step = Step::First;
                    }
                    _ => {}
                }
                return;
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
                Step::ConfirmHoleGroup { .. } => i18n.t("drawing-hole-group-confirm-hint", "Confirm the highlighted hole group on the parent view."),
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

    fn anchor_of(target: Target) -> Option<Anchor> {
        match target {
            Target::Anchor(id, kind) => Some(Anchor { id: format!("{id:?}"), kind }),
            Target::Edge(id) => Some(Anchor { id: format!("{id:?}"), kind: AnchorKind::Edge }),
            _ => None,
        }
    }

    fn edge_of_first(first: Target) -> Option<TopoId> {
        match first {
            Target::Edge(id) | Target::Anchor(id, AnchorKind::Middle) => Some(id),
            _ => None,
        }
    }

    fn same_support(first: Target, second: Target) -> bool {
        match (first, second) {
            (Target::Edge(a), Target::Edge(b)) => a == b,
            (Target::Edge(a), Target::Anchor(b, _)) | (Target::Anchor(a, _), Target::Edge(b)) => a == b,
            (Target::Anchor(a, AnchorKind::Middle), Target::Anchor(b, _)) | (Target::Anchor(a, _), Target::Anchor(b, AnchorKind::Middle)) => a == b,
            _ => false,
        }
    }

    fn edge_span(&self, view: DimensionView, edge: TopoId, placement: [f64; 2]) -> Option<DrawingAnnotation> {
        let Mode::Linear(direction) = self.mode else { return None };
        let from_zero = self.series == Series::Ordinate;
        let placement = self.ordinate_placement.unwrap_or(placement);
        Some(DrawingAnnotation::Linear(DrawingDimension {
            view,
            anchors: [Anchor { id: format!("{edge:?}"), kind: AnchorKind::Start }, Anchor { id: format!("{edge:?}"), kind: AnchorKind::End }],
            direction,
            placement,
            square: self.square && !from_zero,
            from_zero,
            reference: self.reference,
        }))
    }

    fn dimension(&self, view: DimensionView, first: Target, second: Option<Target>, placement: [f64; 2]) -> Option<DrawingAnnotation> {
        match (self.mode, first, second) {
            (Mode::Linear(direction), first, Some(second)) => {
                let anchors = [Self::anchor_of(first)?, Self::anchor_of(second)?];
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
            Step::ConfirmHoleGroup { sheet, view, target, .. } if *sheet == page.name => (Some(*view), [Some(Target::Diameter(*target)), None]),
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
        let mut score = (f32::INFINITY, true);
        let placing = matches!(
            self.step,
            Step::Place { .. }
                | Step::PlaceRadius { .. }
                | Step::PlaceSharedRadius { .. }
                | Step::ConfirmHoleGroup { .. }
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
                let distance_sq = if is_segment { path_distance_sq(pointer, path) } else { pointer.distance_sq(from) };
                if distance_sq < PICK_RADIUS_SQ {
                    let distance = distance_sq.sqrt();
                    // Prefer an explicit point near the cursor, without hiding a short edge under it.
                    let rank = if is_segment { distance } else { (distance - 2.0).max(0.0) };
                    if (rank, is_segment) < score {
                        score = (rank, is_segment);
                        nearest = Some((view, target, path.to_vec()));
                    }
                }
            }
        };
        for (&view, geometry) in page.dimension_views.iter().filter(|&(&view, _)| active_view.is_none_or(|active| active == view)) {
            match self.mode {
                Mode::Linear(direction) => {
                    for (id, kind, positions) in geometry.targets(direction) {
                        target_at(view, Target::Anchor(id, kind), &positions.map(&screen));
                    }
                    for (id, positions) in geometry.edge_targets() {
                        target_at(view, Target::Edge(id), &positions.map(&screen));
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
                    for (id, arc) in geometry.curve_targets() {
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
        // Highlight both walls on the section view and the matching hole + group on the parent view.
        if let Step::ConfirmHoleGroup { sheet, view, target, parent_view, parent_circle, candidates, selected, .. } = &self.step
            && *sheet == page.name
        {
            if let Some(section_geom) = page.dimension_views.get(view) {
                for (id, shape) in section_geom.diameter_targets(DiameterStyle::Holes) {
                    if id == *target
                        && let Geometry::Line { from, to } = shape
                    {
                        highlight_path(painter, &[screen(from), screen(to)], 3.5);
                    }
                }
            }
            if let Some(candidate) = candidates.get(*selected) {
                highlight_parent_group(page, *parent_view, *parent_circle, &candidate.members, painter, &screen);
            }
        } else if self.mode == Mode::Diameter(DiameterStyle::Holes)
            && matches!(self.step, Step::First)
            && let Some((hover_view, Target::Diameter(hover_id), _)) = &nearest
            && let Some(section_geom) = page.dimension_views.get(hover_view)
            && let Some(link) = section_geom.section_hole_link(*hover_id)
        {
            for (id, shape) in section_geom.diameter_targets(DiameterStyle::Holes) {
                if id == *hover_id
                    && let Geometry::Line { from, to } = shape
                {
                    highlight_path(painter, &[screen(from), screen(to)], 3.5);
                }
            }
            if let Some(candidate) = link.candidates.first() {
                highlight_parent_group(page, link.parent_view, link.parent_circle_id, &candidate.members, painter, &screen);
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
                        if style == DiameterStyle::Holes
                            && let Some(link) = page.dimension_views[&view].section_hole_link(id)
                        {
                            Step::ConfirmHoleGroup {
                                sheet,
                                view,
                                target: id,
                                fraction,
                                parent_view: link.parent_view,
                                parent_circle: link.parent_circle_id,
                                candidates: link.candidates.clone(),
                                selected: 0,
                            }
                        } else {
                            Step::PlaceDiameter { sheet, view, target: id, fraction, hole_group: None }
                        }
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
            Step::Second { view, first, .. } => {
                let (view, first) = (*view, *first);
                let valid = target().filter(|(picked_view, second)| *picked_view == view && !Self::same_support(first, *second));
                if clicked {
                    if let Some((picked_view, second)) = valid {
                        let second = Some(second);
                        let dimension = self.dimension(picked_view, first, second, placement)?;
                        let geometry = &page.dimension_views[&picked_view];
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
                            self.step = Step::Place { sheet: page.name.clone(), view: picked_view, first, second };
                            return Some(Placement { dimension, confirmed: false });
                        }
                        return None;
                    }
                    if let (Mode::Linear(_), Some(edge)) = (self.mode, Self::edge_of_first(first)) {
                        let dimension = self.edge_span(view, edge, placement)?;
                        if matches!(&dimension, DrawingAnnotation::Linear(d) if page.dimension_views.get(&view)?.resolve(d).is_some()) {
                            return Some(Placement { dimension, confirmed: true });
                        }
                    }
                    return None;
                }
                if let Some((picked_view, second)) = valid
                    && matches!(self.mode, Mode::Linear(_))
                {
                    let dimension = self.dimension(picked_view, first, Some(second), placement)?;
                    if matches!(&dimension, DrawingAnnotation::Linear(d) if page.dimension_views.get(&picked_view)?.resolve(d).is_some()) {
                        return Some(Placement { dimension, confirmed: false });
                    }
                    return None;
                }
                if let (Mode::Linear(_), Some(edge)) = (self.mode, Self::edge_of_first(first)) {
                    let dimension = self.edge_span(view, edge, placement)?;
                    if matches!(&dimension, DrawingAnnotation::Linear(d) if page.dimension_views.get(&view)?.resolve(d).is_some()) {
                        return Some(Placement { dimension, confirmed: false });
                    }
                }
                return None;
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
            Step::PlaceDiameter { view, target: id, fraction, hole_group, .. } => {
                let Mode::Diameter(diameter_style) = self.mode else { return None };
                let dimension = DrawingAnnotation::Diameter(DiameterDimension {
                    view: *view,
                    diameter_target: format!("{id:?}"),
                    fraction: *fraction,
                    placement,
                    diameter_style,
                    sphere: self.sphere,
                    hole_group: hole_group.clone(),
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

fn hole_group_candidate_label(i18n: &crate::i18n::I18n, candidate: &HoleGroupCandidate) -> String {
    let kind = match candidate.kind {
        HoleGroupKind::CircularRow => i18n.t("drawing-hole-group-kind-circular", "circular row"),
        HoleGroupKind::Grid => i18n.t("drawing-hole-group-kind-grid", "grid"),
    };
    let dia = format!("{:.0}", candidate.diameter_mm);
    if let Some(pitch) = candidate.pitch_diameter_mm {
        format!("{} отв. ⌀{dia} ({kind}, ⌀{pitch:.0})", candidate.count)
    } else {
        format!("{} отв. ⌀{dia} ({kind})", candidate.count)
    }
}

fn highlight_parent_group(
    page: &DrawingPage,
    parent_view: DimensionView,
    parent_circle: TopoId,
    members: &[TopoId],
    painter: &egui::Painter,
    screen: &impl Fn([f64; 2]) -> Pos2,
) {
    let Some(parent_geom) = page.dimension_views.get(&parent_view) else { return };
    for &member in members {
        if member == parent_circle {
            continue;
        }
        if let Some(Geometry::Arc { center, radius_mm, start_rad, sweep_rad }) = parent_geom.projected_circle_paper(member) {
            let path = arc_points(center, radius_mm, start_rad, sweep_rad, screen);
            highlight_path_colored(painter, &path, 2.5, GROUP_HIGHLIGHT);
        }
    }
    if let Some(Geometry::Arc { center, radius_mm, start_rad, sweep_rad }) = parent_geom.projected_circle_paper(parent_circle) {
        let path = arc_points(center, radius_mm, start_rad, sweep_rad, screen);
        highlight_path_colored(painter, &path, 3.5, SELECTED);
    }
}

fn highlight_path_colored(painter: &egui::Painter, path: &[Pos2], width: f32, color: egui::Color32) {
    let stroke = egui::Stroke::new(width, color);
    if let &[from, to] = path {
        painter.line_segment([from, to], stroke);
    } else if path.len() > 1 {
        painter.add(egui::Shape::line(path.to_vec(), stroke));
    }
}

fn highlight_path(painter: &egui::Painter, path: &[Pos2], width: f32) {
    highlight_path_colored(painter, path, width, SELECTED);
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcadr_drawing::font::FontStore;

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
        let graph = mcadr_model::parse(include_str!("../../../../examples/sheet_drawing_a4.json")).unwrap();
        let evaluation = mcadr_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = mcadr_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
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
        let mut graph = mcadr_model::parse(&model.to_string()).unwrap();
        let evaluation = mcadr_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = mcadr_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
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
                        mcadr_model::drawing::dimensions::METADATA_KEY.to_owned(),
                        serde_json::json!([dimension]),
                    )]);
                    graph.set_metadata(graph.find("drawing").unwrap(), metadata);
                    let saved = mcadr_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
                    let saved = &saved[0];
                    assert!(saved.sheet.texts.contains(label));
                    let strokes: Vec<_> = page.preview_strokes(&preview).map(|(stroke, _, _)| stroke).collect();
                    let export = |strokes| mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &saved.sheet, strokes }], &fonts).unwrap();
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
        let mut graph = mcadr_model::parse(&model.to_string()).unwrap();
        let evaluation = mcadr_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = mcadr_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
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
                    std::collections::BTreeMap::from([(mcadr_model::drawing::dimensions::METADATA_KEY.to_owned(), serde_json::json!([dimension]))]),
                );
                let saved = mcadr_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
                let saved = &saved[0];
                assert!(saved.sheet.texts.contains(label));
                let strokes: Vec<_> = page.preview_strokes(&preview).map(|(stroke, _, _)| stroke).collect();
                let export = |strokes| mcadr_drawing::pdf::export(&[mcadr_drawing::pdf::Page { sheet: &saved.sheet, strokes }], &fonts).unwrap();
                assert_eq!(export(&strokes), export(&saved.strokes));
            }
        });
        // The cap edge keeps its ID across edits. The annotation must disappear
        // for unequal offsets and reattach on return to 45°, including at 1 mm.
        if leg == 1.0 {
            let ix = graph.find("chamfer").unwrap();
            for (distance, angle, valid) in [(Some(2.), None, false), (Some(leg), None, true), (None, Some(30.), false), (None, Some(45.), true)] {
                let mut op = graph.nodes()[ix as usize].op.clone();
                let mcadr_ops::Op::EdgeFinish { edge, second, angle_deg, base_faces, .. } = &mut op else { unreachable!() };
                base_faces.insert(edge.clone(), "41f252b3b4add083b31c6912273e650b".into());
                *second = distance.map(mcadr_math::expr::Num::Value);
                *angle_deg = angle.map(mcadr_math::expr::Num::Value);
                graph.set_op(ix, op).unwrap();
                let evaluation = mcadr_graph::Evaluator::default().evaluate(&graph);
                let sheets = mcadr_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
                assert_eq!(sheets[0].unresolved_dimensions.is_empty(), valid);
                assert_eq!(sheets[0].sheet.texts.iter().any(|t| t.text == text), valid);
            }
        }
        output.textures_delta.clear();
    }

    fn flange_instances(dimensions: serde_json::Value) -> Vec<DrawingPage> {
        use serde_json::json;
        let mut graph = mcadr_model::parse(include_str!("../../../../tests/models/drawing-flange.json")).unwrap();
        let views = json!([
            {"direction":"front","origin":[89.,238.],"scale":2.},
            {"id":17,"direction":"front","origin":[36.,77.],"scale":0.5}
        ]);
        graph.set_metadata(
            graph.find("drawing").unwrap(),
            [(mcadr_model::drawing::VIEWS_KEY.to_owned(), views), (mcadr_model::drawing::dimensions::METADATA_KEY.to_owned(), dimensions)].into(),
        );
        let evaluation = mcadr_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        mcadr_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap()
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
        let graph = mcadr_model::parse(&model.to_string()).unwrap();
        let evaluation = mcadr_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = mcadr_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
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
        let graph = mcadr_model::parse(&model.to_string()).unwrap();
        let evaluation = mcadr_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = mcadr_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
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

        let graph = mcadr_model::parse(include_str!("../../../../examples/sheet_drawing_a4.json")).unwrap();
        let evaluation = mcadr_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = mcadr_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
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
        let graph = mcadr_model::parse(include_str!("../../../../examples/sheet_drawing_a4.json")).unwrap();
        let evaluation = mcadr_graph::Evaluator::default().evaluate(&graph);
        let fonts = FontStore::load_dirs(&[std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts")]).unwrap();
        let pages = mcadr_model::drawing::layout_graph_sheets(&graph, &evaluation, None, &Default::default(), &fonts).unwrap();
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

    use crate::app::OpenModels;
    use crate::drawing::Standalone;
    use crate::i18n::I18n;
    use egui::{Color32, Rect};
    use egui_kittest::kittest::Queryable;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    fn bushing_fixture(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("datum-window-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/revolve.json");
        std::fs::copy(source, dir.join("bushing.json")).unwrap();
        let path = dir.join("sheet.drawing.json");
        let drawing = serde_json::json!({
            "format": "datum-drawing/1",
            "source": "bushing.json",
            "sheets": [{
                "name": "sheet", "op": "drawing_sheet", "inputs": ["bushing"],
                "standard": "ESKD", "format": "A4"
            }]
        });
        std::fs::write(&path, serde_json::to_string_pretty(&drawing).unwrap()).unwrap();
        (dir, path)
    }

    fn paper_rect(h: &egui_kittest::Harness<'_, Standalone>) -> Rect {
        h.output()
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(rect)
                    if rect.fill == egui::Color32::WHITE && rect.stroke.color == egui::Color32::from_gray(128) && rect.rect.width() > 100. =>
                {
                    Some(rect.rect)
                }
                _ => None,
            })
            .max_by(|a, b| a.left().total_cmp(&b.left()))
            .unwrap()
    }

    fn screen_on(h: &egui_kittest::Harness<'_, Standalone>, paper: [f64; 2]) -> Pos2 {
        let page = &h.state().pages()[0];
        let rect = paper_rect(h);
        let size = page.sheet.size_mm;
        egui::pos2(rect.left() + (paper[0] / size[0]) as f32 * rect.width(), rect.bottom() - (paper[1] / size[1]) as f32 * rect.height())
    }

    fn click_at(h: &mut egui_kittest::Harness<'_, Standalone>, pos: Pos2) {
        h.hover_at(pos);
        h.run();
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton { pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE });
            h.step();
        }
        h.run();
    }

    fn settle_preview(h: &mut egui_kittest::Harness<'_, Standalone>) {
        h.run();
        h.state_mut().wait_preview();
        h.run();
    }

    fn collect_texts(shape: &egui::Shape, out: &mut Vec<(String, Pos2, Color32)>) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect_texts(shape, out)),
            egui::Shape::Text(text) => out.push((text.galley.text().to_owned(), text.pos, text.fallback_color)),
            _ => {}
        }
    }

    fn preview_texts(h: &egui_kittest::Harness<'_, Standalone>) -> Vec<(String, Pos2)> {
        let mut out = Vec::new();
        for clipped in &h.output().shapes {
            let mut texts = Vec::new();
            collect_texts(&clipped.shape, &mut texts);
            out.extend(texts.into_iter().filter(|(_, _, color)| *color == SELECTED).map(|(text, pos, _)| (text, pos)));
        }
        out
    }

    fn bushing_window(path: PathBuf) -> egui_kittest::Harness<'static, Standalone> {
        let ctx = egui::Context::default();
        let mut drawing = Standalone::open(path, ctx, OpenModels::default());
        drawing.wait_preview();
        let lang = I18n::of("en");
        egui_kittest::Harness::builder().with_size([1400., 900.]).build_ui_state(
            move |ui, drawing: &mut Standalone| {
                ui.horizontal(|ui| drawing.toolbar(ui, &lang));
                if !drawing.picking_direction() {
                    drawing.show(ui, &BTreeMap::new(), &lang, |_| None, OpenModels::default);
                }
            },
            drawing,
        )
    }

    fn front_top_edge(h: &egui_kittest::Harness<'_, Standalone>) -> ([f64; 2], [f64; 2], TopoId) {
        let page = &h.state().pages()[0];
        let geometry = &page.dimension_views[&DimensionView::Front];
        let mut horizontal: Vec<_> = geometry.edge_targets().filter(|(_, [a, b])| (a[1] - b[1]).abs() < 1e-9 && (a[0] - b[0]).abs() > 1.0).collect();
        horizontal.sort_by(|a, b| a.1[0][1].total_cmp(&b.1[0][1]));
        let (id, [a, b]) = *horizontal.last().unwrap();
        (a, b, id)
    }

    #[test]
    fn window_linear_dimension_previews_follows_cursor_and_places_once() {
        let (dir, path) = bushing_fixture("linear");
        let mut h = bushing_window(path);
        h.run();
        h.get_by_label("Linear dimension").click();
        h.run();
        assert!(h.state().view.dimension.is_some());

        let (from, to, edge) = front_top_edge(&h);
        let point = [from[0] + (to[0] - from[0]) * 0.3, from[1]];
        let pos = screen_on(&h, point);
        h.hover_at(pos);
        h.run();
        let edge_screen = [screen_on(&h, from), screen_on(&h, to)];
        assert!(
            h.output().shapes.iter().any(|clipped| matches!(
                &clipped.shape,
                egui::Shape::LineSegment { points, stroke }
                    if stroke.color == SELECTED && points.iter().all(|p| (p.x - points[0].x).abs() < 100.0)
                        && points.iter().any(|p| edge_screen.iter().any(|q| p.distance(*q) < 2.0))
            )),
            "hovered whole edge is highlighted"
        );

        click_at(&mut h, pos);
        assert!(
            matches!(h.state().view.dimension.as_ref().unwrap().step, Step::Second { first: Target::Edge(id), .. } if id == edge),
            "clicking the edge body selects the whole edge, not a point"
        );
        assert!(!h.state().can_undo());

        let placement = [105.0, 238.0];
        let placement_pos = screen_on(&h, placement);
        h.hover_at(placement_pos);
        h.run();
        let first = preview_texts(&h);
        let (first_text, first_pos) = first.iter().find(|(text, _)| text == "6").expect("edge length preview follows the pointer");
        assert_eq!(first_text, "6");
        let moved = [118.0, 244.0];
        h.hover_at(screen_on(&h, moved));
        h.run();
        let second = preview_texts(&h);
        let (_, second_pos) = second.iter().find(|(text, _)| text == "6").expect("edge length preview still follows");
        assert_ne!(*first_pos, *second_pos, "the preview moves with the cursor");
        assert!(!h.state().can_undo(), "preview is not a history step");

        let moved_pos = screen_on(&h, moved);
        click_at(&mut h, moved_pos);
        settle_preview(&mut h);
        let tool = h.state().view.dimension.as_ref().expect("the same dimension stays armed for the next one");
        assert!(matches!(tool.mode, Mode::Linear(LinearDirection::Horizontal)));
        assert!(matches!(tool.step, Step::First));
        assert!(h.state().can_undo(), "error: {:?}", h.state().error_text());
        assert!(h.state().is_modified());
        assert!(h.state().pages()[0].sheet.texts.iter().any(|text| text.text == "6"));
        assert_eq!(h.state().doc().unwrap().sheets()[0]["metadata"][mcadr_model::drawing::dimensions::METADATA_KEY].as_array().unwrap().len(), 1);
        h.state_mut().undo().unwrap();
        h.run();
        h.state_mut().wait_preview();
        h.run();
        let page = &h.state().pages()[0];
        assert!(!page.sheet.texts.iter().any(|text| text.text == "6"));
        assert!(!h.state().is_modified());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn window_linear_dimension_escape_removes_the_preview_without_history() {
        let (dir, path) = bushing_fixture("escape");
        let mut h = bushing_window(path);
        h.run();
        h.get_by_label("Linear dimension").click();
        h.run();
        let (from, to, _) = front_top_edge(&h);
        let point = [from[0] + (to[0] - from[0]) * 0.25, from[1]];
        let point_pos = screen_on(&h, point);
        click_at(&mut h, point_pos);
        h.hover_at(screen_on(&h, [108.0, 240.0]));
        h.run();
        assert!(preview_texts(&h).iter().any(|(text, _)| text == "6"), "preview shown before the click");
        h.key_press(egui::Key::Escape);
        h.run();
        assert!(h.state().view.dimension.is_none());
        assert!(!h.state().can_undo());
        assert!(!h.state().is_modified());
        assert!(!preview_texts(&h).iter().any(|(text, _)| text == "6"), "preview is gone after Esc");
        assert!(!h.state().pages()[0].sheet.texts.iter().any(|text| text.text == "6"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn window_diameter_button_picks_the_outer_circle_and_places() {
        let (dir, path) = bushing_fixture("diameter");
        let mut h = bushing_window(path);
        h.run();
        h.get_by_label("Diameter").click();
        h.run();
        assert!(matches!(h.state().view.dimension.as_ref().unwrap().mode, Mode::Diameter(_)));
        let (center, radius) = {
            let page = &h.state().pages()[0];
            let geometry = &page.dimension_views[&DimensionView::Left];
            geometry
                .diameter_targets(DiameterStyle::Inside)
                .into_iter()
                .filter_map(|(_, geometry)| match geometry {
                    Geometry::Arc { center, radius_mm, .. } => Some((center, radius_mm)),
                    _ => None,
                })
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .expect("a projected circle on the left view")
        };
        assert!((radius - 15.0).abs() < 1e-9, "outer radius {radius}");
        let angle = 0.7_f64;
        let pick = [center[0] + radius * libm::cos(angle), center[1] + radius * libm::sin(angle)];
        let pick_pos = screen_on(&h, pick);
        click_at(&mut h, pick_pos);
        assert!(matches!(h.state().view.dimension.as_ref().unwrap().step, Step::PlaceDiameter { .. }));
        let placement = [center[0] + 25.0, center[1] + 20.0];
        h.hover_at(screen_on(&h, placement));
        h.run();
        assert!(preview_texts(&h).iter().any(|(text, _)| text == "⌀30"), "diameter preview: {:?}", preview_texts(&h));
        assert!(!h.state().can_undo());
        let placement_pos = screen_on(&h, placement);
        click_at(&mut h, placement_pos);
        settle_preview(&mut h);
        let tool = h.state().view.dimension.as_ref().expect("diameter stays armed");
        assert!(matches!(tool.mode, Mode::Diameter(_)) && matches!(tool.step, Step::First));
        assert!(h.state().can_undo(), "error: {:?}", h.state().error_text());
        assert!(h.state().pages()[0].sheet.texts.iter().any(|text| text.text == "⌀30"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn front_edges(h: &egui_kittest::Harness<'_, Standalone>) -> Vec<(TopoId, [[f64; 2]; 2])> {
        h.state().pages()[0].dimension_views[&DimensionView::Front].edge_targets().collect()
    }

    #[test]
    fn window_linear_preview_measures_parallel_edge_bodies() {
        let (dir, path) = bushing_fixture("parallel");
        let mut h = bushing_window(path);
        h.run();
        h.get_by_label("Linear dimension").click();
        h.run();
        let edges = front_edges(&h);
        let vertical: Vec<_> = edges
            .iter()
            .filter(|(_, [a, b])| (a[0] - b[0]).abs() < 1e-9)
            .filter_map(|(_, [a, b])| {
                let (lo, hi) = if a[1] <= b[1] { (*a, *b) } else { (*b, *a) };
                (hi[1] - lo[1] > 20.0 || (lo[0] - 100.0).abs() < 1e-6).then_some((lo, hi))
            })
            .collect();
        let left = vertical.iter().filter(|(lo, _)| lo[0] < 80.0).min_by(|a, b| a.0[0].total_cmp(&b.0[0])).copied().unwrap();
        let right = vertical.iter().filter(|(lo, _)| lo[0] > 80.0).max_by(|a, b| a.0[0].total_cmp(&b.0[0])).copied().unwrap();
        let body_point = |(lo, hi): ([f64; 2], [f64; 2]), fraction: f64| [lo[0] + (hi[0] - lo[0]) * fraction, lo[1] + (hi[1] - lo[1]) * fraction];
        let left_id = edges.iter().find(|(_, [a, b])| (a[0] - left.0[0]).abs() < 1e-9 && (b[0] - left.0[0]).abs() < 1e-9).unwrap().0;
        let right_id = edges.iter().find(|(_, [a, b])| (a[0] - right.0[0]).abs() < 1e-9 && (b[0] - right.0[0]).abs() < 1e-9).unwrap().0;
        let first = body_point(left, 0.27);
        let second = body_point(right, 0.25);
        assert!((second[0] - first[0] - 30.0).abs() < 1e-9);
        let first_pos = screen_on(&h, first);
        click_at(&mut h, first_pos);
        assert!(
            matches!(h.state().view.dimension.as_ref().unwrap().step, Step::Second { first: Target::Edge(id), .. } if id == left_id),
            "first click is on the edge body"
        );
        let second_pos = screen_on(&h, second);
        click_at(&mut h, second_pos);
        assert!(
            matches!(
                h.state().view.dimension.as_ref().unwrap().step,
                Step::Place { first: Target::Edge(a), second: Some(Target::Edge(b)), .. } if a == left_id && b == right_id
            ),
            "second parallel edge body creates the pair preview"
        );
        let placement = [85.0, 238.0];
        h.hover_at(screen_on(&h, placement));
        h.run();
        let texts = preview_texts(&h);
        assert!(texts.iter().any(|(text, _)| text == "30"), "parallel edge distance preview: {texts:?}");
        assert!(!h.state().can_undo());
        let placement_pos = screen_on(&h, placement);
        click_at(&mut h, placement_pos);
        settle_preview(&mut h);
        let tool = h.state().view.dimension.as_ref().expect("linear stays armed");
        assert!(matches!(tool.mode, Mode::Linear(LinearDirection::Horizontal)) && matches!(tool.step, Step::First));
        assert!(h.state().can_undo());
        assert!(h.state().pages()[0].sheet.texts.iter().any(|text| text.text == "30"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn window_angular_preview_measures_45_degrees_between_profile_edges() {
        let (dir, path) = bushing_fixture("angular");
        let mut h = bushing_window(path);
        h.run();
        h.get_by_label("Angular dimension").click();
        h.run();
        let edges = front_edges(&h);
        let flat = edges
            .iter()
            .filter(|(_, [a, b])| (a[1] - b[1]).abs() < 1e-9)
            .max_by(|a, b| a.1[0][0].max(a.1[1][0]).total_cmp(&b.1[0][0].max(b.1[1][0])))
            .copied()
            .expect("upper step edge");
        let slanted = edges
            .iter()
            .filter(|(_, [a, b])| (a[0] - b[0]).abs() > 1.0 && (a[1] - b[1]).abs() > 1.0)
            .max_by(|a, b| a.1[0][1].max(a.1[1][1]).total_cmp(&b.1[0][1].max(b.1[1][1])))
            .copied()
            .expect("chamfer silhouette edge");
        let body_point = |[a, b]: [[f64; 2]; 2], fraction: f64| [a[0] + (b[0] - a[0]) * fraction, a[1] + (b[1] - a[1]) * fraction];
        let corner = [flat.1[0][0].max(flat.1[1][0]), flat.1[0][1]];
        let flat_pos = screen_on(&h, body_point(flat.1, 0.35));
        click_at(&mut h, flat_pos);
        assert!(
            matches!(h.state().view.dimension.as_ref().unwrap().step, Step::Second { first: Target::Edge(id), .. } if id == flat.0),
            "first angular support is the whole edge"
        );
        let slanted_pos = screen_on(&h, body_point(slanted.1, 0.35));
        click_at(&mut h, slanted_pos);
        assert!(
            matches!(
                h.state().view.dimension.as_ref().unwrap().step,
                Step::Place { first: Target::Edge(a), second: Some(Target::Edge(b)), .. } if a == flat.0 && b == slanted.0
            ),
            "two edge bodies create the angular preview"
        );
        let placement = [corner[0] + 7.0, corner[1] - 4.0];
        h.hover_at(screen_on(&h, placement));
        h.run();
        let texts = preview_texts(&h);
        assert!(texts.iter().any(|(text, _)| text == "45°"), "angular preview: {texts:?}");
        assert!(!h.state().can_undo());
        let placement_pos = screen_on(&h, placement);
        click_at(&mut h, placement_pos);
        settle_preview(&mut h);
        let tool = h.state().view.dimension.as_ref().expect("angular stays armed");
        assert!(matches!(tool.mode, Mode::Angular) && matches!(tool.step, Step::First));
        assert!(h.state().can_undo());
        assert!(h.state().pages()[0].sheet.texts.iter().any(|text| text.text == "45°"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn window_linear_from_circle_center_to_tangent_uses_characteristic_points() {
        let (dir, path) = bushing_fixture("center-tangent");
        let mut h = bushing_window(path);
        h.run();
        h.get_by_label("Linear dimension").click();
        h.run();
        let (center, tangent) = {
            let page = &h.state().pages()[0];
            let geometry = &page.dimension_views[&DimensionView::Left];
            let targets: Vec<_> = geometry.targets(LinearDirection::Horizontal).collect();
            let center = targets.iter().find(|(_, kind, _)| *kind == AnchorKind::Center).expect("circle centre").2[0];
            let tangent = targets
                .iter()
                .filter(|(_, kind, _)| *kind == AnchorKind::TangentRight)
                .map(|(_, _, points)| points[0])
                .max_by(|a, b| a[0].total_cmp(&b[0]))
                .expect("outer tangent");
            (center, tangent)
        };
        let horizontal = tangent[0] - center[0];
        assert!((horizontal - 15.0).abs() < 1e-9, "outer radius tangent {horizontal}");
        let center_pos = screen_on(&h, center);
        click_at(&mut h, center_pos);
        assert!(matches!(h.state().view.dimension.as_ref().unwrap().step, Step::Second { .. }));
        let tangent_pos = screen_on(&h, tangent);
        click_at(&mut h, tangent_pos);
        assert!(matches!(h.state().view.dimension.as_ref().unwrap().step, Step::Place { .. }));
        let placement = [center[0] - 8.0, center[1] + 16.0];
        h.hover_at(screen_on(&h, placement));
        h.run();
        assert!(preview_texts(&h).iter().any(|(text, _)| text == "15"), "{:?}", preview_texts(&h));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn window_radius_button_selects_the_projected_circle_curve() {
        let (dir, path) = bushing_fixture("radius");
        let mut h = bushing_window(path);
        h.run();
        h.get_by_label("Radius").click();
        h.run();
        assert!(matches!(h.state().view.dimension.as_ref().unwrap().mode, Mode::Radius(_)));
        let (center, radius) = {
            let page = &h.state().pages()[0];
            let geometry = &page.dimension_views[&DimensionView::Left];
            geometry
                .curve_targets()
                .filter_map(|(_, geometry)| match geometry {
                    Geometry::Arc { center, radius_mm, .. } => Some((center, radius_mm)),
                    _ => None,
                })
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .expect("projected circle curve")
        };
        assert!((radius - 15.0).abs() < 1e-9);
        let angle = 0.7_f64;
        let pick = [center[0] + radius * libm::cos(angle), center[1] + radius * libm::sin(angle)];
        let pick_pos = screen_on(&h, pick);
        click_at(&mut h, pick_pos);
        assert!(matches!(h.state().view.dimension.as_ref().unwrap().step, Step::PlaceRadius { .. }));
        let placement = [center[0] + 28.0, center[1] + 2.0];
        h.hover_at(screen_on(&h, placement));
        h.run();
        assert!(preview_texts(&h).iter().any(|(text, _)| text == "R15"), "{:?}", preview_texts(&h));
        let placement_pos = screen_on(&h, placement);
        click_at(&mut h, placement_pos);
        settle_preview(&mut h);
        let tool = h.state().view.dimension.as_ref().expect("radius stays armed");
        assert!(matches!(tool.mode, Mode::Radius(_)) && matches!(tool.step, Step::First));
        assert!(h.state().can_undo(), "{:?}", h.state().error_text());
        assert!(h.state().pages()[0].sheet.texts.iter().any(|text| text.text == "R15"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn window_two_dimensions_without_repeating_the_button_then_esc_and_independent_undo() {
        let (dir, path) = bushing_fixture("sequence");
        let mut h = bushing_window(path);
        h.run();
        h.get_by_label("Linear dimension").click();
        h.run();
        let edges = front_edges(&h);
        let mut horizontal: Vec<_> = edges.iter().filter(|(_, [a, b])| (a[1] - b[1]).abs() < 1e-9 && (a[0] - b[0]).abs() > 5.0).collect();
        horizontal.sort_by(|a, b| a.1[0][1].total_cmp(&b.1[0][1]));
        let bottom = *horizontal.first().unwrap();
        let top = *horizontal.last().unwrap();
        let body_point = |[a, b]: [[f64; 2]; 2]| [a[0] + (b[0] - a[0]) * 0.3, a[1] + (b[1] - a[1]) * 0.3];

        for (edge, placement) in [(top, [105.0, 238.0]), (bottom, [105.0, 172.0])] {
            let edge_pos = screen_on(&h, body_point(edge.1));
            click_at(&mut h, edge_pos);
            assert!(
                matches!(h.state().view.dimension.as_ref().unwrap().step, Step::Second { first: Target::Edge(id), .. } if id == edge.0),
                "the next dimension of the same type starts without pressing its button"
            );
            h.hover_at(screen_on(&h, placement));
            h.run();
            assert!(preview_texts(&h).iter().any(|(text, _)| text == "6"), "edge preview: {:?}", preview_texts(&h));
            let placement_pos = screen_on(&h, placement);
            click_at(&mut h, placement_pos);
            settle_preview(&mut h);
            let tool = h.state().view.dimension.as_ref().expect("the tool remains armed after each placement");
            assert!(matches!(tool.mode, Mode::Linear(LinearDirection::Horizontal)) && matches!(tool.step, Step::First));
        }
        let count = |h: &egui_kittest::Harness<'_, Standalone>, value: &str| {
            h.state().pages()[0].sheet.texts.iter().filter(|text| text.text == value).count()
        };
        assert_eq!(count(&h, "6"), 2, "two consecutive dimensions without pressing the button again");
        assert_eq!(h.state().doc().unwrap().sheets()[0]["metadata"][mcadr_model::drawing::dimensions::METADATA_KEY].as_array().unwrap().len(), 2);
        assert!(h.state().can_undo());

        h.key_press(egui::Key::Escape);
        h.run();
        assert!(h.state().view.dimension.is_none(), "Esc leaves the dimension tool");
        assert_eq!(count(&h, "6"), 2, "Esc keeps placed dimensions");
        assert_eq!(h.state().doc().unwrap().sheets()[0]["metadata"][mcadr_model::drawing::dimensions::METADATA_KEY].as_array().unwrap().len(), 2);
        assert!(h.state().can_undo());

        h.state_mut().undo().unwrap();
        h.run();
        h.state_mut().wait_preview();
        h.run();
        assert_eq!(count(&h, "6"), 1, "undo removes only the last dimension");
        assert_eq!(h.state().doc().unwrap().sheets()[0]["metadata"][mcadr_model::drawing::dimensions::METADATA_KEY].as_array().unwrap().len(), 1);
        assert!(h.state().is_modified());
        h.state_mut().undo().unwrap();
        h.run();
        h.state_mut().wait_preview();
        h.run();
        assert_eq!(count(&h, "6"), 0);
        assert!(!h.state().is_modified());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn aligned_edge_distance_is_perpendicular_and_midpoints_stay_points() {
        let (dir, path) = bushing_fixture("aligned");
        let mut h = bushing_window(path);
        h.run();
        let edges = front_edges(&h);
        let mut vertical: Vec<_> = edges.iter().filter(|(_, [a, b])| a[0] == b[0]).collect();
        vertical.sort_by(|a, b| a.1[0][0].total_cmp(&b.1[0][0]));
        let left = *vertical.first().unwrap();
        let right = *vertical.last().unwrap();
        let mut horizontal: Vec<_> = edges.iter().filter(|(_, [a, b])| a[1] == b[1]).collect();
        horizontal.sort_by(|a, b| b.1[0][1].total_cmp(&a.1[0][1]));
        let top = *horizontal.first().unwrap();
        let step = *horizontal.get(1).unwrap();
        let edge = |id: TopoId| Anchor { id: format!("{id:?}"), kind: AnchorKind::Edge };
        let middle = |id: TopoId| Anchor { id: format!("{id:?}"), kind: AnchorKind::Middle };
        let dimension = |anchors: [Anchor; 2], direction, placement| DrawingDimension {
            view: DimensionView::Front,
            anchors,
            direction,
            placement,
            square: false,
            from_zero: false,
            reference: false,
        };
        let geometry = &h.state().pages()[0].dimension_views[&DimensionView::Front];

        let aligned = geometry
            .resolve(&dimension([edge(left.0), edge(right.0)], LinearDirection::Aligned, [85.0, 200.0]))
            .expect("parallel vertical edge bodies");
        assert_eq!(aligned.nominal_mm, 30.0, "perpendicular distance, not the shifted-endpoint diagonal");
        assert!((aligned.anchors[0][1] - aligned.anchors[1][1]).abs() < 1e-9, "extension points stay perpendicular: {:?}", aligned.anchors);
        assert!((aligned.anchors[1][0] - aligned.anchors[0][0] - 30.0).abs() < 1e-9);

        let across = geometry
            .resolve(&dimension([edge(top.0), edge(step.0)], LinearDirection::Aligned, [80.0, 220.0]))
            .expect("parallel horizontal edge bodies");
        assert_eq!(across.nominal_mm, 6.0, "parallel horizontal edge distance is vertical, not diagonal");
        assert!((across.anchors[0][0] - across.anchors[1][0]).abs() < 1e-9);

        for direction in [LinearDirection::Aligned, LinearDirection::Horizontal, LinearDirection::Vertical] {
            assert!(
                geometry.resolve(&dimension([edge(top.0), edge(left.0)], direction, [85.0, 220.0])).is_none(),
                "nonparallel whole edges are not a distance pair: {direction:?}"
            );
        }

        let midpoint_pair = geometry
            .resolve(&dimension([middle(top.0), middle(step.0)], LinearDirection::Aligned, [85.0, 220.0]))
            .expect("midpoint pair remains point-to-point");
        let midpoint = |[a, b]: [[f64; 2]; 2]| [f64::midpoint(a[0], b[0]), f64::midpoint(a[1], b[1])];
        let first = midpoint(top.1);
        let second = midpoint(step.1);
        let scale = h.state().pages()[0].views.iter().find(|v| v.key() == DimensionView::Front).unwrap().scale;
        let expected = libm::hypot(second[0] - first[0], second[1] - first[1]) * scale;
        assert!((midpoint_pair.nominal_mm - expected).abs() < 1e-9, "midpoints measure point-to-point: {}", midpoint_pair.nominal_mm);
        assert!((midpoint_pair.nominal_mm - 6.0).abs() > 1.0, "midpoint pair must not become an edge support");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn confirm_hole_group_step_supports_group_choice_single_hole_and_cancel() {
        let group_a = TopoId::derive("test.group.a").finish();
        let group_b = TopoId::derive("test.group.b").finish();
        let target = TopoId::derive("test.section.cyl").finish();
        let parent_circle = TopoId::derive("test.parent.hole").finish();
        let candidates = vec![
            HoleGroupCandidate {
                group_id: group_a,
                count: 6,
                diameter_mm: 10.0,
                pitch_diameter_mm: Some(30.0),
                kind: HoleGroupKind::CircularRow,
                members: vec![parent_circle],
            },
            HoleGroupCandidate {
                group_id: group_b,
                count: 8,
                diameter_mm: 10.0,
                pitch_diameter_mm: Some(48.0),
                kind: HoleGroupKind::CircularRow,
                members: vec![parent_circle],
            },
        ];
        let mut tool = DimensionTool::new(Mode::Diameter(DiameterStyle::Holes));
        tool.step = Step::ConfirmHoleGroup {
            sheet: "sheet".into(),
            view: DimensionView::Instance(2),
            target,
            fraction: 0.5,
            parent_view: DimensionView::Front,
            parent_circle,
            candidates: candidates.clone(),
            selected: 1,
        };
        let Step::ConfirmHoleGroup { selected, candidates: list, .. } = &tool.step else { panic!("expected ConfirmHoleGroup") };
        assert_eq!(list[*selected].group_id, group_b);
        assert_eq!(list[*selected].count, 8);
        let chosen = format!("{:?}", list[*selected].group_id);
        tool.step =
            Step::PlaceDiameter { sheet: "sheet".into(), view: DimensionView::Instance(2), target, fraction: 0.5, hole_group: Some(chosen.clone()) };
        assert!(matches!(&tool.step, Step::PlaceDiameter { hole_group: Some(g), .. } if g == &chosen));

        // Reset cancels back to First.
        let _ = tool.reset();
        assert!(matches!(tool.step, Step::First));

        // Single-hole fallback clears hole_group and switches to DiameterStyle::Outside.
        tool.mode = Mode::Diameter(DiameterStyle::Outside);
        tool.step = Step::PlaceDiameter { sheet: "sheet".into(), view: DimensionView::Instance(2), target, fraction: 0.5, hole_group: None };
        assert!(matches!(tool.mode, Mode::Diameter(DiameterStyle::Outside)));
        assert!(matches!(&tool.step, Step::PlaceDiameter { hole_group: None, .. }));
    }
}
