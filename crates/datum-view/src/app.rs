//! The viewer window: the model in 3D, its features and their state, and its parameters to
//! edit. Edits go through the same commands as the CLI and MCP (§6.1) and rebuild in a background
//! thread; the view keeps the last good model meanwhile. The 3D view is the renderer's own
//! picture, drawn again only when the camera, the model or the view's size changes.

mod forms;
mod native_windows;
mod stamp_placement;
mod stamp_preview;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::SystemTime;

use datum_math::{Sign, Vec2, orient2d};
use datum_model::Session;
use egui_wgpu::wgpu;
use serde_json::{Value as Json, json};

use crate::actions::{ACTIONS, Act, Action, Keys};
use crate::camera::Camera;
use crate::dims::{Axis, Entry, Field, Pick2, value_of};
use crate::draw::Tool;
use crate::icons::Icon;
use crate::render::{BACKGROUND, Frame, Renderer};
use crate::scene::{BodyMesh, Geometry, MeshCache, Scene};
use crate::sketch::{Context, SketchEdit};
use crate::sketch::{Pick, SelectFrame};

use forms::{EdgeFinishForm, LoftForm, MetadataForm, RibForm};
use native_windows::NativeWindows;
use stamp_placement::StampPlacement;
use stamp_preview::StampPreview;

/// Opens the viewer window, on the model at `path` if given; models open from the window too.
pub fn run(path: Option<PathBuf>) -> Result<(), String> {
    crate::log::install();
    crate::log::write("opening the window");
    let mut options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        // The window as it was left, size and place on the monitor (eframe keeps them); the first
        // time 1280 × 800 restored, opening maximized (see `Viewer::shown`).
        viewport: egui::ViewportBuilder::default().with_title(title(None, path.as_deref())).with_inner_size([1280.0, 800.0]).with_drag_and_drop(true),
        ..Default::default()
    };
    if let egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        setup.instance_descriptor.backends = crate::render::backends();
    }
    eframe::run_native(
        "Datum",
        options,
        Box::new(move |cc| {
            let rs = cc.wgpu_render_state.as_ref().ok_or("the window has no wgpu renderer")?;
            let info = rs.adapter.get_info();
            let adapter = format!("{} ({:?})", info.name, info.backend);
            crate::log::write(&format!("window on {adapter}"));
            crate::fonts::register(&cc.egui_ctx);
            let maximized = cc.storage.and_then(|s| s.get_string(MAXIMIZED)).is_none_or(|m| m == "true");
            let kept = |key| cc.storage.and_then(|s| s.get_string(key)).unwrap_or_default();
            let project = serde_json::from_str::<Option<PathBuf>>(&kept(PROJECT)).ok().flatten().filter(|p| is_project(p));
            let mut viewer = Viewer::new(path, project, cc.egui_ctx.clone(), adapter);
            viewer.maximized = maximized;
            viewer.native_windows = NativeWindows::load(cc.storage);
            viewer.recent = serde_json::from_str(&kept(RECENT)).unwrap_or_default();
            viewer.recent_projects = serde_json::from_str(&kept(RECENT_PROJECTS)).unwrap_or_default();
            if let Some(layout) = cc.storage.and_then(|s| s.get_string(LAYOUT)) {
                viewer.dock = crate::dock::from_text(&layout);
            }
            viewer.side_bar = crate::sidebar::SideBar::from_text(&kept(SIDE_BAR));
            viewer.touchpad = kept(TOUCHPAD) == "true";
            viewer.docs[viewer.active].camera.perspective = kept(PERSPECTIVE) == "true";
            // What the menu chose last wins over the settings file's.
            viewer.set_language(&kept(LANGUAGE));
            match crate::settings::theme(&kept(THEME)) {
                Some(pref) => viewer.set_theme(&cc.egui_ctx, pref),
                None => cc.egui_ctx.set_theme(viewer.theme),
            }
            if let Some(project) = &viewer.project {
                remember(&mut viewer.recent_projects, std::path::absolute(project).unwrap_or_else(|_| project.clone()));
            }
            Ok(Box::new(viewer))
        }),
    )
    .map_err(|e| e.to_string())
}

/// Whether the window was left maximized: kept apart from the window's size and place, which
/// Windows does not restore maximized.
const MAXIMIZED: &str = "datum_maximized";
/// Where the panes are (D161).
const LAYOUT: &str = "datum_layout";
/// The language the menu chose (D174).
const LANGUAGE: &str = "datum_language";
/// The theme the menu chose.
const THEME: &str = "datum_theme";
/// The side bar's side, set and sections (D162).
const SIDE_BAR: &str = "datum_side_bar";
/// Touchpad navigation on.
const TOUCHPAD: &str = "datum_touchpad";
const PERSPECTIVE: &str = "datum_perspective";

/// The models opened or saved last, the latest first: state beside the window's, not a setting.
const RECENT: &str = "datum_recent";
const RECENT_KEPT: usize = 10;

/// The project open, and the projects opened last, the latest first.
const PROJECT: &str = "datum_project";
const RECENT_PROJECTS: &str = "datum_recent_projects";

/// Whether `folder` is a Datum project.
fn is_project(folder: &std::path::Path) -> bool {
    folder.join(datum_model::workspace::PROJECT_FILE).is_file()
}

/// `path` as the latest of `recent`, once, the oldest dropped past [`RECENT_KEPT`].
fn remember(recent: &mut Vec<PathBuf>, path: PathBuf) {
    recent.retain(|p| *p != path);
    recent.insert(0, path);
    recent.truncate(RECENT_KEPT);
}

/// The window's title: the project open and the model's file.
fn title(project: Option<&std::path::Path>, path: Option<&std::path::Path>) -> String {
    let mut t = "Datum".to_string();
    if let Some(name) = project.and_then(std::path::Path::file_name) {
        t += &format!(" — [{}]", name.to_string_lossy());
    }
    if let Some(p) = path {
        t += &format!(" — {}", p.display());
    }
    t
}

#[derive(Debug)]
pub(crate) enum Request {
    Open {
        path: PathBuf,
        project: Option<PathBuf>,
    },
    /// Opens a starter model file as an unsaved copy (does not associate the document with `path`).
    OpenCopy {
        path: PathBuf,
        project: Option<PathBuf>,
    },
    /// Saves a copy of the current model to `path` without changing the open document's path.
    SaveCopy(PathBuf),
    /// No model any more: the session starts empty, the window shows none.
    Close,
    SetParameter(String, Json),
    /// Any other command of the session, with its parameters.
    Command(&'static str, Json),
    /// The sketch feature edited in the window, if any: its context comes with every model.
    Editing(Option<String>),
    /// The sketch is local to the named forming component.
    EditingForming {
        component: String,
        sketch: String,
    },
    /// The feature whose form is open on it, if any: what it stands on comes with every model.
    Using(Option<String>),
    /// Show the body that a feature takes in while its inputs are being picked.
    ShowInput(Option<String>),
    /// Return folded copy outlines while selecting grid instances.
    PatternInstances(Option<String>),
    /// A command shown as if made, not made (D185 item 4: the body is seen at once), with every
    /// model until `None`.
    Preview(Option<(&'static str, Json)>),
    /// Apply the Edge tool's current preview and clear it in the same rebuild.
    ApplyEdgeFinish(&'static str, Json),
    /// Finish a stamp placement and clear its trial in the same rebuild.
    ApplyStamp(Json),
    /// Remember the model as it is, to come back to by `Back` (a lesson's step shown, D230).
    Mark,
    Back,
}

/// The window's hand: a cursor at `at`, with the key it last pressed beside it.
fn paint_hand(ctx: &egui::Context, at: egui::Pos2, pressed: Option<&str>) {
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("datum_lesson_hand")));
    let visuals = ctx.global_style().visuals.clone();
    let colour = visuals.warn_fg_color;
    let point = |x: f32, y: f32| at + egui::vec2(x, y) * 1.4;
    let arrow = vec![point(0.0, 0.0), point(0.0, 16.0), point(4.0, 12.0), point(7.0, 19.0), point(10.0, 18.0), point(7.0, 11.0), point(12.0, 11.0)];
    painter.add(egui::Shape::convex_polygon(arrow, colour, egui::Stroke::new(1.0, visuals.extreme_bg_color)));
    if let Some(key) = pressed {
        let galley = painter.layout_no_wrap(key.to_string(), egui::FontId::proportional(18.0), visuals.extreme_bg_color);
        let spot = at + egui::vec2(24.0, 24.0);
        painter.rect_filled(egui::Rect::from_min_size(spot, galley.size()).expand(6.0), 4.0, colour);
        painter.galley(spot, galley, visuals.extreme_bg_color);
    }
}

/// Whether `folder` lies in the program's: a new version replaces that folder, and what is in it
/// is easily lost with it.
fn beside_program(folder: &std::path::Path) -> bool {
    let inside = |exe: PathBuf| exe.parent().is_some_and(|d| std::path::absolute(folder).is_ok_and(|f| f.starts_with(d)));
    std::env::current_exe().ok().is_some_and(inside)
}

/// A lesson under way: its place in `lessons` (or a draft from the editor), the step reached.
struct Playing {
    lesson: usize,
    draft: Option<crate::lessons::Lesson>,
    step: usize,
    /// The window's hand at work on the step.
    showing: Option<Showing>,
    /// The place the hand did not find, for the card to say.
    lost: Option<String>,
}

/// Active step recording session from the lesson editor.
struct LessonRecord {
    mark: Mark,
    before_win: Json,
    before_model: Option<Json>,
    recorder: crate::lessons::Recorder,
}

/// Active single-step test run (`back = Some`) or seek-to-step replay (`back = None`) from the lesson editor.
struct StepTest {
    step: crate::lessons::Step,
    hand: crate::lessons::Hand,
    back: Option<Mark>,
    seek_to: Option<usize>,
}

/// The hand at work; `back`: to take it all back at the end, as it was then.
struct Showing {
    hand: crate::lessons::Hand,
    back: Option<Mark>,
}

struct SketchMark {
    feature: String,
    selected: Vec<Pick>,
    draft: crate::draw::Draft,
    camera: crate::camera::SketchCamera,
}

/// The window before a step was shown.
struct Mark {
    model: bool,
    /// The sketch edited, as the engineer left it: the step may go on from what is selected.
    sketch: Option<SketchMark>,
    menu: Option<Menu>,
    picking: Option<Purpose>,
    table: Option<crate::table::Source>,
    next_rule: Option<String>,
    material: Option<(Option<String>, String)>,
}

/// What a plane or a face is picked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Purpose {
    Sketch,
    Look,
    /// A work plane offset from it.
    Plane,
    Axis,
    /// Ends of sheet metal a flange stands on (D205).
    Flange,
    /// The flat face of another body a flange reaches (D305).
    FlangeFace,
    /// A work plane a rolled sheet is trimmed by.
    Trim,
    /// The plane or plane face a part is mirrored across (D247).
    Mirror,
    /// The main pipe, then the branch pipe set on it.
    Branch,
}

/// What is under the cursor while picking.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Under {
    /// Origin plane `k` of [`crate::origin::origin_squares`].
    Origin(usize),
    /// Work plane `k` of [`Viewer::work_planes`].
    Work(usize),
    Face(crate::scene::Hit),
    /// Point `k` of the model's spots: a work plane through three of them (D204).
    Spot(usize),
    /// Line `k` of the model's sketch lines: a work plane through it, square to a plane.
    Line(usize),
}

/// A selection being kept in the library (D98): the element it makes, why the last change or
/// save failed, and which of its insertion points (0, 1) a click in the sketch picks now.
struct Keep {
    element: Json,
    preview: Option<StampPreview>,
    replacing: Option<PathBuf>,
    error: Option<String>,
    picking: Option<usize>,
    /// The parameter names as typed, by dimension: one not taken yet is kept here meanwhile.
    naming: BTreeMap<String, String>,
    /// The sockets (by place in `links`) left out: not asked when placing.
    unlinked: std::collections::BTreeSet<usize>,
    /// An element of the library being edited, not a selection of the sketch: its points cannot
    /// be picked. The file it is read from, if it is not a built-in one.
    of_library: bool,
    file: Option<PathBuf>,
}

impl Keep {
    fn new(element: Json) -> Self {
        Self {
            element,
            preview: None,
            replacing: None,
            error: None,
            picking: None,
            naming: BTreeMap::new(),
            unlinked: std::collections::BTreeSet::new(),
            of_library: false,
            file: None,
        }
    }

    /// Library element `entry` to edit.
    fn of(entry: &datum_model::library::Entry) -> Self {
        Self { of_library: true, file: entry.file.clone(), ..Self::new(entry.element.clone()) }
    }

    fn refresh_stamp_preview(&mut self) {
        if let Some(pose) = self.preview.as_ref().and_then(|preview| preview.pose().ok()) {
            self.element["thumbnail"] = pose;
        }
        let preview = datum_model::library::part_definition(&self.element).and_then(|part| part.forming_preview().map_err(|e| e.to_string()));
        match preview {
            Ok(value) => {
                self.preview = StampPreview::new(&value, &mut MeshCache::default());
                if let Some(preview) = &mut self.preview {
                    preview.restore(&self.element["thumbnail"]);
                }
                self.error = None;
            }
            Err(error) => {
                self.preview = None;
                self.error = Some(error);
            }
        }
    }

    /// Insertion point `k` (0: the first, 1: the second, if any) is point `p` of the piece, or
    /// (`None`, the second) there is no second.
    fn anchor(&mut self, k: usize, p: Option<String>) {
        let mut anchors = datum_model::library::anchors(&self.element);
        match p {
            Some(p) if k < anchors.len() => anchors[k] = p,
            Some(p) => anchors.push(p),
            None => anchors.truncate(1),
        }
        anchors.dedup();
        if anchors.len() < 2 {
            if let Some(o) = self.element.as_object_mut() {
                o.remove("fit");
            }
        } else if self.element.get("fit").is_none() {
            self.element["fit"] = json!("stretch");
        }
        self.element["anchors"] = json!(anchors);
    }
}

/// Cached display geometry of the selected feature.
#[derive(Default)]
struct FeatureOutline {
    name: String,
    lines: Vec<[datum_math::Vec3; 2]>,
    points: Vec<datum_math::Vec3>,
}

type CutRim = ([datum_math::Vec3; 2], datum_brep::TopoId);

/// What the background thread hands the window after each rebuild.
struct Model {
    feature_outline: Option<FeatureOutline>,
    face_elements: std::sync::OnceLock<BTreeMap<datum_brep::TopoId, usize>>,
    cut_rims: std::sync::OnceLock<BTreeMap<(usize, datum_brep::TopoId), Vec<CutRim>>>,
    /// `inspect` of the session: features with status, parameters with values.
    inspect: Json,
    scene: Scene,
    /// GPU vertices of the scene, made on the background thread too.
    geometry: Arc<Geometry>,
    /// The last command's error, if it was refused.
    error: Option<String>,
    /// What the commands of this rebuild changed beyond what they were asked: a body's shape.
    notes: Vec<String>,
    /// A model was opened in this rebuild: the view fits it.
    opened: bool,
    /// Closed: the window shows no model.
    closed: bool,
    /// The file this rebuild opened or saved, when its command succeeded: the tab stamps it.
    wrote: Option<PathBuf>,
    /// Library records were changed in this rebuild: the tables read them again.
    records: bool,
    stamp: Option<(Json, Option<StampPreview>)>,
    /// Milliseconds the rebuild and the scene (meshes, vertices) took.
    rebuild_ms: f64,
    scene_ms: f64,
    /// The feature each body of the scene is of, and the feature that began it: its part's key.
    bodies: Vec<String>,
    begun: Vec<String>,
    /// The bodies by feature — the scene's and what a preview takes in (D305) — for a form to
    /// look a face of one up.
    solids: Vec<(String, datum_graph::ValueRef)>,
    /// The flat blanks of what the level worked in makes, by feature, or why there is none (D164).
    flats: Vec<(String, Result<Arc<datum_ops::Flat>, String>)>,
    /// The flat blank of the sketch currently being edited, even if consumed by later features.
    sketch_flat: Option<Arc<datum_ops::Flat>>,
    /// The sketch being edited (left out of the scene: the window draws it) and its context.
    editing: Option<(String, Context)>,
    forming_edit: Option<(String, datum_model::FormingSketch)>,
    /// The params of the command previewed and its reply, or why it is refused; the scene shows
    /// its result.
    preview: Option<(Json, Result<Json, String>)>,
    edge_base: Arc<EdgeBase>,
    edge_applied: Option<bool>,
    /// The points a work plane may go through (D204): each as a plane's point names it (`of` a
    /// feature, a `vertex` or a `point`; nothing: the origin) and where it is.
    spots: Vec<(Json, datum_math::Vec3)>,
    /// The lines of the sketches shown a work plane may go through: its sketch and its name, ends.
    lines: Vec<PlaneLine>,
    /// Evaluated 3D outputs, including features consumed by later operations.
    feature_values: BTreeMap<String, datum_graph::ValueRef>,
    /// Names aligned with Scene::sketch_ranges.
    shown_sketches: Vec<String>,
    loft_profiles: Vec<LoftProfile>,
    /// The faces of the bodies shown a flange may stand on (D205).
    ends: Vec<(usize, datum_brep::TopoId, [datum_math::Vec3; 2])>,
    /// What the feature whose form is open stands on.
    uses: Option<crate::uses::Uses>,
    /// The contours of the bodies shown a click on a face takes for a flange, by the body's place.
    pattern_contours: Vec<datum_ops::PatternContour>,
    contours: Vec<(usize, datum_ops::FlangeLoop)>,
}

/// The committed bodies and their names share the same indices. A trial has its own picture.
#[derive(Default)]
struct EdgeBase {
    meshes: Vec<Arc<BodyMesh>>,
    bodies: Vec<String>,
    inspect: Json,
    next_name: String,
    edit: Option<(String, Arc<BodyMesh>)>,
    stamp_bodies: BTreeMap<usize, datum_graph::ValueRef>,
    stamp_sketches: Vec<(String, datum_graph::ValueRef)>,
}

impl EdgeBase {
    fn new(picture: &Picture, session: &Session, using: Option<&str>, meshes: &mut MeshCache) -> Self {
        let graph = session.graph();
        let edit = using.and_then(|name| {
            let node = &graph.nodes()[graph.find(name)? as usize];
            if !matches!(node.op, datum_graph::Op::EdgeFinish { .. }) {
                return None;
            }
            let input = *node.inputs.first()? as usize;
            let value = session.evaluation().results[input].as_ref().ok()?;
            let mesh = meshes.get(value.body()?, matches!(&**value, datum_graph::Value::Formed(_)));
            Some((name.to_string(), mesh))
        });
        Self {
            meshes: picture.scene.bodies.clone(),
            bodies: picture.bodies.clone(),
            inspect: picture.inspect.clone(),
            next_name: free_feature_name(&picture.inspect, "edge_finish"),
            edit,
            stamp_bodies: picture
                .bodies
                .iter()
                .enumerate()
                .filter_map(|(i, name)| {
                    datum_model::levels::stamp_sheet_source(graph, graph.find(name)?)?;
                    Some((i, picture.feature_values.get(name)?.clone()))
                })
                .collect(),
            stamp_sketches: picture
                .shown_sketches
                .iter()
                .filter_map(|name| Some((name.clone(), picture.feature_values.get(name)?.clone())))
                .collect(),
        }
    }
}

impl Model {
    fn edge_group(&self, name: &str) -> Option<(&str, impl Iterator<Item = datum_brep::TopoId> + '_)> {
        let group = self.inspect["features"].as_array()?.iter().find(|f| f["name"] == name && f["op"] == "feature_group")?;
        let body = group["inputs"][0].as_str()?;
        let ids = group["edges"].as_array()?.iter().filter_map(|id| datum_brep::TopoId::parse(id.as_str()?));
        Some((body, ids))
    }

    fn flange_path(&self, group: &str) -> Result<datum_ops::FlangePath, String> {
        let (body, ids) = self.edge_group(group).ok_or("the edge group is missing")?;
        let body = self.feature_values.get(body).and_then(|v| v.body()).ok_or("the group's sheet body is missing")?;
        datum_ops::flange_path(body, &ids.collect::<Vec<_>>()).map_err(|e| e.to_string())
    }

    fn flange_profile(&self, group: &str, path: &datum_ops::FlangePath, sketch: &str) -> Result<Vec<datum_math::Vec3>, String> {
        let (body, _) = self.edge_group(group).ok_or("the edge group is missing")?;
        let body = self.feature_values.get(body).and_then(|v| v.body()).ok_or("the group's sheet body is missing")?;
        let sketch = self.feature_values.get(sketch).and_then(|v| v.sketch()).ok_or("the profile sketch is missing")?;
        datum_ops::flange_profile(body, path, sketch).map_err(|e| e.to_string())
    }

    fn edge_segments(&self, name: &str, id: datum_brep::TopoId) -> Option<&[[datum_math::Vec3; 2]]> {
        let body = self.bodies.iter().position(|body| body == name)?;
        let mesh = self.scene.bodies.get(body)?;
        Some(&mesh.edges[mesh.edge_ranges.get(&id)?.clone()])
    }

    fn cylinder_axis(&self, body: &str, face: datum_brep::TopoId) -> Option<datum_ops::WorkAxis> {
        let body = self.feature_values.get(body)?.body()?;
        datum_ops::WorkAxis::from_face(body, &format!("{face:?}")).ok()
    }

    /// The operation that owns a visible face, including partitions that retain an input ID.
    fn face_element(&self, id: datum_brep::TopoId) -> Option<&str> {
        let features = self.inspect["features"].as_array()?;
        let owners = self.face_elements.get_or_init(|| {
            let evaluated: Vec<_> = features
                .iter()
                .enumerate()
                .filter_map(|(index, feature)| {
                    let body = self.feature_values.get(feature["name"].as_str()?)?.body()?;
                    let partitions = matches!(feature["op"].as_str(), Some("bend" | "pattern_cuts")) || is_sheet_wall_extrusion(feature);
                    let sources = if partitions
                        && !feature["inputs"][0]
                            .as_str()
                            .and_then(|input| self.feature_values.get(input))
                            .and_then(|value| value.body())
                            .is_some_and(|input| input.hash() == body.hash())
                    {
                        body.face_sources()
                    } else {
                        &[]
                    };
                    Some((index, body, sources))
                })
                .collect();
            let mut needed: std::collections::BTreeSet<_> = self.scene.bodies.iter().flat_map(|m| m.faces.iter().copied()).collect();
            needed.extend(evaluated.iter().flat_map(|(_, _, sources)| sources.iter().filter_map(|(_, source)| *source)));
            let mut owners = BTreeMap::new();
            for (index, body, sources) in evaluated {
                // Resolve all input owners before assigning any output faces, including reused IDs.
                let inherited: Vec<_> = sources
                    .iter()
                    .filter(|(face, _)| needed.contains(face))
                    .map(|(face, source)| (*face, source.and_then(|source| owners.get(&source).copied()).unwrap_or(index)))
                    .collect();
                owners.extend(inherited);
                for face in body.faces().iter().filter(|face| needed.contains(&face.id)) {
                    owners.entry(face.id).or_insert(index);
                }
            }
            owners
        });
        features[*owners.get(&id)?]["name"].as_str()
    }

    /// Edge picking on a flat face can reach the walls of its holes and added tabs.
    fn cut_rims(&self, hit: crate::scene::Hit) -> &[CutRim] {
        let rims = self.cut_rims.get_or_init(|| {
            let mut rims = BTreeMap::new();
            let sheet_ops: BTreeMap<_, _> = self.inspect["features"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|f| is_pattern_source(f) || f["op"] == "pattern_cuts")
                .filter_map(|f| Some((f["name"].as_str()?, f["mode"] == "join")))
                .collect();
            if sheet_ops.is_empty() {
                return rims;
            }
            let has_growth = sheet_ops.values().any(|&grows| grows);
            for (index, name) in self.bodies.iter().enumerate() {
                let Some(body) = self.feature_values.get(name).and_then(|v| v.body()) else { continue };
                let chord = body.chord();
                for face in body.faces().iter().filter(|f| (has_growth || f.loop_count > 1) && f.surface.plane().is_some()) {
                    let mut rim = Vec::new();
                    let first = if has_growth { face.first_loop } else { face.first_loop + 1 };
                    let edges = (first..face.first_loop + face.loop_count).flat_map(|l| body.loop_half_edges(l).map(move |h| (l, h)));
                    for (l, h) in edges {
                        let half = body.half_edges()[h as usize];
                        let opposite = body.half_edges()[half.twin as usize];
                        let wall = body.faces()[body.loops()[opposite.loop_ix as usize].face as usize].id;
                        if self.face_element(wall).and_then(|name| sheet_ops.get(name)).is_some_and(|&grows| grows || l != face.first_loop) {
                            let points = datum_brep::edge_points(body, half.edge, chord);
                            rim.extend(points.windows(2).map(|pair| ([pair[0], pair[1]], wall)));
                        }
                    }
                    if !rim.is_empty() {
                        rims.insert((index, face.id), rim);
                    }
                }
            }
            rims
        });
        rims.get(&(hit.body, hit.face)).map_or(&[], Vec::as_slice)
    }

    fn update_feature_outline(&mut self, selected: Option<&str>) {
        if self.feature_outline.as_ref().map(|outline| outline.name.as_str()) == selected {
            return;
        }
        self.feature_outline = selected.map(|name| {
            let mut outline = FeatureOutline { name: name.into(), ..FeatureOutline::default() };
            if let Some(value) = self.feature_values.get(name) {
                if let Some(sketch) = value.sketch() {
                    crate::scene::sketch_lines(sketch, &mut outline.lines);
                    let [o, x, y, _] = sketch.frame;
                    outline.points.extend(
                        sketch
                            .solved
                            .points
                            .iter()
                            .filter(|(n, _)| n.as_str() != datum_ops::ORIGIN)
                            .map(|(_, p)| sketch.developed.as_ref().map_or_else(|| o + x * p.x + y * p.y, |d| d.point(*p, d.radius))),
                    );
                } else if let Some(body) = value.body() {
                    outline.lines = match self.bodies.iter().position(|n| n == name) {
                        Some(ix) => self.scene.bodies[ix].edges.clone(),
                        None => crate::scene::body_outline(body, matches!(&**value, datum_graph::Value::Formed(_))),
                    };
                    if outline.lines.is_empty() {
                        outline.lines = crate::scene::bounds_edges(body.bounds());
                    }
                }
            }
            outline
        });
    }
}

/// What the view shows of a model: its scene, the GPU vertices, the feature of each body, the
/// sketch edited with its context, and `inspect`.
struct Picture {
    scene: Scene,
    geometry: Arc<Geometry>,
    bodies: Vec<String>,
    begun: Vec<String>,
    solids: Vec<(String, datum_graph::ValueRef)>,
    editing: Option<(String, Context)>,
    inspect: Json,
    spots: Vec<(Json, datum_math::Vec3)>,
    lines: Vec<PlaneLine>,
    /// Evaluated 3D outputs, including features consumed by later operations.
    feature_values: BTreeMap<String, datum_graph::ValueRef>,
    /// Names aligned with Scene::sketch_ranges.
    shown_sketches: Vec<String>,
    loft_profiles: Vec<LoftProfile>,
    ends: Vec<(usize, datum_brep::TopoId, [datum_math::Vec3; 2])>,
    uses: Option<crate::uses::Uses>,
    contours: Vec<(usize, datum_ops::FlangeLoop)>,
}

/// A placed sketch's drawable profile, named for a loft's input.
struct LoftProfile {
    name: String,
    value: datum_graph::ValueRef,
    edges: std::cell::OnceCell<Vec<[datum_math::Vec3; 2]>>,
}

impl LoftProfile {
    fn new(name: &str, value: &datum_graph::ValueRef) -> Option<Self> {
        value.sketch()?.developed.is_none().then(|| Self { name: name.to_string(), value: value.clone(), edges: Default::default() })
    }

    fn screen(&self, project: &impl Fn(datum_math::Vec3) -> Option<egui::Pos2>) -> impl Iterator<Item = [egui::Pos2; 2]> {
        self.edges
            .get_or_init(|| {
                let Some(sketch) = self.value.sketch() else { return Vec::new() };
                let names = sketch
                    .lines
                    .iter()
                    .filter(|(_, c)| !c.construction)
                    .map(|(n, _)| n)
                    .chain(sketch.arcs.iter().filter(|(_, c)| !c.construction).map(|(n, _)| n))
                    .chain(sketch.circles.iter().filter(|(_, c)| !c.construction).map(|(n, _)| n))
                    .chain(sketch.ellipses.iter().filter(|(_, c)| !c.construction).map(|(n, _)| n));
                let mut edges = Vec::new();
                for points in names.filter_map(|n| SketchEdit::curve_points(sketch, n)) {
                    crate::scene::chords(sketch, points, &mut edges);
                }
                edges
            })
            .iter()
            .filter_map(|&[a, b]| Some([project(a)?, project(b)?]))
    }
}

/// A line of a sketch a work plane goes through: the sketch feature, the line's name, its ends.
#[derive(Clone, Debug, PartialEq)]
struct PlaneLine {
    sketch: String,
    line: String,
    ends: [datum_math::Vec3; 2],
}

impl PlaneLine {
    /// The form of a work plane through this line, square to its sketch: on the line to begin with.
    fn plane_draft(&self) -> (Json, String) {
        (json!({"inputs": [self.sketch], "line": {"input": 0, "line": self.line}}), "0".into())
    }
}

/// The ends of line `name` of sketch `sk`, if it lies flat.
fn line_ends(sk: &datum_ops::Placed, name: &str) -> Option<[datum_math::Vec3; 2]> {
    if sk.developed.is_some() {
        return None;
    }
    let line = sk.lines.get(name)?;
    let [o, x, y, _] = sk.frame;
    let at = |n: &str| sk.solved.points.get(n).map(|p| o + x * p.x + y * p.y);
    Some([at(&line.from)?, at(&line.to)?])
}
/// The session lives on its own thread; requests come in, models go out. Requests that pile up
/// while a rebuild runs are folded: only the latest value of each parameter is applied.
/// Runs a command of the engineer's, journaled for the agent to read (D110).
fn journaled(session: &mut Session, command: &str, params: &Json) -> Result<Json, String> {
    let r = session.execute(command, params);
    crate::log::action(command, params, r.as_ref().err().map(String::as_str));
    r
}

fn confirm_library_part(ctx: &egui::Context, id: &str, i18n: &crate::i18n::I18n, prompt: &str, action: &str, path: &Path) -> Option<bool> {
    let mut result = None;
    let dialog = egui::Modal::new(egui::Id::new(id)).show(ctx, |ui| {
        ui.label(prompt);
        ui.weak(path.display().to_string());
        ui.horizontal(|ui| {
            if ui.button(action).clicked() {
                result = Some(true);
            }
            if ui.button(i18n.t("cancel", "Cancel")).clicked() {
                result = Some(false);
            }
        });
    });
    result.or_else(|| dialog.should_close().then_some(false))
}

fn worker(requests: Receiver<Request>, models: Sender<Model>, ctx: egui::Context) {
    let mut session = Session::default();
    let mut meshes = MeshCache::default();
    let mut editing: Option<String> = None;
    let mut forming_edit: Option<(String, String)> = None;
    let mut using: Option<String> = None;
    let mut show_input: Option<String> = None;
    let mut picking_instances: Option<String> = None;
    let mut previewing: Option<(&'static str, Json)> = None;
    let mut edge_base = None;
    let mut mark = None;
    while let Ok(first) = requests.recv() {
        let mut pending = vec![first];
        pending.extend(requests.try_iter());
        let start = std::time::Instant::now();
        let mut latest: BTreeMap<String, Json> = BTreeMap::new();
        let (mut error, mut opened, mut closed) = (None, false, false);
        let mut wrote: Option<PathBuf> = None;
        let mut records = false;
        let mut stamp = None;
        let mut edge_applied = None;
        let mut notes = Vec::new();
        // A body whose shape an edit changed (pieces, through holes): worth a word.
        let mut note = |reply: &Json| {
            for c in reply["shape_changed"].as_array().into_iter().flatten() {
                let says = |s: &Json| format!("{} piece(s), {} through hole(s)", s["pieces"], s["through_holes"]);
                notes.push(format!(
                    "{} changed shape: was {}, now {}",
                    c["feature"].as_str().unwrap_or_default(),
                    says(&c["before"]),
                    says(&c["after"])
                ));
            }
        };
        for r in pending {
            if !matches!(r, Request::Preview(_) | Request::Mark) {
                edge_base = None;
            }
            match r {
                Request::Open { path, project } => {
                    latest.clear();
                    previewing = None;
                    (opened, closed) = (true, false);
                    match journaled(&mut session, "open", &json!({"path": path.display().to_string(), "project": project})) {
                        Ok(_) => wrote = Some(path),
                        Err(e) => error = Some(e),
                    }
                }
                Request::OpenCopy { path, project } => {
                    latest.clear();
                    previewing = None;
                    (opened, closed) = (true, false);
                    if let Err(e) = journaled(&mut session, "open", &json!({"path": path.display().to_string(), "project": project})) {
                        error = Some(e);
                    }
                }
                Request::SaveCopy(path) => {
                    if let Some(parent) = path.parent()
                        && let Err(e) = std::fs::create_dir_all(parent)
                    {
                        error = Some(format!("{}: {e}", parent.display()));
                    } else if let Err(e) = journaled(&mut session, "save", &json!({"path": path.display().to_string()})) {
                        error = Some(e);
                    }
                }
                Request::SetParameter(name, value) => {
                    latest.insert(name, value);
                }
                Request::Close => {
                    latest.clear();
                    previewing = None;
                    session = Session::default();
                    (opened, closed) = (false, true);
                }
                Request::Command("create_stamp", params) => {
                    let result = params["section"]
                        .as_str()
                        .zip(params["boundary"].as_str())
                        .ok_or_else(|| "Select the section and boundary sketches".to_string())
                        .and_then(|(section, boundary)| session.create_stamp(section, boundary))
                        .and_then(|(part, value)| {
                            let part = serde_json::to_value(part).map_err(|e| e.to_string())?;
                            Ok((part, StampPreview::new(&value, &mut meshes)))
                        });
                    crate::log::action("create_stamp", &params, result.as_ref().err().map(String::as_str));
                    match result {
                        Ok(result) => stamp = Some(result),
                        Err(why) => error = Some(why),
                    }
                }
                Request::Command(command, params) => match journaled(&mut session, command, &params) {
                    Ok(reply) => {
                        note(&reply);
                        if command == "save" {
                            wrote = params["path"].as_str().map(PathBuf::from);
                        }
                        records |= matches!(command, "put_library" | "remove_library");
                    }
                    Err(e) => {
                        crate::log::write(&format!("{command} refused: {e}"));
                        error = Some(e);
                    }
                },
                Request::Editing(name) => {
                    editing = name;
                    forming_edit = None;
                }
                Request::EditingForming { component, sketch } => {
                    editing = None;
                    forming_edit = Some((component, sketch));
                }
                Request::Using(name) => using = name,
                Request::ShowInput(name) => show_input = name,
                Request::PatternInstances(name) => picking_instances = name,
                Request::Preview(p) => previewing = p,
                Request::ApplyStamp(params) => {
                    previewing = None;
                    match journaled(&mut session, "insert_stamp", &params) {
                        Ok(reply) => note(&reply),
                        Err(why) => error = Some(why),
                    }
                }
                Request::ApplyEdgeFinish(command, params) => {
                    let current = previewing.take().is_some_and(|(c, p)| c == command && p == params);
                    let result = if current {
                        session
                            .trial(command, &params, |_, reply| previewed(reply.clone(), &params["name"]))
                            .and_then(|trial| trial)
                            .and_then(|_| journaled(&mut session, command, &params))
                    } else {
                        Err("The edge finish preview has changed".into())
                    };
                    edge_applied = Some(result.is_ok());
                    match result {
                        Ok(reply) => note(&reply),
                        Err(why) => error = Some(why),
                    }
                }
                Request::Mark => mark = Some(session.checkpoint()),
                Request::Back => {
                    if let Some(c) = mark.take() {
                        session.restore(c);
                    }
                }
            }
        }
        for (name, value) in latest {
            match journaled(&mut session, "set_parameter", &json!({"name": name, "value": value})) {
                Ok(reply) => note(&reply),
                Err(e) => error = Some(e),
            }
        }
        let rebuild_ms = start.elapsed().as_secs_f64() * 1e3;
        let start = std::time::Instant::now();
        let flats = session.flats();
        let picture = |session: &Session, meshes: &mut MeshCache| {
            picture_at_input(session, editing.as_deref(), using.as_deref(), show_input.as_deref(), meshes)
        };
        let mut committed = None;
        let base = edge_base.get_or_insert_with(|| {
            let p = picture(&session, &mut meshes);
            let base = Arc::new(EdgeBase::new(&p, &session, using.as_deref(), &mut meshes));
            committed = Some(p);
            base
        });
        let committed = |session: &Session, meshes: &mut MeshCache| committed.unwrap_or_else(|| picture(session, meshes));
        let edge_preview = previewing.as_ref().is_some_and(|(command, params)| {
            (*command == "add" && params["op"] == "edge_finish")
                || (*command == "edit" && base.edit.as_ref().is_some_and(|(name, _)| params["name"] == *name))
        });
        let stamp_preview = previewing.as_ref().is_some_and(|(command, _)| *command == "insert_stamp");
        let cut_pattern_preview = previewing.as_ref().is_some_and(|(command, params)| {
            *command == "pattern_cuts"
                || (*command == "edit"
                    && base.inspect["features"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|feature| feature["name"] == params["name"] && feature["op"] == "pattern_cuts"))
        });
        let instance_contours = |session: &Session| {
            picking_instances.as_deref().and_then(|name| session.evaluation().sheet_pattern_contours(session.graph(), name)).unwrap_or_default()
        };
        let (mut picture, preview, pattern_contours) = match &previewing {
            None => (committed(&session, &mut meshes), None, instance_contours(&session)),
            Some((command, params)) => {
                match session.trial(command, params, |s, reply| (picture(s, &mut meshes), reply.clone(), instance_contours(s))) {
                    Ok((p, reply, contours)) => {
                        let reply = previewed(reply, &params["name"]);
                        let path_flange = params["path"] == true && params["op"] == "flange";
                        let keep_body = edge_preview || stamp_preview || cut_pattern_preview || path_flange || *command == "mirror_cuts";
                        let (p, contours) =
                            if keep_body && reply.is_err() { (committed(&session, &mut meshes), instance_contours(&session)) } else { (p, contours) };
                        (p, Some((params.clone(), reply)), contours)
                    }
                    Err(e) => (committed(&session, &mut meshes), Some((params.clone(), Err(e))), instance_contours(&session)),
                }
            }
        };
        // What a preview takes in is shown as its result, not itself: a flange form looks a face
        // of one of them up by its body (D305), so they come too.
        if let Some((params, _)) = &preview {
            preview_bodies(&session, &params["inputs"], &mut picture);
        }
        let scene_ms = start.elapsed().as_secs_f64() * 1e3;
        let Picture {
            scene,
            geometry,
            bodies,
            begun,
            solids,
            editing: context,
            inspect,
            spots,
            lines,
            loft_profiles,
            ends,
            uses,
            contours,
            feature_values,
            shown_sketches,
        } = picture;
        let forming_edit =
            forming_edit.as_ref().and_then(|(component, sketch)| Some((component.clone(), session.forming_sketch(component, sketch)?)));
        let sketch_flat = editing.as_ref().and_then(|name| {
            let feature = inspect["features"].as_array()?.iter().find(|f| f["name"].as_str() == Some(name.as_str()))?;
            if feature["flat"].is_null() {
                return None;
            }
            let input = feature["inputs"][0].as_str()?;
            session.flat_of(input).ok()
        });
        if models
            .send(Model {
                inspect: if edge_preview || stamp_preview { base.inspect.clone() } else { inspect },
                scene,
                geometry,
                error,
                notes,
                opened,
                closed,
                wrote,
                records,
                stamp,
                rebuild_ms,
                scene_ms,
                bodies,
                begun,
                solids,
                flats,
                sketch_flat,
                editing: context,
                forming_edit,
                preview,
                edge_base: base.clone(),
                edge_applied,
                spots,
                lines,
                loft_profiles,
                feature_values,
                shown_sketches,
                feature_outline: None,
                face_elements: Default::default(),
                cut_rims: Default::default(),
                ends,
                uses,
                contours,
                pattern_contours,
            })
            .is_err()
        {
            return;
        }
        ctx.request_repaint();
    }
}

/// A command's reply as a preview: made, but its feature `name` failing when the model is
/// evaluated (the command itself succeeds), it is refused with that feature's error.
/// A warning of the model (D198) in the window's language, by its code; one the window does not
/// know, as the model says it.
fn warning_text(i18n: &crate::i18n::I18n, w: &Json) -> String {
    let (n, clearance) = (w["profiles"].to_string(), w["clearance"].as_f64().unwrap_or_default().to_string());
    match w["code"].as_str() {
        Some("sheet.cut.near_bend") => i18n.f(
            "warn-near-bend",
            "{ $n } cut(s) closer to a bend line than 2t + R = { $clearance } mm (nearest { $distance } mm): a hole there distorts on bending",
            &[("n", &n), ("clearance", &clearance), ("distance", &format!("{:.2}", w["distance"].as_f64().unwrap_or_default()))],
        ),
        Some("sheet.cut.across_bend") => i18n.f("warn-across-bend", "{ $n } cut(s) across a bend: a hole there distorts on bending", &[("n", &n)]),
        _ => w["message"].as_str().unwrap_or_default().to_string(),
    }
}

/// How the view moves this frame: a pan in pixels, a zoom factor (under 1 nearer), and whether
/// Space holds the left button to moving the view (then it neither orbits, draws nor selects).
struct Nav {
    pan: egui::Vec2,
    zoom: f64,
    space: bool,
}

/// A right or middle drag pans, so does a left one with Space held; a pinch zooms (Ctrl+wheel
/// too, as egui gives it). The wheel zooms, or with `touchpad` two fingers pan: the two cannot be
/// told apart, Windows sends both as a wheel.
fn navigation(ui: &egui::Ui, r: &egui::Response, touchpad: bool) -> Nav {
    use egui::PointerButton::{Middle, Primary, Secondary};
    let space = !ui.ctx().text_edit_focused() && ui.input(|i| i.key_down(egui::Key::Space));
    let dragged = r.dragged_by(Secondary) || r.dragged_by(Middle) || (space && r.dragged_by(Primary));
    let mut pan = if dragged { r.drag_delta() } else { egui::Vec2::ZERO };
    let (scroll, pinch) = if r.hovered() { ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta())) } else { (egui::Vec2::ZERO, 1.0) };
    let mut zoom = 1.0 / f64::from(pinch);
    if touchpad {
        pan += scroll;
    } else {
        zoom *= libm::exp(-f64::from(scroll.y) * 0.002);
    }
    Nav { pan, zoom, space }
}

/// A work plane's fields through three of the model's spots (D204): the features they are of as
/// its inputs, each point by the input it is of.
fn through_points(spots: &[(Json, datum_math::Vec3)]) -> Json {
    let mut inputs: Vec<Json> = Vec::new();
    let points: Vec<Json> = spots
        .iter()
        .map(|(s, _)| {
            let mut p = s.clone();
            if let Some(of) = p.as_object_mut().and_then(|o| o.remove("of")) {
                let k = inputs.iter().position(|i| *i == of).unwrap_or_else(|| {
                    inputs.push(of);
                    inputs.len() - 1
                });
                p["input"] = json!(k);
            }
            p
        })
        .collect();
    let mut fields = json!({"points": points});
    if !inputs.is_empty() {
        fields["inputs"] = json!(inputs);
    }
    fields
}

fn previewed(reply: Json, name: &Json) -> Result<Json, String> {
    match reply["failed"].as_array().into_iter().flatten().find(|f| f["feature"] == *name) {
        Some(f) => Err(f["error"].as_str().unwrap_or_default().to_string()),
        None => Ok(reply),
    }
}

fn free_feature_name(inspect: &Json, prefix: &str) -> String {
    let features = inspect["features"].as_array().map_or(&[][..], Vec::as_slice);
    (1..).map(|k| format!("{prefix}{k}")).find(|n| !features.iter().any(|f| f["name"].as_str() == Some(n.as_str()))).unwrap_or_default()
}

/// The picture of the model `session` holds, sketch `editing` drawn by the window.
#[cfg(test)]
fn picture(session: &Session, editing: Option<&str>, using: Option<&str>, meshes: &mut MeshCache) -> Picture {
    picture_at_input(session, editing, using, None, meshes)
}

fn picture_at_input(session: &Session, editing: Option<&str>, using: Option<&str>, show_input: Option<&str>, meshes: &mut MeshCache) -> Picture {
    let (graph, evaluation) = (session.graph(), session.evaluation());
    // In a variant, its part alone, the other parts as the product has them faded around it;
    // in the base, the product whole: every part in its chosen variant (D160, D169). The
    // graph's own bodies of the parts shown otherwise (another variant, around, or hidden) are
    // left out, the rest of it (a part as the base has it, sketches, a body no part) shown as it
    // is: its faces are the ones a sketch is put on.
    let mine = session.active().and_then(|a| session.part_of(a));
    let product = session.product();
    let own = |part: &str, level: &Option<String>| mine.is_none() && level.is_none() && session.visible(part);
    let hidden_copy = |name: &str| !session.visible(name) && graph.find(name).is_some_and(|i| graph.nodes()[i as usize].op.is_turned_copy());
    let skip: Vec<String> = datum_model::levels::bodies(graph)
        .into_iter()
        .filter(|(begun, _)| {
            hidden_copy(begun)
                || match &mine {
                    Some(p) => begun != p && product.iter().any(|(q, _, _)| q == begun),
                    None => product.iter().any(|(q, level, _)| q == begun && !own(q, level)),
                }
        })
        .map(|(_, last)| last)
        .collect();
    let name = |i: datum_graph::NodeIx| graph.nodes()[i as usize].name.as_str();
    let mut displayed = shown(graph, evaluation, editing);
    if let Some(edited) = show_input.and_then(|name| graph.find(name)) {
        displayed = showing_input(displayed, graph, edited);
    }
    let shown: Vec<(&str, &datum_graph::Value)> = displayed
        .into_iter()
        .filter(|&(_, f)| !skip.iter().any(|s| s == name(f)))
        .filter_map(|(i, _)| Some((name(i), evaluation.results[i as usize].as_deref().ok()?)))
        .collect();
    let finals: Vec<&datum_graph::Value> = shown.iter().map(|(_, v)| *v).collect();
    let bodies: Vec<String> = shown.iter().filter(|(_, v)| v.body().is_some()).map(|(n, _)| n.to_string()).collect();
    // The bodies by feature, as a form looking a face up finds them (D305).
    let solids: Vec<(String, datum_graph::ValueRef)> =
        bodies.iter().filter_map(|n| Some((n.clone(), evaluation.results[graph.find(n)? as usize].as_ref().ok()?.clone()))).collect();
    let chains = datum_model::levels::bodies(graph);
    let begun = bodies.iter().map(|b| chains.iter().find(|(_, last)| last == b).map_or_else(|| b.clone(), |(first, _)| first.clone())).collect();
    let around: Vec<datum_graph::ValueRef> = product
        .into_iter()
        .filter(|(part, level, _)| Some(part) != mine.as_ref() && session.visible(part) && !own(part, level))
        .filter_map(|(_, _, bodies)| bodies.ok())
        .flatten()
        .map(|(_, v)| v)
        .collect();
    let context: Vec<(&datum_brep::Body, bool)> =
        around.iter().filter_map(|v| Some((v.body()?, matches!(&**v, datum_graph::Value::Formed(_))))).collect();
    let mut scene = Scene::new(&finals, meshes).with_context(&context, session.active().is_some(), meshes);
    scene.copies = bodies
        .iter()
        .enumerate()
        .filter(|(_, n)| graph.find(n).is_some_and(|i| graph.nodes()[i as usize].op.is_turned_copy()))
        .map(|(k, _)| k)
        .collect();
    meshes.retain(&finals.iter().filter_map(|v| v.body()).chain(context.iter().map(|(b, _)| *b)).collect::<Vec<_>>());
    let context = editing.and_then(|name| {
        let node = graph.nodes().iter().position(|n| n.name == name)?;
        let named = |i: usize| Some((graph.nodes()[i].name.clone(), evaluation.results[i].as_ref().ok()?.clone()));
        let inputs = graph.nodes()[node].inputs.iter().filter_map(|&i| named(i as usize)).collect();
        // What it could project from (D214): the sketches before it, and the bodies as they stand
        // there (a body no later body before it used up: a mirror leaves it as it is), but a
        // turned copy hidden: what is out of the view offers nothing.
        let body = |i: usize| evaluation.results[i].as_ref().is_ok_and(|v| v.body().is_some());
        let users = graph.users();
        let sources = (0..node)
            .filter(|&i| match evaluation.results[i].as_ref() {
                Ok(v) if v.sketch().is_some() => true,
                Ok(v) if v.body().is_some() => {
                    !users[i].iter().any(|&k| (k as usize) < node && body(k as usize)) && !hidden_copy(&graph.nodes()[i].name)
                }
                _ => false,
            })
            .filter_map(named)
            .collect();
        Some((name.to_string(), Context { id: graph.nodes()[node].id, inputs, sources }))
    });
    let geometry = Arc::new(Geometry::new(&scene, scene.anchor()));
    let inspect = session.inspect();
    // What a work plane may go through: the origin, the corners of the bodies shown, the points of
    // the sketches shown.
    let mut spots = vec![(json!({}), datum_math::Vec3::ZERO)];
    let mut lines = Vec::new();
    for (name, v) in &shown {
        if let Some(sk) = v.sketch() {
            lines.extend(sk.lines.keys().filter_map(|l| Some(PlaneLine { sketch: name.to_string(), line: l.clone(), ends: line_ends(sk, l)? })));
        }
        if let Some(b) = v.body() {
            spots.extend(b.vertices().iter().map(|w| (json!({"of": name, "vertex": format!("{:?}", w.id)}), w.point)));
        }
    }
    let visible_features: std::collections::BTreeSet<_> = shown.iter().map(|(name, _)| *name).collect();
    for (node, result) in graph.nodes().iter().zip(&evaluation.results) {
        if !session.visible(&node.name) || !matches!(node.op, datum_graph::Op::Sketch { flat: None, .. }) {
            continue;
        }
        let Some(sketch) = result.as_ref().ok().and_then(|v| v.sketch()).filter(|sketch| sketch.developed.is_none()) else { continue };
        let [o, x, y, _] = sketch.frame;
        let axis_only = !visible_features.contains(node.name.as_str());
        spots.extend(sketch.solved.points.iter().filter(|(name, _)| name.as_str() != datum_ops::ORIGIN).map(|(name, p)| {
            let mut spot = json!({"of": node.name, "point": name});
            if axis_only {
                spot["axis_only"] = json!(true);
            }
            (spot, o + x * p.x + y * p.y)
        }));
    }
    // The edges a flange may stand on, and of sheet metal their contours: the body's place among
    // the bodies shown.
    let bodies_shown = shown.iter().filter(|(_, v)| v.body().is_some()).enumerate();
    let is_sheet = |n: &str| graph.find(n).is_some_and(|i| crate::uses::sheet_metal(graph, i as usize));
    let mut contours = Vec::new();
    let mut ends = Vec::new();
    for (k, (name, v)) in bodies_shown {
        let loops = match *v {
            datum_ops::Value::PathFlange(flange) => flange.flange_loops(),
            v => v.body().map_or_else(Vec::new, datum_ops::flange_loops),
        };
        let mut edges: Vec<_> = loops.iter().flat_map(|l| l.edges.iter().copied()).collect();
        edges.sort_by_key(|e| e.0);
        edges.dedup_by_key(|e| e.0);
        ends.extend(edges.into_iter().map(|(id, points)| (k, id, points)));
        if is_sheet(name) {
            contours.extend(loops.into_iter().map(|l| (k, l)));
        }
    }
    let loft_profiles = graph
        .nodes()
        .iter()
        .zip(&evaluation.results)
        .filter_map(|(node, result)| {
            if !session.visible(&node.name) || matches!(node.op, datum_graph::Op::Sketch { flat: Some(_), .. }) {
                return None;
            }
            LoftProfile::new(&node.name, result.as_ref().ok()?)
        })
        .collect();
    let uses = using.and_then(|name| crate::uses::uses(graph, evaluation, name, meshes));
    let shown_sketches = shown.iter().filter(|(_, v)| v.sketch().is_some()).map(|(name, _)| name.to_string()).collect();
    let feature_values = graph
        .nodes()
        .iter()
        .zip(&evaluation.results)
        .filter(|(node, _)| !matches!(node.op, datum_graph::Op::Sketch { flat: Some(_), .. }))
        .filter_map(|(node, result)| {
            let value = result.as_ref().ok()?;
            (value.body().is_some() || value.sketch().is_some() || matches!(value.as_ref(), datum_ops::Value::Axis(_)) && session.visible(&node.name))
                .then(|| (node.name.clone(), value.clone()))
        })
        .collect();
    Picture {
        scene,
        geometry,
        bodies,
        begun,
        solids,
        editing: context,
        inspect,
        spots,
        lines,
        loft_profiles,
        ends,
        uses,
        contours,
        feature_values,
        shown_sketches,
    }
}

/// The bodies a preview takes in, which it shows as its result: a form looking up a face of one of
/// them gets it as the picture hands it the rest (D305).
fn preview_bodies(session: &Session, inputs: &Json, picture: &mut Picture) {
    let (graph, evaluation) = (session.graph(), session.evaluation());
    for name in inputs.as_array().into_iter().flatten().filter_map(Json::as_str) {
        if picture.solids.iter().any(|(s, _)| s == name) {
            continue;
        }
        if let Some(i) = graph.find(name)
            && let Ok(v) = &evaluation.results[i as usize]
            && v.body().is_some()
        {
            picture.solids.push((name.to_string(), v.clone()));
        }
    }
}

/// The features the view shows: what the model ends in, but the sketch being edited (the window
/// draws it) in place of itself shows its input, the body it lies on.
fn shown(graph: &datum_graph::Graph, evaluation: &datum_graph::Evaluation, editing: Option<&str>) -> Vec<(datum_graph::NodeIx, datum_graph::NodeIx)> {
    let edited = editing.and_then(|n| graph.find(n));
    // A sketch on a blank lies in the blank's coordinates: it is drawn in the flat pattern pane,
    // never in 3D (D222).
    let on_blank = |i: datum_graph::NodeIx| matches!(graph.nodes()[i as usize].op, datum_graph::Op::Sketch { flat: Some(_), .. });
    // A failed feature: the last good state before it, as Inventor shows.
    let mut v: Vec<_> = evaluation.last_good(graph).into_iter().filter(|&(i, f)| Some(f) != edited && !on_blank(i)).collect();
    if let Some(e) = edited {
        v.extend(graph.nodes()[e as usize].inputs.iter().map(|&i| (i, i)));
        v.sort_unstable();
        v.dedup_by_key(|p| p.0);
    }
    v
}

fn showing_input(
    mut displayed: Vec<(datum_graph::NodeIx, datum_graph::NodeIx)>,
    graph: &datum_graph::Graph,
    edited: datum_graph::NodeIx,
) -> Vec<(datum_graph::NodeIx, datum_graph::NodeIx)> {
    let nodes = graph.nodes();
    let Some(&body) = nodes[edited as usize].inputs.first() else { return displayed };
    // Replace the edited branch by its incoming body. A whole-part mirror starts its own branch,
    // so its source body may already be visible.
    let depends_on_edit = |last| {
        std::iter::successors(Some(last), |&at| {
            let node = &nodes[at as usize];
            if matches!(node.op, datum_graph::Op::Mirror { .. }) {
                return None;
            }
            node.inputs.first().copied()
        })
        .any(|at| at == edited)
    };
    displayed.retain(|&(_, last)| !depends_on_edit(last));
    if !displayed.iter().any(|&(shown, _)| shown == body) {
        displayed.push((body, body));
        displayed.sort_unstable();
    }
    displayed
}

/// What a form says of the feature it changes, and how a click changes that (see `uses_note`).
fn uses_note(ui: &mut egui::Ui, note: Option<&(String, Option<String>)>) {
    let Some((text, hint)) = note else { return };
    ui.label(egui::RichText::new(text).color(egui::Color32::from_rgb(235, 110, 20)));
    if let Some(hint) = hint {
        ui.small(hint);
    }
    ui.separator();
}

fn keep_presets(ui: &mut egui::Ui, element: &Json, i18n: &crate::i18n::I18n) -> bool {
    if !element["parameters"].as_array().is_some_and(|parameters| !parameters.is_empty()) {
        return false;
    }
    ui.horizontal(|ui| {
        let count = element["presets"].as_object().map_or(0, |m| m.len()).to_string();
        ui.label(i18n.f("keep-presets-count", "Presets: { $n }", &[("n", &count)]));
        ui.button(i18n.t("keep-presets", "Presets…")).clicked()
    })
    .inner
}

fn stamp_dimensions(ui: &mut egui::Ui, keep: &mut Keep, i18n: &crate::i18n::I18n) {
    use datum_model::library::{dimensions, parametrize};

    let dims: Vec<_> = dimensions(&keep.element).into_iter().filter(|d| d.value.is_number()).collect();
    if dims.is_empty() {
        return;
    }
    let mut add = None;
    ui.collapsing(i18n.t("stamp-family-dimensions", "Dimensions available as parameters"), |ui| {
        egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
            egui::Grid::new("stamp_family_dimensions").show(ui, |ui| {
                for dim in dims {
                    ui.label(format!("{} = {}", dim.label, crate::dims::text_of(&dim.value)));
                    let name = keep.naming.entry(dim.label.clone()).or_default();
                    ui.add(egui::TextEdit::singleline(name).desired_width(90.0).hint_text(i18n.t("table-name", "Name")));
                    if ui.add_enabled(!name.trim().is_empty(), egui::Button::new(i18n.t("presets-add", "Add"))).clicked() {
                        add = Some((dim.label, name.trim().to_owned()));
                    }
                    ui.end_row();
                }
            });
        });
    });
    if let Some((label, name)) = add {
        match parametrize(&mut keep.element, &label, &name) {
            Ok(()) => {
                keep.naming.remove(&label);
                keep.refresh_stamp_preview();
            }
            Err(error) => keep.error = Some(error),
        }
    }
}

/// Identity of the loaded geometry (its `Arc`'s address), view-projection matrix, eye, and
/// picture width, height and whether smooth.
type Drawn = (usize, [f32; 16], [f32; 4], [u32; 3], Option<usize>);

struct ElementHighlight {
    geometry: Arc<Geometry>,
    elements: Vec<(String, bool)>,
    faces: Arc<crate::scene::Part>,
}

/// A feature's title being typed in its row.
struct Renaming {
    key: String,
    text: String,
    /// Not yet focused, its text not yet selected.
    fresh: bool,
}

/// The feature tree's rows: which is selected, which is renamed, and what a frame asked.
#[derive(Default)]
struct TreeRows {
    selected: Option<String>,
    additional: Vec<String>,
    renaming: Option<Renaming>,
    clicked: Option<String>,
    renamed: Option<(String, String)>,
    /// A feature its row's menu asked to remove.
    removed: Option<String>,
}

impl TreeRows {
    /// A feature's row label: its title, or its key without one (then the title's tooltip names
    /// the key), and `tail`; a text field while it is renamed. Enter takes the text, Esc or
    /// leaving the field drops it.
    fn label(&mut self, ui: &mut egui::Ui, i18n: &crate::i18n::I18n, f: &Json, mark: Icon, tail: &str) {
        let key = f["name"].as_str().unwrap_or_default();
        let title = f["title"].as_str();
        if let Some(r) = self.renaming.as_mut().filter(|r| r.key == key) {
            let id = ui.id().with(("rename", key));
            crate::icons::mark(ui, mark, ui.visuals().text_color());
            let mut edit = egui::TextEdit::singleline(&mut r.text).id(id).desired_width(140.0).show(ui);
            if std::mem::take(&mut r.fresh) {
                edit.response.request_focus();
                let all = egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(r.text.chars().count()));
                edit.state.cursor.set_char_range(Some(all));
                edit.state.store(ui.ctx(), id);
            } else {
                let enter = edit.response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if enter {
                    self.renamed = Some((r.key.clone(), r.text.clone()));
                }
                if enter || edit.response.lost_focus() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    self.renaming = None;
                }
            }
            ui.label(format!("·  {tail}"));
            return;
        }
        // Built, but with something to know (D198): the mark says so, the hint what.
        let warnings: Vec<String> = f["warnings"].as_array().into_iter().flatten().map(|w| warning_text(i18n, w)).collect();
        let mark = if mark == Icon::Done && !warnings.is_empty() { Icon::Warning } else { mark };
        let text = egui::RichText::new(format!("{}  ·  {tail}", title.unwrap_or(key)));
        let (text, colour) = match mark {
            Icon::Failed => (text.color(ui.visuals().error_fg_color), ui.visuals().error_fg_color),
            Icon::Warning => (text.color(ui.visuals().warn_fg_color), ui.visuals().warn_fg_color),
            _ => (text, ui.visuals().text_color()),
        };
        crate::icons::mark(ui, mark, colour);
        let mut r = ui.selectable_label(self.selected.as_deref() == Some(key) || self.additional.iter().any(|name| name == key), text);
        if !warnings.is_empty() {
            r = r.on_hover_text(warnings.join("\n"));
        }
        if title.is_some() {
            r = r.on_hover_text(i18n.f("feature-key", "Key: { $key } — commands and the agent use it", &[("key", key)]));
        }
        if r.clicked() {
            self.clicked = Some(key.to_string());
        }
        r.context_menu(|ui| {
            let remove = if f["op"] == "feature_group" { i18n.t("feature-group-remove", "Ungroup") } else { i18n.t("feature-remove", "Remove") };
            if ui.button(remove).clicked() {
                self.removed = Some(key.to_string());
                ui.close();
            }
        });
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SelectionMode {
    Elements,
    #[default]
    Bodies,
    Edges,
    Auxiliary,
}

#[derive(Clone, PartialEq, Eq)]
enum ModelSelection {
    Element(String),
    Body(String),
    Edge(String, datum_brep::TopoId),
    Origin(usize),
    Plane(String),
    Axis(String),
    CylinderFace(String, datum_brep::TopoId),
}

/// One open model: its session's channels, its picture, and everything the engineer does
/// with it.
struct Document {
    /// Identifies this tab's own windows (D134): UI only, never written to the model.
    id: u64,
    requests: Sender<Request>,
    models: Receiver<Model>,
    model: Option<Model>,
    busy: bool,
    camera: Camera,
    fitted: bool,
    /// The view turning to where the navigation cube or the home view asked.
    turn: Option<crate::cube::Turn>,
    /// GPU vertices of the current scene and the anchor they are relative to.
    geometry: Arc<Geometry>,
    /// Parameter definitions as typed, by name; a new one's name and definition.
    edits: BTreeMap<String, String>,
    new_parameter: crate::table::Pending,
    /// Work plane offsets as typed in their rows, by feature.
    offsets: BTreeMap<String, String>,
    /// The feature tree's selected row and the title being typed.
    tree: TreeRows,
    selection_mode: SelectionMode,
    model_selection: Vec<ModelSelection>,
    /// Why the window refused what was asked, before the model was asked.
    local_error: Option<String>,
    /// The table window, while it is open (D178): what it shows and its editor.
    table: Option<(crate::table::Source, crate::table::Editor)>,
    /// The file the model was opened from or saved to.
    path: Option<PathBuf>,
    /// The file's modification time and size when the tab last opened or saved it.
    file_state: Option<(SystemTime, u64)>,
    /// The sketch being edited, and one asked for that the model has not brought yet.
    sketch: Option<SketchEdit>,
    entering: Option<String>,
    /// The containing feature while entering or editing a stamp sketch.
    forming_owner: Option<String>,
    /// The menu a held right click opened on the sketch (D155), and the hold: since when and
    /// where; whether it opened the menu (then its release repeats nothing).
    menu: Option<Menu>,
    flat: crate::flat::FlatView,
    /// A variant being named: below which variant (none: the base), of which part, and the name
    /// typed.
    new_level: Option<(Option<String>, String, String)>,
    /// A set of the product being named (D169): the name typed.
    new_set: Option<String>,
    hold: Option<(f64, egui::Pos2, bool)>,
    /// Picking a face to sketch on, and the body and face under the cursor.
    /// A plane or a face to be clicked, and what for.
    picking: Option<Purpose>,
    /// What a click would take while picking: an origin plane, a work plane or a face.
    under: Option<Under>,
    /// A work plane being made: its base (the feature's fields) and the offset typed.
    plane_draft: Option<(Json, String)>,
    /// The points a work plane through three is picked by so far (D204), as the model's spots.
    plane_points: Vec<(Json, datum_math::Vec3)>,
    /// The edges of sheet metal picked for a flange (D205): an end's long edge, or a side edge of a
    /// flat sheet (D311); the body's feature and the edge.
    flange_edges: Vec<(String, datum_brep::TopoId)>,
    /// The feature the model was last told a form is open on.
    using: Option<String>,
    shown_input: Option<String>,
    /// The contour of the face under the cursor while edges are picked for a flange.
    contour: Vec<datum_brep::TopoId>,
    /// What a click with Shift or Ctrl would change, under the cursor.
    toggling: Option<crate::uses::Toggle>,
    /// A flange being asked for: its form.
    flange: Option<FlangeForm>,
    bend: Option<BendForm>,
    /// A revolution being asked for: its form.
    revolve: Option<RevolveForm>,
    /// A trim of rolled sheet metal being asked for: its form.
    trim: Option<TrimForm>,
    rib: Option<RibForm>,
    /// Something under the cursor for the Edge tool: an edge, or a flat cap with its corners.
    edge_hover: Option<forms::EdgeHover>,
    edge_finish: Option<EdgeFinishForm>,
    /// Properties being edited in the F12 window.
    metadata: Option<MetadataForm>,
    loft: Option<LoftForm>,
    /// Inputs fixed when the mirror starts picking a plane.
    mirror_target: Option<PartTarget>,
    /// A mirror of a part or its cuts being previewed.
    mirror: Option<MirrorForm>,
    cut_pattern: Option<CutPatternForm>,
    /// The main pipe of a branch being asked for: its body's feature, once clicked.
    branch_main: Option<String>,
    /// An extrusion being asked for: its form by the cursor (D185 item 4).
    extrusion: Option<Extrusion>,
    /// "Select a contour or a chain, then E": where it shows, and since when (until a click or a few seconds).
    contour_hint: Option<(egui::Pos2, std::time::Instant, Act)>,
    /// The part whose body was last clicked in 3D: what the toolbar's material and rule refer to.
    part: Option<String>,
    /// The rule for the next new part (E), while no part is active; and the material shown when the
    /// part has no rule, with the part it was chosen for. Window state, not saved.
    next_rule: Option<String>,
    material: Option<(Option<String>, String)>,
    /// The viewport's rectangle at the last frame: where the sketch's pixels are.
    viewport: egui::Rect,
    /// The rectangle of the pane showing the sketch edited (the 3D view's, or the flat pattern's
    /// for a sketch on the blank) at the last frame, and whether such a sketch was framed yet.
    sketch_rect: egui::Rect,
    blank_fitted: bool,
}

struct Viewer {
    /// The documents open in the window, and the index of the active one: one until tabs come.
    docs: Vec<Document>,
    active: usize,
    /// Multisampling of the view when the camera is still: smooth edges, at about twice the GPU
    /// time on a weak card.
    smooth: bool,
    /// Two fingers pan instead of zooming: a laptop without a mouse.
    touchpad: bool,
    /// Made on the first frame.
    renderer: Option<Renderer>,
    /// The picture as an egui texture, and the size it was registered with.
    texture: Option<(egui::TextureId, [u32; 2])>,
    /// What the picture shows: identity of the geometry, camera matrices, size and samples.
    /// The renderer holds that same Arc, so resetting the renderer must reset this too.
    drawn: Option<Drawn>,
    element_highlight: Option<ElementHighlight>,
    /// Smoothed time between frames, and of the window's own work in a frame, milliseconds.
    frame_ms: f64,
    ui_ms: f64,
    /// The GPU drawing the view and its API: a software one explains a slow frame.
    adapter: String,
    native_windows: NativeWindows,
    /// The library's materials and rules the tables show, read when one opens and after the
    /// commands it sent were run; the new material's and the new rule's cells as typed so far; and
    /// the material whose rules the rules table shows.
    materials: Vec<Json>,
    rules: Vec<Json>,
    tools: Vec<Json>,
    rule_material: Option<String>,
    new_material: crate::table::Pending,
    new_rule: crate::table::Pending,
    new_tool: crate::table::Pending,
    new_preset: crate::table::Pending,
    /// A newer release, once the background check finds one: its version and page.
    update: Receiver<(String, String)>,
    newer: Option<(String, String)>,
    /// The sketch elements of the library (built in, beside the program, the project's).
    library: Vec<crate::templates::Item>,
    stamps: Vec<datum_model::library::Entry>,
    stamp_thumbnails: BTreeMap<usize, Option<egui::TextureHandle>>,
    stamp_placement: Option<StampPlacement>,
    selected_part: Option<(PathBuf, egui::Id)>,
    removing_part: Option<PathBuf>,
    part_error: Option<String>,
    /// What the library palette is filtered by.
    library_filter: String,
    /// The selection being kept in the library.
    keeping: Option<Keep>,
    /// The activity bar and side bar: which side, what it shows, folded sections (D162).
    side_bar: crate::sidebar::SideBar,
    /// The sketch's modes the next sketch starts with: the last one's (D167).
    modes: crate::sketch::Modes,
    /// The panes and where they are (D161); what the flat pattern pane looks at.
    dock: egui_dock::DockState<crate::dock::Pane>,
    /// Closing the window: once the model is saved (`true`), or at once, its changes dropped.
    quitting: Option<bool>,
    /// The unsaved tabs dialog is showing: the close waited for the engineer's choice.
    quitting_dialog: bool,
    /// The folder of the model last opened or saved: where the next one is opened from.
    worked_in: Option<PathBuf>,
    recent: Vec<PathBuf>,
    /// The project open (its folder): where a new model is saved and the dialogs look while no
    /// model file says otherwise; it stays when a model of another project is opened (D142).
    project: Option<PathBuf>,
    recent_projects: Vec<PathBuf>,
    /// The title the window was last given.
    titled: String,
    /// The keys in force, the settings file they come from, and what in it could not be
    /// applied, shown until dismissed.
    keys: Keys,
    /// The language in force: a code, or `system`; `i18n` is what it says. Kept between runs only
    /// once the menu chose it (`language_chosen`): until then the settings file's word stands.
    language: String,
    language_chosen: bool,
    /// The panels' theme; kept between runs only once the menu chose it (`theme_chosen`), like the
    /// language.
    theme: egui::ThemePreference,
    theme_chosen: bool,
    i18n: crate::i18n::I18n,
    settings: Option<PathBuf>,
    settings_problems: Vec<String>,
    /// The table editor's zoom, from `settings.json`.
    table_zoom: f32,
    /// The fillet tool's presets (D283), from `settings.json`: the radiuses, and the chamfers'
    /// sizes (D284: a pair, the second waits for the geometry).
    fillet_presets: Vec<f64>,
    chamfer_presets: Vec<(f64, Option<f64>)>,
    /// The presets' editor (D284), open or none.
    fillet_presets_editor: Option<crate::presets::Editor>,
    /// The settings window (D376), open or none: the window's own, not a document's.
    settings_editor: Option<crate::table::Editor>,
    /// The row of the settings table whose key the window is waiting for (D376).
    settings_capture: Option<usize>,
    /// The settings window's tab (D377): the keys, or the interface; kept while the window is
    /// reopened in the session.
    settings_tab: crate::table::SettingsSection,
    /// Frames drawn so far, up to two: the window is maximized once it is shown (after the
    /// first), if it was left so. Asked of the window as it is made, Windows drops it when eframe
    /// shows the window.
    shown: u8,
    maximized: bool,
    /// The lessons in the folder, read at the start (D230).
    lessons: Vec<crate::lessons::Read>,
    /// Folder containing `lessons/` (beside the program by default).
    lessons_dir: Option<PathBuf>,
    /// The lesson being played.
    playing: Option<Playing>,
    /// Floating lesson editor window state.
    lesson_editor: crate::lesson_editor::LessonEditor,
    /// Active step recording session.
    lesson_record: Option<LessonRecord>,
    /// Interactive "Pick on screen" highlight mode for the lesson editor.
    lesson_pick_place: bool,
    /// Active single-step test run from the lesson editor.
    lesson_test: Option<StepTest>,
    /// The materials and the rules of the project itself, not of the program beside it.
    own_records: (Vec<Json>, Vec<Json>),
    /// This frame's places a lesson can point at, by action or place name.
    spots: BTreeMap<&'static str, egui::Rect>,
}

struct BendSelection {
    body: String,
    line: PlaneLine,
    left: Option<bool>,
    strips: Vec<[datum_math::Vec3; 2]>,
}

fn bend_selection(
    name: String,
    body: &datum_brep::Body,
    sketch: &datum_ops::Placed,
    line: PlaneLine,
    ray: Option<(datum_math::Vec3, datum_math::Vec3)>,
) -> Result<BendSelection, String> {
    let strips = datum_ops::bend_strips(body, sketch, &line.line).map_err(|e| e.to_string())?;
    let [o, x, y, z] = sketch.frame;
    let left = if strips.sides[0] == strips.sides[1] {
        ray.and_then(|(eye, dir)| {
            let normal = dir.dot(z);
            (normal != 0.0).then(|| {
                let p = eye + dir * ((o - eye).dot(z) / normal) - line.ends[0];
                z.dot((line.ends[1] - line.ends[0]).cross(p)) >= 0.0
            })
        })
    } else {
        None
    };
    Ok(BendSelection { body: name, line, left, strips: strips.strips.into_iter().map(|strip| strip.ends.map(|p| o + x * p.x + y * p.y)).collect() })
}

struct BendForm {
    name: String,
    selection: Result<BendSelection, String>,
    angle: String,
    flip: bool,
    editing: bool,
    sent: Option<Json>,
}

impl BendForm {
    fn command(&self) -> &'static str {
        if self.editing { "edit" } else { "add" }
    }

    fn params(&self) -> Option<Json> {
        let s = self.selection.as_ref().ok()?;
        let mut fields = json!({"name": self.name, "angle": self.angle, "flip": self.flip});
        if !self.editing {
            fields["op"] = json!("bend");
            fields["inputs"] = json!([s.body, s.line.sketch]);
            fields["line"] = json!(s.line.line);
            if let Some(left) = s.left {
                fields["left"] = json!(left);
            }
        }
        Some(fields)
    }
}

/// The form of a flange: its name, height and angle as typed, the side, whether corners where
/// flanges meet get round reliefs and how their walls close them (D229), the face of another body
/// it reaches (D305), the preview sent last.
struct FlangeForm {
    path: Option<(String, Result<datum_ops::FlangePath, String>)>,
    profile_sketch: String,
    picking_profile: bool,
    name: String,
    height: String,
    angle: String,
    flip: bool,
    round: bool,
    corner: &'static str,
    /// In a mitre with a wall of another angle (D238): the lower goes up to the top of the higher.
    level: bool,
    /// The bend flush with the edge (D229), not beyond it.
    flush: bool,
    /// The height along the flange, not square to the sheet.
    along: bool,
    /// How much of the edge it takes (D229): `edge`, `center` (width `a`), `offset` (offset `a`,
    /// width `b`, from the edge's end if `from_end`), `between` (offsets `a` and `b`).
    extent: &'static str,
    a: String,
    b: String,
    from_end: bool,
    /// The bend relief beside a flange narrower than its edge: `none`, `square`, `round`.
    bend: &'static str,
    /// The work plane each edge of the wall goes to (none: it stays where it is) and the gap short
    /// of it (D229), for each of [`WALL_EDGES`].
    to: [(String, String); 3],
    /// The body and the flat face of it the flange reaches (D305): the body's feature and the
    /// face's ID. None: the wall goes by its height and angle.
    face: Option<(String, String)>,
    /// The flange reaches that face (D305): the wall's angle and cross place come from it. Checked,
    /// the nearest face of another body is taken by itself; with none, nothing is previewed.
    reaches: bool,
    /// The gap from that face to the wall's outer surface, as typed (D305): absolute, zero touches.
    gap: String,
    /// The height is typed over at once, the first frame only.
    fresh: bool,
    sent: Option<Json>,
    /// Changing feature `name`, opened from the tree (D217): its edges stay.
    editing: bool,
    /// Its edges once changed in the picture (D234).
    edges: Option<Vec<String>>,
}

impl FlangeForm {
    /// What the form says of the flange: the fields an edit of it changes.
    fn fields(&self) -> Json {
        let (a, b) = (value_of(&self.a), value_of(&self.b));
        let extent = match self.extent {
            "center" => json!({"kind": "center", "width": a}),
            "offset" => json!({"kind": "offset", "offset": a, "width": b, "from_end": self.from_end}),
            "between" => json!({"kind": "between", "start": a, "end": b}),
            _ => json!({"kind": "edge"}),
        };
        let mut to = json!({});
        for (edge, (plane, gap)) in WALL_EDGES.into_iter().zip(&self.to) {
            // The face the wall reaches sets where its free edge goes (D305): `to.top` is refused.
            if !plane.is_empty() && !(self.reaches && edge == "top") {
                to[edge] = json!({"plane": plane, "gap": if gap.trim().is_empty() { json!(0.0) } else { value_of(gap) }});
            }
        }
        let mut j = json!({"name": self.name, "height": value_of(&self.height), "flip": self.flip,
            "relief": if self.round { "round" } else { "square" }, "corner": self.corner, "level_walls": self.level, "extent": extent, "bend_relief": self.bend,
            "bend_position": if self.flush { "flush" } else { "outside" }, "to": to});
        if self.reaches {
            // The face gives the angle and the cross place (D305): no `height_along`, a right angle.
            let (body, face) = self.face.as_ref().map_or(("", ""), |(b, x)| (b.as_str(), x.as_str()));
            j["height_along"] = json!(false);
            j["angle"] = json!(90.0);
            j["to_face"] = json!({"face": face, "from": body,
                "gap": if self.gap.trim().is_empty() { json!(0.0) } else { value_of(&self.gap) }});
        } else {
            j["height_along"] = json!(self.along);
            j["angle"] = json!(value_of(&self.angle));
            // Null clears it on an edit that goes back to the height and angle.
            if self.editing {
                j["to_face"] = Json::Null;
            }
        }
        j
    }

    /// The `flange` feature the form makes on edges `edges` of body `body`.
    fn params(&self, body: &str, edges: &[String]) -> Json {
        let mut j = self.fields();
        j["op"] = json!("flange");
        let mut inputs = vec![body];
        for (edge, (plane, _)) in WALL_EDGES.into_iter().zip(&self.to) {
            if !plane.is_empty() && !(self.reaches && edge == "top") && !inputs.contains(&plane.as_str()) {
                inputs.push(plane);
            }
        }
        // The body whose face the flange reaches is an input too, after the sheet (D305).
        if let Some((from, _)) = &self.face
            && !inputs.contains(&from.as_str())
        {
            inputs.push(from);
        }
        j["inputs"] = json!(inputs);
        j["edges"] = json!(edges);
        j
    }

    fn path_params(&self, body: &str, group: &str) -> Json {
        let mut j = json!({"name": self.name, "op": "flange", "path": true, "inputs": [body, group], "flip": self.flip});
        if self.profile_sketch.is_empty() {
            j["height"] = value_of(&self.height);
        } else {
            j["inputs"] = json!([body, group, self.profile_sketch]);
        }
        j
    }
}

/// The edges of a flange's wall that may go to a plane (D229), as the feature says them.
const WALL_EDGES: [&str; 3] = ["start", "end", "top"];

/// The form's label of edge `e` of a wall.
fn wall_edge_label<'a>(i18n: &'a crate::i18n::I18n, e: &str) -> &'a str {
    match e {
        "start" => i18n.t("flange-to-start", "Wall's start"),
        "end" => i18n.t("flange-to-end", "Wall's end"),
        _ => i18n.t("flange-to-top", "Wall's free edge"),
    }
}

/// The nearest flat face of another body a flange on the edge picked reaches (D305), as the form
/// says one: the sheet is the body of that edge, the others are the bodies of the picture in the
/// order it shows them, the sheet and the flange's own result left out.
fn nearest_face(edges: &[(String, datum_brep::TopoId)], model: Option<&Model>, flange: &str) -> Option<(String, String)> {
    let (sheet_name, edge) = edges.first()?;
    let m = model?;
    let body = |n: &str| m.solids.iter().find(|(s, _)| s == n).and_then(|(_, v)| v.body());
    let sheet = body(sheet_name)?;
    // The others in the order the scene shows them: the sheet is no body to reach a face of, and
    // neither is what the form previews.
    let others: Vec<(&str, &datum_brep::Body)> =
        m.bodies.iter().filter(|n| n.as_str() != sheet_name && n.as_str() != flange).filter_map(|n| Some((n.as_str(), body(n)?))).collect();
    let (name, face) = datum_ops::flange_face_near(sheet, *edge, &others)?;
    Some((name, format!("{face:?}")))
}

/// How much of its edge a flange takes (D229), as the feature says it.
const EXTENTS: [&str; 4] = ["edge", "center", "offset", "between"];

/// The form's label of width extent `e`.
fn extent_label<'a>(i18n: &'a crate::i18n::I18n, e: &str) -> &'a str {
    match e {
        "center" => i18n.t("flange-extent-center", "Centered"),
        "offset" => i18n.t("flange-extent-offset", "Offset"),
        "between" => i18n.t("flange-extent-between", "Between offsets"),
        _ => i18n.t("flange-extent-edge", "Whole edge"),
    }
}

/// How walls of flanges meeting at a corner close it (D229), as the feature says it.
const CORNERS: [&str; 4] = ["open", "miter", "overlap_1", "overlap_2"];

/// The form's label of corner joint `c`.
fn corner_label<'a>(i18n: &'a crate::i18n::I18n, c: &str) -> &'a str {
    match c {
        "miter" => i18n.t("flange-corner-miter", "Miter"),
        "overlap_1" => i18n.t("flange-corner-overlap-1", "Overlap 1"),
        "overlap_2" => i18n.t("flange-corner-overlap-2", "Overlap 2"),
        _ => i18n.t("flange-corner-open", "Open"),
    }
}

/// Whether the part of body `k` starts with a rolled shell (a pipe).
fn rolled_part(m: &Model, k: usize) -> bool {
    m.begun.get(k).is_some_and(|b| m.inspect["features"].as_array().into_iter().flatten().any(|f| f["name"] == b.as_str() && f["op"] == "rolled"))
}

/// The form of a trim: the sheet body, the work plane and the side as it is now, the preview sent last.
struct TrimForm {
    name: String,
    body: String,
    plane: String,
    flip: bool,
    /// Changing feature `name`, opened from the tree, not adding it.
    editing: bool,
    sent: Option<Json>,
}

impl TrimForm {
    /// The command and its fields as the model takes them: the feature added, or changed.
    fn params(&self) -> (&'static str, Json) {
        if self.editing {
            return ("edit", json!({"name": self.name, "flip": self.flip}));
        }
        let mut p = json!({"name": self.name, "op": "trim", "inputs": [self.body, self.plane]});
        if self.flip {
            p["flip"] = json!(true);
        }
        ("add", p)
    }
}

#[derive(Clone)]
struct PartTarget {
    body: String,
    sources: Vec<String>,
}

fn feature_targets(feature: &Json) -> PartTarget {
    let body = feature["inputs"][0].as_str().unwrap_or_default().to_string();
    let sources = feature["sources"].as_array().into_iter().flatten().filter_map(Json::as_str).map(str::to_string).collect();
    PartTarget { body, sources }
}

fn restore_edit_sources(document: &mut Document, sources: &[String]) -> Vec<ModelSelection> {
    std::mem::replace(&mut document.model_selection, sources.iter().cloned().map(ModelSelection::Element).collect())
}

/// The mirror's target, plane, and preview; a whole part can also be turned (D247).
struct MirrorForm {
    name: String,
    target: PartTarget,
    elements: bool,
    /// The fields selecting the plane: `auto`, `base`, `face` or `inputs` for its support.
    plane: Json,
    plane_label: String,
    turn: bool,
    axis: datum_ops::TurnAxis,
    /// Changing feature `name`, opened from the tree, not adding it.
    editing: bool,
    picking_sources: bool,
    prior_selection: Option<Vec<ModelSelection>>,
    sent: Option<Json>,
}

impl MirrorForm {
    /// The axis asked for, none if reflected.
    fn turn(&self) -> Option<datum_ops::TurnAxis> {
        self.turn.then_some(self.axis)
    }

    /// The command and its fields as the model takes them: the feature added, or changed.
    fn params(&self) -> (&'static str, Json) {
        if self.elements {
            let mut p = json!({"name": self.name, "body": self.target.body, "sources": self.target.sources});
            if self.editing {
                p["editing"] = json!(true);
            }
            for key in ["auto", "base", "face"] {
                if let Some(value) = self.plane.get(key) {
                    p[key] = value.clone();
                }
            }
            if let Some(support) = self.plane["inputs"].get(0) {
                p["support"] = support.clone();
            }
            return ("mirror_cuts", p);
        }
        let (command, mut p) = if self.editing {
            ("edit", json!({"name": self.name, "inputs": [self.target.body], "base": null, "face": null, "turn": null}))
        } else {
            ("add", json!({"name": self.name, "op": "mirror", "inputs": [self.target.body]}))
        };
        for (k, v) in self.plane.as_object().into_iter().flatten() {
            match (k.as_str(), v.as_array()) {
                ("inputs", Some(more)) => p["inputs"].as_array_mut().into_iter().for_each(|a| a.extend(more.iter().cloned())),
                _ => p[k] = v.clone(),
            }
        }
        if let Some(axis) = self.turn() {
            p["turn"] = json!(axis);
        }
        (command, p)
    }
}

fn is_sheet_wall_extrusion(f: &Json) -> bool {
    f["op"] == "extrude" && f["through"] == true && f["wall"] == true && f["blank_only"] != true
}

fn is_formed_stamp(f: &Json) -> bool {
    f["op"] == "component" && f["part"]["forming"].is_object()
}

fn is_mirror_cut(f: &Json) -> bool {
    f["op"] == "mirror_cuts" || is_formed_stamp(f) || (f["mode"] == "cut" && is_sheet_wall_extrusion(f))
}

fn is_mirror_source(f: &Json) -> bool {
    matches!(f["op"].as_str(), Some("flange" | "pattern_cuts")) || is_mirror_cut(f)
}

fn is_pattern_source(f: &Json) -> bool {
    is_mirror_cut(f) || (f["mode"] == "join" && is_sheet_wall_extrusion(f))
}

fn is_grouped_sheet_source(f: &Json) -> bool {
    f["op"] == "edge_finish" || is_formed_stamp(f) || (matches!(f["mode"].as_str(), Some("cut" | "join")) && is_sheet_wall_extrusion(f))
}

fn is_grouped_mirror_source(f: &Json) -> bool {
    is_grouped_sheet_source(f) || matches!(f["op"].as_str(), Some("flange" | "pattern_cuts"))
}

fn is_sheet_source(f: &Json, features: &[Json], standalone: fn(&Json) -> bool, grouped: fn(&Json) -> bool) -> bool {
    if f["op"] != "feature_group" {
        return standalone(f);
    }
    let mut members = source_members(f).peekable();
    members.peek().is_some() && members.all(|name| features.iter().find(|f| f["name"] == name).is_some_and(grouped))
}

fn source_members(source: &Json) -> impl Iterator<Item = &str> {
    let group = source["op"] == "feature_group";
    source["name"].as_str().filter(|_| !group).into_iter().chain(source["members"].as_array().into_iter().flatten().filter_map(Json::as_str))
}

fn mirror_auto(target: &PartTarget, model: &Model) -> Option<bool> {
    let features = model.inspect["features"].as_array()?;
    let by_name = |name: &str| features.iter().find(|f| f["name"] == name);
    let selected: Vec<_> = target.sources.iter().map(|name| by_name(name)).collect::<Option<_>>()?;
    if selected.is_empty() {
        return None;
    }
    let mut expanded = Vec::new();
    let mut has_group = false;
    for &f in &selected {
        if f["op"] == "feature_group" {
            has_group = true;
            let members: Vec<_> = source_members(f).map(by_name).collect::<Option<_>>()?;
            if members.is_empty() {
                return None;
            }
            expanded.extend(members);
        } else {
            expanded.push(f);
        }
    }
    let flanges = expanded.iter().filter(|f| f["op"] == "flange").count();
    match flanges {
        0 if has_group => selected.iter().all(|f| is_sheet_source(f, features, is_mirror_cut, is_grouped_sheet_source)).then_some(false),
        0 => selected.iter().all(|f| is_mirror_cut(f)).then_some(false),
        1 if expanded.iter().all(|f| is_mirror_source(f) && f["op"] != "mirror_cuts") => Some(true),
        _ => None,
    }
}

fn edit_sources_hint<'a>(i18n: &'a crate::i18n::I18n, selection: &[ModelSelection]) -> &'a str {
    if selection.is_empty() {
        i18n.t("feature-edit-sources-empty", "Select at least one source element")
    } else {
        i18n.t("feature-edit-sources-history", "Select earlier operations on this body")
    }
}

fn work_axis_segment(axis: datum_ops::WorkAxis, anchor: datum_math::Vec3, radius: f64) -> [datum_math::Vec3; 2] {
    let center = axis.origin + axis.direction * (anchor - axis.origin).dot(axis.direction);
    [center - axis.direction * radius, center + axis.direction * radius]
}

struct PatternAxis {
    feature: String,
    edge: Option<String>,
    face: Option<String>,
}

struct CutPatternForm {
    at: egui::Pos2,
    name: String,
    counts: [String; 2],
    steps: [String; 2],
    growth: [String; 2],
    circular: bool,
    angle: String,
    axis: Option<PatternAxis>,
    picking_axis: bool,
    instances: PatternInstances,
    target: Option<PartTarget>,
    picking: bool,
    prior_selection: Option<Vec<ModelSelection>>,
    editing: bool,
    input_body: Option<String>,
    sent: Option<Json>,
}

#[derive(Default)]
struct PatternInstances {
    picking: bool,
    had_overrides: bool,
    overrides: Option<BTreeMap<[u32; 2], datum_ops::PatternInstance>>,
    selected: std::collections::BTreeSet<[u32; 2]>,
    offset: [String; 2],
}

impl PatternInstances {
    fn from_feature(feature: &Json) -> Self {
        let overrides = serde_json::from_value::<Vec<datum_ops::PatternInstance>>(feature["instances"].clone())
            .ok()
            .map(|instances| instances.into_iter().map(|instance| (instance.cell, instance)).collect::<BTreeMap<_, _>>());
        let had_overrides = overrides.as_ref().is_some_and(|instances| !instances.is_empty());
        Self { had_overrides, overrides, ..Self::default() }
    }

    fn select(&mut self, cell: [u32; 2], adding: bool) {
        if !adding {
            self.selected.clear();
        }
        if !self.selected.insert(cell) {
            self.selected.remove(&cell);
        }
        let mut offsets = self
            .selected
            .iter()
            .map(|cell| self.overrides.as_ref().and_then(|instances| instances.get(cell)).map_or([0.0; 2], |instance| instance.offset));
        self.offset = offsets
            .next()
            .filter(|first| offsets.all(|offset| offset == *first))
            .map_or_else(Default::default, |offset| offset.map(|d| d.to_string()));
    }

    fn change(&mut self, change: impl Fn(&mut datum_ops::PatternInstance)) {
        let overrides = self.overrides.get_or_insert_with(BTreeMap::new);
        for &cell in &self.selected {
            let instance = overrides.entry(cell).or_insert(datum_ops::PatternInstance { cell, suppressed: false, offset: [0.0; 2] });
            change(instance);
            if !instance.suppressed && instance.offset == [0.0; 2] {
                overrides.remove(&cell);
            }
        }
    }

    fn parsed_offset(&self) -> Option<[f64; 2]> {
        let [x, y] = self.offset.each_ref().map(|s| s.trim().parse::<f64>().ok().filter(|d| d.is_finite()));
        Some([x?, y?])
    }
}

impl CutPatternForm {
    fn parsed_counts(&self) -> Option<[u32; 2]> {
        let [x, y] = self.counts.each_ref().map(|s| s.trim().parse::<u32>().ok().filter(|&n| n > 0));
        Some([x?, y?])
    }

    fn params(&self) -> Option<(&'static str, Json)> {
        let mut p = if self.circular {
            let count = self.counts[0].trim().parse::<u32>().ok().filter(|&n| n > 0 && (self.editing || n > 1))?;
            let axis = self.axis.as_ref().filter(|_| !self.picking_axis && !self.angle.trim().is_empty())?;
            let mut p = json!({"name": self.name, "axis": axis.feature, "count": count, "angle": value_of(&self.angle)});
            if let Some(edge) = &axis.edge {
                p["edge"] = json!(edge);
            }
            if let Some(face) = &axis.face {
                p["face"] = json!(face);
            }
            p
        } else {
            let [count_x, count_y] = self.parsed_counts()?;
            if self.steps.iter().any(|s| s.trim().is_empty()) || (!self.editing && count_x == 1 && count_y == 1) {
                return None;
            }
            let [step_x, step_y] = self.steps.each_ref().map(|s| value_of(s));
            let mut p = json!({"name": self.name, "count_x": count_x, "count_y": count_y, "step_x": step_x, "step_y": step_y});
            for (key, growth) in ["grow_x", "grow_y"].into_iter().zip(&self.growth) {
                if !growth.trim().is_empty() {
                    p[key] = value_of(growth);
                }
            }
            p
        };
        let target = self.target.as_ref()?;
        if self.editing {
            p["editing"] = json!(true);
        }
        if !self.circular
            && let Some(instances) = &self.instances.overrides
        {
            p["instances"] = json!(instances.values().collect::<Vec<_>>());
        }
        p["body"] = json!(target.body);
        p["sources"] = json!(target.sources);
        Some(("pattern_cuts", p))
    }
}

/// Whether `inspect`'s feature `name` is a turned copy of a part (D247).
fn is_turned_copy(inspect: &Json, name: &str) -> bool {
    inspect["features"].as_array().is_some_and(|fs| fs.iter().any(|f| f["name"] == name && f["op"] == "mirror" && !f["turn"].is_null()))
}

/// The "other side" tile of a form: two arrows opposite, highlighted when flipped.
fn flip_tile(ui: &mut egui::Ui, name: &str, on: bool) -> egui::Response {
    crate::icons::tile(ui, name, name, on, true, |p, c, colour| crate::icons::paint(p, c, crate::icons::Icon::Flip, colour))
}

/// Whether `inspect` has a work plane feature `name`.
fn is_work_plane(inspect: &Json, name: &str) -> bool {
    inspect["features"].as_array().is_some_and(|fs| fs.iter().any(|f| f["name"] == name && f["op"] == "plane"))
}

/// What the form of R makes, decided when it opens: a body turned from a profile (D206), or rolled
/// sheet metal from a line beside the axis (D207).
#[derive(Clone, Copy, PartialEq)]
enum Turned {
    Revolve,
    Rolled,
}

/// The form of a revolution: the sketch, the axis among its lines, the angle or (rolled) the gap
/// and side as typed, the preview sent last.
struct RevolveForm {
    name: String,
    sketch: String,
    /// The lines of the sketch with whether each is a construction line.
    lines: Vec<(String, bool)>,
    axis: String,
    turned: Turned,
    angle: String,
    gap: String,
    side: datum_ops::Side,
    /// Changing feature `name`, opened from the tree: its rule stays the part's.
    editing: bool,
    /// Its profiles once changed in the picture (D234).
    picked: Option<Vec<String>>,
    /// The first field is typed over at once, the first frame only.
    fresh: bool,
    sent: Option<Json>,
}

impl RevolveForm {
    /// The command and its fields as the model takes them; none while a rolled sheet lacks a rule.
    fn params(&self, rule: Option<&str>) -> Option<(&'static str, Json)> {
        if self.editing {
            return Some(match self.turned {
                Turned::Revolve => {
                    let mut p = json!({"name": self.name, "axis": self.axis, "angle": value_of(&self.angle)});
                    if let Some(picked) = &self.picked {
                        p["profiles"] = json!(picked);
                    }
                    ("edit", p)
                }
                Turned::Rolled => {
                    let mut p = json!({"name": self.name, "axis": self.axis, "side": self.side, "angle": value_of(&self.angle)});
                    if self.whole() {
                        p["gap"] = value_of(&self.gap);
                    }
                    ("edit", p)
                }
            });
        }
        match self.turned {
            Turned::Revolve => {
                Some(("add", json!({"name": self.name, "op": "revolve", "inputs": [self.sketch], "axis": self.axis, "angle": value_of(&self.angle)})))
            }
            Turned::Rolled => {
                let mut p = json!({"name": self.name, "sketch": self.sketch, "rule": rule?, "axis": self.axis, "side": self.side});
                if self.whole() {
                    p["gap"] = value_of(&self.gap);
                } else {
                    p["angle"] = value_of(&self.angle);
                }
                Some(("rolled", p))
            }
        }
    }

    /// Whether the sheet goes a whole turn round (the angle is 360): then it has a gap.
    fn whole(&self) -> bool {
        value_of(&self.angle).as_f64().is_some_and(|a| a >= 360.0)
    }
}

/// What the form of E makes, decided when it opens.
enum Kind {
    Extrusion,
    /// Sheet metal from an open chain: a group of the sketch or a curve of it, and the end it
    /// starts at.
    Sheet(String, Option<String>),
    /// A face of sheet metal (a plate) from closed contours, by the toolbar's sheet rule.
    Face,
    /// A cut through the thickness of one wall of sheet metal, from a sketch on its face.
    SheetCut,
}

impl Kind {
    /// The command it sends, also its features' names: `extrude1`, `sheet1`, `plate1`.
    fn command(&self) -> &'static str {
        match self {
            Self::Extrusion | Self::SheetCut => "extrude",
            Self::Sheet(..) => "sheet",
            Self::Face => "plate",
        }
    }
}

/// An extrusion of a whole sketch being set up: the form of depth, symmetry and mode, with the
/// command previewed at every change. On an open chain it is sheet metal's: width, symmetry, side;
/// with a sheet rule on closed contours, a face's: thickness from the rule, symmetry, side.
struct Extrusion {
    /// The sketch to extrude; none while the engineer is to click one in the tree.
    sketch: Option<String>,
    /// The feature to make: the first free `extrudeN`.
    name: String,
    /// The curves chosen in the sketch, each standing for the loop it lies on; none: every loop.
    profiles: Vec<String>,
    depth: String,
    symmetric: bool,
    /// A cut through to the opposite face: no depth, no symmetry.
    through: bool,
    /// What the engineer chose; none: suggested from the depth and where the sketch lies.
    mode: Option<&'static str>,
    kind: Kind,
    /// A face on the back of the sketch.
    flip: bool,
    /// Sheet metal's side of the path its thickness lies on.
    side: datum_ops::Side,
    /// Where the form (or the hint) is, by the cursor of the key or the click that asked.
    at: egui::Pos2,
    /// The params last sent to preview.
    sent: Option<Json>,
    /// Whether the depth's text has been selected (on the form's first frame).
    selected: bool,
    /// Changing feature `name`, opened from the tree (D217): its sketch and target stay.
    editing: bool,
    /// Its profiles once changed in the picture (D234).
    picked: Option<Vec<String>>,
    /// A cut of sheet metal on its blank only (D226): in the DXF, not in the part.
    blank_only: bool,
}

impl Extrusion {
    /// The `edit` of the feature it changes (D217): the mode in force and the fields the form
    /// holds. A body of its own stays one, a change of another body stays a change of it.
    fn changes(&self, depth: Json) -> (&'static str, Json) {
        let mut p = json!({"name": self.name});
        if let Some(picked) = &self.picked {
            p["profiles"] = json!(picked);
        }
        match self.kind {
            Kind::Extrusion => {
                let mode = self.mode.unwrap_or("new");
                p["mode"] = json!(mode);
                let through = self.through && mode == "cut";
                p["through"] = json!(through);
                p["symmetric"] = json!(self.symmetric && !through);
                p["z1"] = if through { Json::Null } else { depth };
                (mode, p)
            }
            Kind::Sheet(..) => {
                let (z0, z1) = datum_model::sheet_extent(&depth, self.symmetric).unwrap_or((json!(0), depth));
                (p["z0"], p["z1"], p["side"]) = (z0, z1, json!(self.side));
                ("sheet", p)
            }
            Kind::Face => {
                (p["flip"], p["symmetric"]) = (json!(self.flip && !self.symmetric), json!(self.symmetric));
                ("plate", p)
            }
            Kind::SheetCut => {
                let mode = self.sheet_cut_mode();
                p["mode"] = json!(mode);
                p["blank_only"] = json!(self.blank_only());
                (mode, p)
            }
        }
    }

    /// What a profile on sheet metal does: `join` adds metal (a tab from the blank's edge), else `cut`.
    fn sheet_cut_mode(&self) -> &'static str {
        if self.mode == Some("join") { "join" } else { "cut" }
    }

    /// Whether it is a cut of sheet metal on its blank only: an addition never is.
    fn blank_only(&self) -> bool {
        self.blank_only && matches!(self.kind, Kind::SheetCut) && self.sheet_cut_mode() == "cut"
    }

    /// The command it sends: the feature's, or `edit`.
    fn command(&self) -> &'static str {
        if self.editing { "edit" } else { self.kind.command() }
    }
}

/// The modes of an extrusion, as the form offers them.
const EXTRUDE_MODES: [&str; 3] = ["new", "join", "cut"];

impl Extrusion {
    /// The mode in force and the params of the command, for `sketch` (`on_face`: it lies on a face);
    /// a new body takes `next_rule`, the rule of a part (of a sheet, for sheet metal).
    fn params(&self, sketch: &str, on_face: bool, next_rule: Option<&str>) -> (&'static str, Json) {
        let depth = value_of(&self.depth);
        if self.editing {
            return self.changes(depth);
        }
        if let Kind::Face = self.kind {
            let mut params = json!({"name": self.name, "sketch": sketch});
            if !self.profiles.is_empty() {
                params["profiles"] = json!(self.profiles);
            }
            if self.flip && !self.symmetric {
                params["flip"] = json!(true);
            }
            if self.symmetric {
                params["symmetric"] = json!(true);
            }
            if let Some(rule) = next_rule {
                params["rule"] = json!(rule);
            }
            return ("plate", params);
        }
        if let Kind::SheetCut = self.kind {
            let mode = self.sheet_cut_mode();
            let mut params = json!({"name": self.name, "sketch": sketch, "mode": mode});
            if !self.profiles.is_empty() {
                params["profiles"] = json!(self.profiles);
            }
            if self.blank_only() {
                params["blank_only"] = json!(true);
            }
            return (mode, params);
        }
        if let Kind::Sheet(path, start) = &self.kind {
            let mut params = json!({"name": self.name, "sketch": sketch, "path": path, "side": self.side, "z1": depth});
            if let Some(start) = start {
                params["start"] = json!(start);
            }
            if self.symmetric {
                params["symmetric"] = json!(true);
            }
            if let Some(rule) = next_rule {
                params["rule"] = json!(rule);
            }
            return ("sheet", params);
        }
        let suggested = if depth.as_f64().is_some_and(|d| d < 0.0) {
            "cut"
        } else if on_face {
            "join"
        } else {
            "new"
        };
        let mode = self.mode.unwrap_or(suggested);
        let mut params = if self.through && mode == "cut" {
            json!({"name": self.name, "sketch": sketch, "mode": mode, "through": true})
        } else if self.symmetric {
            json!({"name": self.name, "sketch": sketch, "mode": mode, "z1": depth, "symmetric": true})
        } else {
            json!({"name": self.name, "sketch": sketch, "mode": mode, "z1": depth})
        };
        if !self.profiles.is_empty() {
            params["profiles"] = json!(self.profiles);
        }
        if let (Some(rule), "new") = (next_rule, mode) {
            params["rule"] = json!(rule);
        }
        (mode, params)
    }
}

/// Whether a profile of `points` on the blank bounded by `outline` is to add metal by default: some
/// of its points lie off the blank and none within it (those on its edge count for neither).
fn adds_to_blank(outline: &[Vec2], points: &[Vec2]) -> bool {
    let n = outline.len();
    let ring = datum_brep::ProfileLoop { points: outline.to_vec(), vertices: Vec::new(), sides: Vec::new(), arcs: vec![None; n] };
    let on_edge = |p: Vec2| {
        (0..n).any(|i| {
            let (a, b) = (outline[i], outline[(i + 1) % n]);
            orient2d(a, b, p) == Sign::Zero && a.x.min(b.x) <= p.x && p.x <= a.x.max(b.x) && a.y.min(b.y) <= p.y && p.y <= a.y.max(b.y)
        })
    };
    let inside: Vec<bool> = points.iter().filter(|&&p| !on_edge(p)).map(|&p| ring.winding(p) != 0).collect();
    inside.contains(&false) && !inside.contains(&true)
}

/// The points of the curves of a sketch that E takes (`profiles`; none: all but construction): the
/// ends of lines and arcs, the centres of circles.
fn profile_points(p: &datum_ops::Placed, profiles: &[String]) -> Vec<Vec2> {
    let wanted = |n: &String, construction: bool| if profiles.is_empty() { !construction } else { profiles.contains(n) };
    let lines = p.lines.iter().filter(|(n, l)| wanted(n, l.construction)).flat_map(|(_, l)| [&l.from, &l.to]);
    let arcs = p.arcs.iter().filter(|(n, a)| wanted(n, a.construction)).flat_map(|(_, a)| [&a.from, &a.to]);
    let circles = p.circles.iter().filter(|(n, c)| wanted(n, c.construction)).map(|(_, c)| &c.center);
    lines.chain(arcs).chain(circles).filter_map(|n| p.solved.points.get(n).copied()).collect()
}

/// The names of the rules of `material` that suit a part of `kind` (any, if none).
fn rules_of<'a>(rules: &'a [Json], material: Option<&str>, kind: Option<&str>) -> Vec<&'a str> {
    rules
        .iter()
        .filter(|r| material.is_some_and(|m| r["material"] == m) && kind.is_none_or(|k| r["kind"] == k))
        .filter_map(|r| r["name"].as_str())
        .collect()
}

/// Whether the sketch feature `sketch` lies on a face of a sheet metal part: the body its first
/// input belongs to began with a sheet-metal feature. Operations modifying it lead down to the
/// body they modify.
fn on_sheet(features: &[Json], sketch: &str) -> bool {
    let first_input = |f: &Json| f["inputs"][0].as_str().map(String::from);
    let by_name = |name: &str| features.iter().find(|f| f["name"].as_str() == Some(name));
    let mut at = by_name(sketch).and_then(first_input);
    // A chain is no longer than the features; the bound only stops a malformed model.
    for _ in features {
        let Some(f) = at.as_deref().and_then(by_name) else { return false };
        // Operations in the sheet history take their current body as the first input.
        if (f["op"] == "extrude" && f["mode"].as_str().is_some_and(|m| m != "new"))
            || matches!(f["op"].as_str(), Some("flange" | "bend" | "rib" | "component" | "mirror_cuts" | "mirror_flange" | "pattern_cuts"))
        {
            at = first_input(f);
        } else {
            return matches!(f["op"].as_str(), Some("sheet" | "plate" | "loft" | "rolled"));
        }
    }
    false
}

/// What E may take of sketch `p` with nothing selected: its closed regions and a curve of each
/// open chain. More than one of them all told is to be chosen first.
fn candidates(sk: &SketchEdit, p: &datum_ops::Placed) -> (usize, Vec<String>) {
    let regions = datum_ops::chosen(sk.context.id, p, &[]).and_then(|c| datum_ops::profile_regions(sk.context.id, &c)).map_or(0, |r| r.len());
    (regions, datum_ops::paths(p))
}

/// The open chain E makes sheet metal of, as the form takes it: the path named (a group of the
/// sketch whose curve was chosen: it survives the group's rebuild, else the curve), and its
/// end nearest `at` on screen (`view`: the viewport). It is the chain a selected curve lies on;
/// with nothing selected, the sketch's only candidate, if a chain.
fn sheet_chain(sk: &SketchEdit, selected: &[String], at: egui::Pos2, view: egui::Rect) -> Option<(String, Option<String>)> {
    let p = sk.placed.as_ref().ok()?;
    let curve = match selected.iter().find(|n| datum_ops::path_ends(p, n).is_some()) {
        Some(n) => n.clone(),
        None if selected.is_empty() => match candidates(sk, p) {
            (0, chains) if chains.len() == 1 => chains[0].clone(),
            _ => return None,
        },
        None => return None,
    };
    let path = datum_ops::path_name(p, &curve);
    let ends = datum_ops::path_ends(p, &path)?;
    let (h, dx, dy) = (f64::from(view.height()), f64::from(at.x - view.center().x), f64::from(at.y - view.center().y));
    let distance = |n: &String| {
        p.solved.points.get(n).map_or(f64::INFINITY, |v| {
            let (x, y) = sk.camera.offset([v.x, v.y], h);
            libm::hypot(x - dx, y - dy)
        })
    };
    let start = ends.iter().min_by(|a, b| distance(a).total_cmp(&distance(b))).cloned();
    Some((path, start))
}

/// A sheet's side in words.
fn side_name(i18n: &crate::i18n::I18n, side: datum_ops::Side) -> &str {
    match side {
        datum_ops::Side::Left => i18n.t("side-left", "left"),
        datum_ops::Side::Right => i18n.t("side-right", "right"),
        datum_ops::Side::Middle => i18n.t("side-middle", "middle"),
    }
}

/// An extrusion mode in words.
fn mode_name<'a>(i18n: &'a crate::i18n::I18n, mode: &'a str) -> &'a str {
    match mode {
        "new" => i18n.t("extrude-new", "New body"),
        "join" => i18n.t("extrude-join", "Join"),
        "cut" => i18n.t("extrude-cut", "Cut"),
        other => other,
    }
}

impl Document {
    /// A document on its own thread: its session's channels, its worker, and the model at `path`
    /// asked for once the thread runs.
    fn spawn(path: Option<&Path>, project: Option<PathBuf>, perspective: bool, ctx: &egui::Context) -> Self {
        let (requests, inbox) = channel();
        let (outbox, models) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || worker(inbox, outbox, ctx));
        let geometry = Arc::new(Geometry::new(&Scene::default(), datum_math::Vec3::ZERO));
        let doc = Document {
            id: next_document_id(),
            requests,
            models,
            model: None,
            busy: path.is_some(),
            camera: Camera { perspective, ..Camera::default() },
            fitted: false,
            turn: None,
            geometry,
            edits: BTreeMap::new(),
            offsets: BTreeMap::new(),
            tree: TreeRows::default(),
            selection_mode: SelectionMode::default(),
            model_selection: Vec::new(),
            new_parameter: Default::default(),
            local_error: None,
            table: None,
            path: None,
            file_state: None,
            sketch: None,
            entering: None,
            forming_owner: None,
            menu: None,
            flat: crate::flat::FlatView::default(),
            new_level: None,
            new_set: None,
            hold: None,
            picking: None,
            under: None,
            plane_draft: None,
            plane_points: Vec::new(),
            flange_edges: Vec::new(),
            using: None,
            shown_input: None,
            contour: Vec::new(),
            toggling: None,
            flange: None,
            bend: None,
            revolve: None,
            trim: None,
            rib: None,
            edge_hover: None,
            edge_finish: None,
            metadata: None,
            loft: None,
            mirror_target: None,
            mirror: None,
            cut_pattern: None,
            branch_main: None,
            extrusion: None,
            contour_hint: None,
            part: None,
            next_rule: None,
            material: None,
            viewport: egui::Rect::ZERO,
            sketch_rect: egui::Rect::ZERO,
            blank_fitted: false,
        };
        if let Some(p) = path {
            let _ = doc.requests.send(Request::Open { path: p.to_path_buf(), project });
        }
        doc
    }
}

/// The next tab's identifier: only its windows use it (D134).
static NEXT_DOCUMENT_ID: AtomicU64 = AtomicU64::new(1);

fn next_document_id() -> u64 {
    NEXT_DOCUMENT_ID.fetch_add(1, Ordering::Relaxed)
}

/// What a second Open of a path does (D134).
#[derive(Debug, PartialEq, Eq)]
enum Reopen {
    /// No tab shows it: a new one.
    New,
    /// The tab showing it is up to date: show it.
    Focus,
    /// The file changed and the tab is clean: reload it there.
    FocusAndReload,
    /// The file changed and the tab has unsaved changes: ask first.
    FocusAndAsk,
}

/// The rule of a second Open of a path, from whether a tab shows it, the file's state on disk,
/// the state the tab recorded, and whether the tab has unsaved changes. Nothing to compare (the
/// file cannot be read, or the tab recorded none): the tab is shown as it is.
fn reopen(found: bool, disk: Option<(SystemTime, u64)>, known: Option<(SystemTime, u64)>, dirty: bool) -> Reopen {
    if !found {
        return Reopen::New;
    }
    match (disk, known) {
        (Some(disk), Some(known)) if disk == known => Reopen::Focus,
        (Some(_), Some(_)) if dirty => Reopen::FocusAndAsk,
        (Some(_), Some(_)) => Reopen::FocusAndReload,
        _ => Reopen::Focus,
    }
}

/// A file's modification time and size, when it can be read.
fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// The unsaved tabs dialog's choice: save every changed tab and leave, leave dropping them, or stay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Quit {
    SaveAll,
    Discard,
    Cancel,
}

impl Viewer {
    fn new(path: Option<PathBuf>, project: Option<PathBuf>, ctx: egui::Context, adapter: String) -> Self {
        let doc = Document::spawn(path.as_deref(), project.clone(), false, &ctx);
        let settings = crate::settings::path();
        let crate::settings::Settings { keys, language, theme, table_zoom, fillet_presets, chamfer_presets, problems: settings_problems } =
            crate::settings::load(settings.as_deref());
        for p in &settings_problems {
            crate::log::write(&format!("settings: {p}"));
        }
        let repaint = ctx.clone();
        let (found, update) = channel();
        std::thread::spawn(move || {
            if let Some(n) = crate::update::newer() {
                let _ = found.send(n);
                repaint.request_repaint();
            }
        });
        let mut v = Self {
            docs: vec![doc],
            active: 0,
            smooth: true,
            touchpad: false,
            renderer: None,
            texture: None,
            drawn: None,
            element_highlight: None,
            frame_ms: 0.0,
            ui_ms: 0.0,
            adapter,
            native_windows: NativeWindows::default(),
            materials: Vec::new(),
            rules: Vec::new(),
            tools: Vec::new(),
            rule_material: None,
            new_material: Default::default(),
            new_rule: Default::default(),
            new_tool: Default::default(),
            new_preset: Default::default(),
            update,
            newer: None,
            library: crate::templates::library(None),
            stamps: datum_model::library::load("part", None).entries,
            stamp_thumbnails: BTreeMap::new(),
            stamp_placement: None,
            selected_part: None,
            removing_part: None,
            part_error: None,
            library_filter: String::new(),
            keeping: None,
            side_bar: crate::sidebar::SideBar::default(),
            modes: crate::sketch::Modes::default(),
            dock: crate::dock::default_layout(),
            quitting: None,
            quitting_dialog: false,
            worked_in: None,
            recent: Vec::new(),
            project,
            recent_projects: Vec::new(),
            titled: String::new(),
            keys,
            i18n: crate::i18n::I18n::chosen(language.as_deref()),
            language: language.unwrap_or_else(|| "system".into()),
            language_chosen: false,
            theme: theme.unwrap_or_default(),
            theme_chosen: false,
            settings,
            settings_problems,
            table_zoom,
            fillet_presets,
            chamfer_presets,
            fillet_presets_editor: None,
            settings_editor: None,
            settings_capture: None,
            settings_tab: Default::default(),
            shown: 0,
            maximized: false,
            lessons: Vec::new(),
            lessons_dir: crate::lessons::folder(),
            playing: None,
            lesson_editor: crate::lesson_editor::LessonEditor::default(),
            lesson_record: None,
            lesson_pick_place: false,
            lesson_test: None,
            own_records: Default::default(),
            spots: BTreeMap::new(),
        };
        if let Some(p) = path {
            v.leave();
            v.set_path(Some(p));
        } else {
            v.reload_library();
        }
        v.reload_library_records();
        v.reload_lessons();
        v
    }

    fn open(&mut self, path: PathBuf) {
        self.leave();
        self.set_path(Some(path.clone()));
        self.docs[self.active].file_state = None;
        self.send(Request::Open { path, project: self.project.clone() });
    }

    /// The model's file, and with it the project whose library elements are listed.
    fn set_path(&mut self, path: Option<PathBuf>) {
        if let Some(p) = &path {
            remember(&mut self.recent, std::path::absolute(p).unwrap_or_else(|_| p.clone()));
        }
        if let Some(d) = path.as_deref().and_then(std::path::Path::parent) {
            self.worked_in = Some(d.to_path_buf());
        }
        self.docs[self.active].path = path;
        if self.docs[self.active].path.is_none() {
            self.docs[self.active].file_state = None;
        }
        self.reload_library();
    }

    /// Opens project `folder`, or none: new models and the dialogs go there.
    fn set_project(&mut self, folder: Option<PathBuf>) {
        if let Some(f) = &folder {
            remember(&mut self.recent_projects, std::path::absolute(f).unwrap_or_else(|_| f.clone()));
        }
        // Open… looks in the project now, not where the last one was worked in.
        self.worked_in = None;
        self.project = folder;
        self.reload_library();
        self.reload_library_records();
        let params = self.project.as_ref().map_or_else(|| json!({}), |p| json!({"project": p}));
        for i in 0..self.docs.len() {
            let doc = &self.docs[i];
            if doc.model.is_some() || doc.path.is_some() {
                self.send_to(i, Request::Command("set_project", params.clone()));
            }
        }
    }

    /// The project the window works in: the model file's own (a model keeps its project's
    /// rules), else, for a model without a file, the project open.
    fn current_project(&self) -> Option<PathBuf> {
        datum_model::workspace::project_of(self.docs[self.active].path.as_deref(), self.project.as_deref())
    }

    fn reload_library_records(&mut self) {
        let project = self.current_project();
        self.tools = datum_model::library::load("tool", project.as_deref()).entries.into_iter().map(|e| e.element).collect();
        let (materials, rules) = (datum_model::library::load("material", project.as_deref()), datum_model::library::load("rule", project.as_deref()));
        let own = |lib: &datum_model::library::Library| {
            lib.entries.iter().filter(|e| e.source == datum_model::library::Source::Project).map(|e| e.element.clone()).collect()
        };
        self.own_records = (own(&materials), own(&rules));
        self.materials = materials.entries.into_iter().map(|e| e.element).collect();
        self.rules = rules.entries.into_iter().map(|e| e.element).collect();
    }

    /// Opens the table window on `source`, or closes it if that is what it shows.
    fn toggle_table(&mut self, source: crate::table::Source) {
        if self.docs[self.active].table.as_ref().is_some_and(|t| t.0 == source) {
            self.docs[self.active].table = None;
        } else {
            self.docs[self.active].table = Some((source, Default::default()));
            self.new_preset.clear();
            // The records are files the window reads itself; a write in flight is read again by
            // the model that carries it (`Model::records`).
            self.reload_library_records();
        }
    }

    fn reload_library(&mut self) {
        let project = self.current_project();
        self.library = crate::templates::library(project.as_deref());
        self.stamps = datum_model::library::load("part", project.as_deref()).entries;
        self.stamp_thumbnails.clear();
        self.selected_part = None;
        self.removing_part = None;
        self.part_error = None;
    }

    /// A dialog for models opened in `folder`.
    fn models_in(folder: Option<PathBuf>) -> rfd::FileDialog {
        let dialog = rfd::FileDialog::new().add_filter("Datum model", &["json"]);
        match folder {
            Some(d) => dialog.set_directory(d),
            None => dialog,
        }
    }

    /// Where a new model is saved by dialog: `part` of the workspace (the project, or the folder
    /// beside the program), made if it is not there yet (D115).
    fn parts(&self) -> rfd::FileDialog {
        Self::models_in(kept_in(self.current_project().as_deref(), "part"))
    }

    /// The dialog to export as `kind` (`dxf`, …): in that folder of the workspace, named after the
    /// model, or after `feature` while the model has no file (D133).
    fn exported(&self, kind: &str, feature: &str) -> rfd::FileDialog {
        let stem = self.docs[self.active]
            .path
            .as_deref()
            .and_then(std::path::Path::file_stem)
            .map_or_else(|| feature.to_string(), |s| s.to_string_lossy().to_string());
        let dialog = rfd::FileDialog::new().add_filter(kind.to_uppercase(), &[kind]).set_file_name(format!("{stem}.{kind}"));
        match kept_in(self.current_project().as_deref(), kind) {
            Some(d) => dialog.set_directory(d),
            None => dialog,
        }
    }

    /// Exports the model as STEP by dialog. Geometry STEP has no exact type for is written as
    /// B-splines only if the engineer says yes (D147); no, and nothing is written.
    fn export_step(&mut self) {
        let inexact: Vec<String> = self.docs[self.active].model.as_ref().map_or_else(Vec::new, |m| {
            m.inspect["step_inexact"].as_array().into_iter().flatten().filter_map(|f| f.as_str().map(|f| format!("`{f}`"))).collect()
        });
        let approximate = !inexact.is_empty();
        if approximate {
            let (cuts, deviation) = (inexact.join(", "), format!("{:e}", datum_brep::DEVIATION));
            let question = [
                self.i18n.f(
                    "step-inexact",
                    "{ $cuts } cut(s) through a rolled sheet along circles or oblique lines of its development: STEP has no exact type for them.",
                    &[("cuts", &cuts)],
                ),
                self.i18n.f(
                    "step-inexact-ask",
                    "Write them as B-splines within { $deviation } mm? The receiving CAD cannot tell them from exact, and a note beside the file (.step.txt) says what was approximated.",
                    &[("deviation", &deviation)],
                ),
                self.i18n.t("step-inexact-no", "No: nothing is written.").to_string(),
            ]
            .join("\n\n");
            let answer = rfd::MessageDialog::new().set_title("Datum").set_description(question).set_buttons(rfd::MessageButtons::YesNo).show();
            if answer != rfd::MessageDialogResult::Yes {
                return;
            }
        }
        if let Some(p) = self.exported("step", "part").save_file() {
            self.send(Request::Command("export_step", json!({"path": p.display().to_string(), "approximate": approximate})));
        }
    }

    /// Whether the blank `name` may go to DXF, and as what: `Some(true)` with its polylines
    /// (curves DXF has no exact entity for, D211), once the engineer says yes (D147);
    /// `Some(false)` with none; `None` when the engineer says no.
    fn dxf_approved(&self, name: &str) -> Option<bool> {
        let polylines = self.docs[self.active]
            .model
            .as_ref()
            .and_then(|m| m.flats.iter().find(|(n, _)| n == name))
            .and_then(|(_, f)| f.as_ref().ok())
            .map_or(0, |f| f.polylines());
        if polylines == 0 {
            return Some(false);
        }
        let deviation = datum_ops::POLYLINE_DEVIATION.to_string();
        let question = [
            self.i18n.f(
                "dxf-inexact",
                "{ $n } curve(s) of the blank (a plane's cut through a rolled sheet) have no exact DXF entity.",
                &[("n", &polylines.to_string())],
            ),
            self.i18n.f(
                "dxf-inexact-ask",
                "Write them as polylines within { $deviation } mm? A note beside the file (.dxf.txt) says what was approximated.",
                &[("deviation", &deviation)],
            ),
            self.i18n.t("step-inexact-no", "No: nothing is written.").to_string(),
        ]
        .join("\n\n");
        let answer = rfd::MessageDialog::new().set_title("Datum").set_description(question).set_buttons(rfd::MessageButtons::YesNo).show();
        (answer == rfd::MessageDialogResult::Yes).then_some(true)
    }

    /// Where a model is opened, or saved again elsewhere, by dialog: where the engineer works —
    /// the folder of the model open, or of the last one opened or saved; else `part` (D121).
    fn where_working(&self) -> rfd::FileDialog {
        match self.working_folder() {
            Some(d) => Self::models_in(Some(d)),
            None => self.parts(),
        }
    }

    /// The folder of the model open, or of the last one opened or saved.
    fn working_folder(&self) -> Option<PathBuf> {
        self.docs[self.active].path.as_deref().and_then(std::path::Path::parent).map(std::path::Path::to_path_buf).or_else(|| self.worked_in.clone())
    }

    /// Opens a model chosen in the file dialog (Open…, Ctrl+O): the tab that shows it, the
    /// active intact one, or a new one (D134).
    fn open_by_dialog(&mut self, ctx: &egui::Context) {
        if let Some(p) = self.where_working().pick_file() {
            self.open_path(ctx, p);
        }
    }

    /// A recent model chosen: shown, or opened as Open… does.
    fn open_recent(&mut self, ctx: &egui::Context, path: PathBuf) {
        if still_there(&self.i18n, &mut self.recent, &path, path.exists(), self.i18n.t("menu-open-recent", "Open recent")) {
            self.open_path(ctx, path);
        }
    }

    /// A project chosen in the dialog: a new one in any folder (an empty one, made there), or
    /// one to open; a folder that is not a project yet is asked about.
    fn project_by_dialog(&mut self, new: bool) {
        let what =
            if new { self.i18n.t("project-new-title", "New project: a folder for it") } else { self.i18n.t("project-open-title", "Open project") };
        let start = self.project.as_deref().and_then(std::path::Path::parent).map(std::path::Path::to_path_buf);
        let dialog = rfd::FileDialog::new().set_title(what);
        let dialog = match start {
            Some(d) => dialog.set_directory(d),
            None => dialog,
        };
        if let Some(folder) = dialog.pick_folder() {
            self.open_project(folder, !new);
        }
    }

    /// Opens project `folder`; one without a project file becomes a project, asked first if `ask`.
    fn open_project(&mut self, folder: PathBuf, ask: bool) {
        if !is_project(&folder) {
            let question =
                self.i18n.f("project-ask", "{ $folder } is not a Datum project yet. Make it one?", &[("folder", &folder.display().to_string())]);
            if ask
                && rfd::MessageDialog::new().set_title("Datum").set_description(question).set_buttons(rfd::MessageButtons::YesNo).show()
                    != rfd::MessageDialogResult::Yes
            {
                return;
            }
            if let Err(e) = std::fs::write(folder.join(datum_model::workspace::PROJECT_FILE), "{}\n") {
                rfd::MessageDialog::new().set_title("Datum").set_description(format!("{}: {e}", folder.display())).show();
                return;
            }
        }
        self.set_project(Some(folder));
    }

    /// A recent project chosen: one that is no longer a project leaves the list, saying so.
    fn open_recent_project(&mut self, folder: PathBuf) {
        if still_there(&self.i18n, &mut self.recent_projects, &folder, is_project(&folder), self.i18n.t("menu-recent-projects", "Recent projects")) {
            self.set_project(Some(folder));
        }
    }

    /// Saves the model: to its file, or (`ask`, or none yet) to one chosen.
    fn save(&mut self, ask: bool) -> bool {
        let path = match (&self.docs[self.active].path, ask) {
            (Some(p), false) => Some(p.clone()),
            (Some(p), true) => {
                let name = p.file_name().map_or_else(|| "model.json".to_string(), |n| n.to_string_lossy().to_string());
                self.where_working().set_file_name(name).save_file()
            }
            (None, _) => self.parts().set_file_name("model.json").save_file(),
        };
        let Some(p) = path else { return false };
        self.send(Request::Command("save", json!({"path": p.display().to_string()})));
        self.set_path(Some(p));
        true
    }

    /// Whether the model is changed since it was opened or saved.
    fn modified(&self) -> bool {
        self.dirty(self.active)
    }

    /// Whether the tab at `i` is changed since it was opened or saved; a preview's trial is not
    /// a change of the model.
    fn dirty(&self, i: usize) -> bool {
        self.docs[i].model.as_ref().is_some_and(|m| m.preview.is_none() && m.inspect["modified"] == true)
    }

    /// A tab opened but not touched: no file, no change, nothing in flight, no feature made.
    fn pristine(&self, i: usize) -> bool {
        let d = &self.docs[i];
        d.path.is_none()
            && !d.busy
            && d.model.as_ref().is_none_or(|m| m.inspect["modified"] != true && m.inspect["features"].as_array().is_none_or(Vec::is_empty))
    }

    /// Shows tab `i`: the window's picture is drawn again, the title follows its file. A lesson
    /// plays on the tab it started in: another tab ends it.
    fn activate(&mut self, i: usize) {
        if i != self.active {
            self.cancel_stamp_placement();
            self.playing = None;
            self.active = i;
            self.drawn = None;
            // Its model may have brought the sketch while another tab was shown.
            self.sync_sketch(i);
            self.reload_library();
            self.reload_library_records();
        }
    }

    /// A new empty tab, activated: its own thread and channels.
    fn new_tab(&mut self, ctx: &egui::Context) {
        self.docs.push(Document::spawn(None, None, self.docs[self.active].camera.perspective, ctx));
        self.activate(self.docs.len() - 1);
    }

    /// The tab's name: its file's, else "Untitled".
    fn tab_name(&self, i: usize) -> String {
        self.docs[i]
            .path
            .as_deref()
            .and_then(Path::file_stem)
            .map_or_else(|| self.i18n.t("tab-untitled", "Untitled").to_string(), |s| s.to_string_lossy().to_string())
    }

    /// Shows the tab `step` away, round: Ctrl+Tab and Ctrl+Shift+Tab.
    fn cycle_tab(&mut self, step: isize) {
        let n = self.docs.len() as isize;
        self.activate((self.active as isize + step).rem_euclid(n) as usize);
    }

    /// Opens `path` (D134): the tab that already shows it, the active tab while it is intact, or
    /// a new one; a changed file is reloaded there, asked about if the tab is dirty.
    fn open_path(&mut self, ctx: &egui::Context, path: PathBuf) {
        let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        let found =
            self.docs.iter().position(|d| d.path.as_ref().is_some_and(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()) == canonical));
        let decision = match found {
            Some(i) => reopen(true, file_stamp(&path), self.docs[i].file_state, self.dirty(i)),
            None => reopen(false, file_stamp(&path), None, false),
        };
        match decision {
            Reopen::New => {
                if self.pristine(self.active) {
                    self.open(path);
                } else {
                    self.new_tab(ctx);
                    self.open(path);
                }
            }
            Reopen::Focus => {
                if let Some(i) = found {
                    self.activate(i);
                }
            }
            Reopen::FocusAndReload => {
                if let Some(i) = found {
                    self.activate(i);
                }
                self.open(path);
            }
            Reopen::FocusAndAsk => {
                let i = found.unwrap_or(self.active);
                self.activate(i);
                let file =
                    self.docs[i].path.as_ref().and_then(|p| p.file_name()).map_or_else(|| self.tab_name(i), |n| n.to_string_lossy().to_string());
                let answer = rfd::MessageDialog::new()
                    .set_title("Datum")
                    .set_description(self.i18n.f(
                        "file-changed",
                        "The file { $file } changed on disk. Reload it and lose the tab's unsaved changes?",
                        &[("file", &file)],
                    ))
                    .set_buttons(rfd::MessageButtons::YesNo)
                    .show();
                if answer == rfd::MessageDialogResult::Yes {
                    self.open(path);
                }
            }
        }
    }

    /// Closes tab `i` (×, middle click, Ctrl+W): its changes asked about, then it goes; the last
    /// tab is emptied the way Close always did.
    fn close_tab(&mut self, i: usize) {
        self.cancel_stamp_placement();
        let was = self.active;
        let lesson = self.playing.take();
        self.activate(i);
        if self.docs.len() == 1 {
            self.playing = lesson;
            self.close();
            return;
        }
        if !self.may_leave() {
            self.activate(was);
            self.playing = lesson;
            return;
        }
        self.docs.remove(i);
        if self.active >= self.docs.len() {
            self.active = self.docs.len() - 1;
        }
        // The window shows another tab: a lesson on the closed one ends.
        self.playing = None;
        self.drawn = None;
    }

    /// Applies the unsaved tabs dialog's choice: save every changed tab and leave once they are
    /// written, leave dropping them, or stay.
    fn quit(&mut self, choice: Quit) {
        self.quitting_dialog = false;
        match choice {
            Quit::SaveAll => {
                if self.save_all() {
                    self.quitting = Some(true);
                }
            }
            Quit::Discard => self.quitting = Some(false),
            Quit::Cancel => self.quitting = None,
        }
    }

    /// Saves every changed tab to its file (asking where a new one goes); false if the engineer
    /// cancelled.
    fn save_all(&mut self) -> bool {
        let mut saved = true;
        for i in 0..self.docs.len() {
            if !self.dirty(i) {
                continue;
            }
            self.activate(i);
            if !self.save(false) {
                saved = false;
            }
        }
        saved
    }

    /// The one dialog for leaving with changes (D134): every changed tab, one choice.
    fn unsaved_tabs(&mut self, ctx: &egui::Context) {
        if !self.quitting_dialog {
            return;
        }
        let changed: Vec<String> = (0..self.docs.len()).filter(|&i| self.dirty(i)).map(|i| self.tab_name(i)).collect();
        let mut choice = None;
        egui::Modal::new(egui::Id::new("datum_unsaved_tabs")).show(ctx, |ui| {
            ui.set_min_width(320.0);
            ui.heading(self.i18n.t("unsaved-tabs-title", "Unsaved models"));
            for name in &changed {
                ui.label(name);
            }
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button(self.i18n.t("unsaved-tabs-save-all", "Save all")).clicked() {
                    choice = Some(Quit::SaveAll);
                }
                if ui.button(self.i18n.t("unsaved-tabs-discard", "Discard")).clicked() {
                    choice = Some(Quit::Discard);
                }
                if ui.button(self.i18n.t("unsaved-tabs-cancel", "Cancel")).clicked() {
                    choice = Some(Quit::Cancel);
                }
            });
        });
        if let Some(choice) = choice {
            self.quit(choice);
            ctx.request_repaint();
        }
    }

    /// The tab strip: a click shows a tab, its × or a middle click closes it, the changed ones
    /// marked with a dot. The × is a button, always shown and reached by Tab, so a tab can be
    /// closed from the keyboard.
    fn tab_bar(&mut self, ui: &mut egui::Ui) {
        let mut activate = None;
        let mut close = None;
        egui::ScrollArea::horizontal().id_salt("datum_tabs_scroll").show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for i in 0..self.docs.len() {
                    let name = self.tab_name(i);
                    let label = if self.dirty(i) { format!("• {name}") } else { name };
                    ui.horizontal(|ui| {
                        let r = ui.selectable_label(i == self.active, label);
                        if r.clicked() {
                            activate = Some(i);
                        }
                        if r.middle_clicked() {
                            close = Some(i);
                        }
                        let x = ui.add(egui::Button::new(egui::RichText::new("×").size(14.0)).frame(false).min_size(egui::vec2(12.0, 0.0)));
                        // No frame while inactive: an outline is the only sign of keyboard focus.
                        if x.has_focus() {
                            ui.painter().rect_stroke(x.rect, 2.0, ui.visuals().selection.stroke, egui::StrokeKind::Inside);
                        }
                        if x.on_hover_text(self.i18n.t("tab-close", "Close the tab")).clicked() {
                            close = Some(i);
                        }
                    });
                }
            });
        });
        if let Some(i) = activate {
            self.activate(i);
        }
        if let Some(i) = close {
            self.close_tab(i);
        }
    }

    /// Whether the model may be left (closed, replaced): asked first if it has changes not saved
    /// — saved, dropped, or kept open.
    fn may_leave(&mut self) -> bool {
        !self.modified() || self.ask_to_save().is_some()
    }

    /// Asks whether to save the changes: `Some(true)` saved (sent to be written), `Some(false)`
    /// dropped, `None` kept open.
    fn ask_to_save(&mut self) -> Option<bool> {
        let file = self.docs[self.active]
            .path
            .as_ref()
            .and_then(|p| p.file_name())
            .map_or_else(|| self.i18n.t("save-changes-new", "the new model").to_string(), |f| f.to_string_lossy().to_string());
        let answer = rfd::MessageDialog::new()
            .set_title("Datum")
            .set_description(self.i18n.f("save-changes", "Save the changes to { $file }?", &[("file", &file)]))
            .set_buttons(rfd::MessageButtons::YesNoCancel)
            .show();
        match answer {
            rfd::MessageDialogResult::Yes => self.save(false).then_some(true),
            rfd::MessageDialogResult::No => Some(false),
            _ => None,
        }
    }

    /// An empty model (New, Ctrl+N): the active tab while it is intact, else a new one (D134).
    fn new_model(&mut self, ctx: &egui::Context) {
        if self.pristine(self.active) {
            self.leave();
            self.set_path(None);
        } else {
            self.new_tab(ctx);
        }
        let params = self.project.as_ref().map_or_else(|| json!({}), |p| json!({"project": p}));
        self.send(Request::Command("new", params));
    }

    /// Closes the model (Close, Ctrl+W): the window shows none. Whether it is gone: the engineer
    /// may keep it.
    fn close(&mut self) -> bool {
        if self.docs[self.active].model.is_none() {
            return true;
        }
        if !self.may_leave() {
            return false;
        }
        self.leave();
        self.set_path(None);
        self.send(Request::Close);
        crate::dock::close(&mut self.dock, crate::dock::Pane::Flat);
        true
    }

    /// Reloads the list of lessons from `self.lessons_dir` for the current UI language.
    fn reload_lessons(&mut self) {
        self.lessons =
            self.lessons_dir.as_deref().map_or_else(Vec::new, |d| crate::lessons::read(&crate::lessons::read_dir_for(d, self.i18n.code())));
    }

    /// The lessons in the folder to start one from; what is wrong with those that cannot be read.
    fn lesson_list(&mut self, ui: &mut egui::Ui, as_menu: bool) {
        if self.lessons.is_empty() {
            let folder = self.lessons_dir.as_deref().map_or_else(String::new, |f| f.display().to_string());
            ui.weak(self.i18n.f("lessons-none", "No lessons in { $path }", &[("path", &folder)]));
            return;
        }
        let mut chosen = None;
        self.lesson_tree(ui, None, as_menu, &mut chosen);
        if let Some(lesson) = chosen {
            self.start_lesson(lesson);
        }
    }

    /// Lessons directly in `prefix`, then its child chapters as submenus (`as_menu`) or folds.
    fn lesson_tree(&self, ui: &mut egui::Ui, prefix: Option<&str>, as_menu: bool, chosen: &mut Option<usize>) {
        for (k, item) in self.lessons.iter().enumerate() {
            if item.group.as_deref() != prefix {
                continue;
            }
            match &item.lesson {
                Ok(l) => {
                    if ui.button(&l.title).on_hover_text(&l.about).clicked() {
                        *chosen = Some(k);
                    }
                }
                Err(why) => {
                    let name = item.path.file_name().map_or_else(String::new, |f| f.to_string_lossy().to_string());
                    ui.colored_label(ui.visuals().warn_fg_color, format!("{name}: {why}"));
                }
            }
        }
        for (name, path) in crate::lessons::subgroups(self.lessons.iter().filter_map(|r| r.group.as_deref()), prefix) {
            if as_menu {
                ui.menu_button(&name, |ui| self.lesson_tree(ui, Some(&path), true, chosen));
            } else {
                egui::CollapsingHeader::new(&name).id_salt(("datum_lesson_group", &path)).show(ui, |ui| {
                    self.lesson_tree(ui, Some(&path), false, chosen);
                });
            }
        }
    }

    /// Prepares the window for the start of a lesson: closes the current model, clears rule/material,
    /// and opens the optional starter model as an unsaved copy.
    fn prepare_lesson_start(&mut self, model_path: Option<PathBuf>) -> bool {
        if !self.close() {
            return false;
        }
        self.docs[self.active].next_rule = None;
        self.docs[self.active].material = None;
        if let Some(path) = model_path {
            self.send(Request::OpenCopy { path, project: self.project.clone() });
        }
        true
    }

    /// Lesson `lesson` from its beginning: no model (or its starter model), no rule chosen.
    fn start_lesson(&mut self, lesson: usize) {
        let model_path = self.lessons.get(lesson).and_then(|item| {
            let rel = item.lesson.as_ref().ok()?.model.as_deref()?;
            Some(item.path.parent()?.join(rel))
        });
        if self.prepare_lesson_start(model_path) {
            self.playing = Some(Playing { lesson, draft: None, step: 0, showing: None, lost: None });
        }
    }

    /// Starts playing an in-memory draft lesson from the editor from its beginning.
    fn start_draft_lesson(&mut self, lesson: crate::lessons::Lesson, base_dir: Option<PathBuf>) {
        let model_path = lesson.model.as_deref().and_then(|rel| base_dir.as_deref().map(|d| d.join(rel)));
        if self.prepare_lesson_start(model_path) {
            self.playing = Some(Playing { lesson: 0, draft: Some(lesson), step: 0, showing: None, lost: None });
        }
    }

    fn active_lesson<'a>(&'a self, p: &'a Playing) -> Option<&'a crate::lessons::Lesson> {
        if let Some(draft) = &p.draft {
            Some(draft)
        } else if let Some(crate::lessons::Read { lesson: Ok(lesson), .. }) = self.lessons.get(p.lesson) {
            Some(lesson)
        } else {
            None
        }
    }

    /// What of the window a lesson's step may ask about (`WINDOW` in `lessons`).
    fn lesson_window(&self) -> Json {
        json!({
            "model": self.docs[self.active].model.is_some(),
            "sketch": self.docs[self.active].sketch.is_some(),
            "tool": self.docs[self.active].sketch.as_ref().map(|sk| format!("{:?}", sk.draft.tool).to_lowercase()),
            "picking": self.docs[self.active].picking.map(|p| format!("{p:?}").to_lowercase()),
            "form": self.docs[self.active].extrusion.is_some(),
            "sheet_rule": self.sheet_rule().is_some(),
            "table": self.docs[self.active].table.as_ref().map(|t| format!("{:?}", t.0).to_lowercase()),
            "project": self.project.is_some(),
            "project_safe": self.project.as_ref().is_some_and(|p| !beside_program(p)),
            "own_materials": self.own_records.0,
            "own_rules": self.own_records.1,
            "selected": self.docs[self.active].sketch.as_ref().map_or_else(Vec::new, |sk| sk.selected.iter().map(|p| format!("{p:?}")).collect::<Vec<_>>()),
            "pattern_menu": matches!(self.docs[self.active].menu, Some(Menu::Pattern { .. })),
            "pattern_picked": matches!(&self.docs[self.active].menu, Some(Menu::Pattern { form, .. }) if !form.cell.is_empty()),
            "saved": self.docs[self.active].path.is_some() && !self.modified(),
        })
    }

    fn step_done(&self, step: &crate::lessons::Step) -> bool {
        // A step to read is done by its button.
        (step.done.window.is_some() || step.done.model.is_some())
            && step.done.window.as_ref().is_none_or(|w| crate::lessons::matches(w, &self.lesson_window()))
            // A form's preview shows in `inspect` what is not made yet.
            && step.done.model.as_ref().is_none_or(|p| self.docs[self.active].model.as_ref().is_some_and(|m| m.preview.is_none() && crate::lessons::matches(p, &m.inspect)))
    }

    /// What move `m` of the hand comes to now; none while its place is not on screen.
    fn aim(&mut self, ctx: &egui::Context, m: &crate::lessons::Move) -> Option<crate::lessons::Aim> {
        use crate::lessons::{Aim, Move};
        match m {
            Move::Point(name) | Move::Click(name) => self.spots.get(name.as_str()).map(|r| Aim::Spot(r.center())),
            Move::Key(name) if name == "enter" => Some(Aim::Keys(egui::Key::Enter, egui::Modifiers::NONE, "Enter".into())),
            Move::Key(name) if name == "escape" => Some(Aim::Keys(egui::Key::Escape, egui::Modifiers::NONE, "Esc".into())),
            Move::Key(name) if name == "select_all" => {
                let k = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::A);
                Some(Aim::Keys(k.logical_key, k.modifiers | egui::Modifiers::CTRL, ctx.format_shortcut(&k)))
            }
            Move::Type(text) => Some(Aim::Text(text.clone())),
            Move::Key(name) => {
                let k = self.keys.get(ACTIONS.iter().find(|a| a.name == name)?.act)?;
                // As a keyboard gives it: Command is Ctrl here.
                let modifiers = if k.modifiers.command { k.modifiers | egui::Modifiers::CTRL } else { k.modifiers };
                Some(Aim::Keys(k.logical_key, modifiers, ctx.format_shortcut(k)))
            }
            Move::Sketch([x, y]) => {
                self.docs[self.active].sketch.as_ref()?;
                let half = self.docs[self.active].sketch_rect.size() * 0.5;
                Some(Aim::Spot(self.docs[self.active].sketch_rect.center() + egui::vec2(x * half.x, -y * half.y)))
            }
            Move::SketchMm(pt) => {
                let rect = self.docs[self.active].sketch_rect;
                let sk = self.docs[self.active].sketch.as_mut()?;
                sk.camera.follow(*pt, f64::from(rect.width()), f64::from(rect.height()));
                let (dx, dy) = sk.camera.offset(*pt, f64::from(rect.height()));
                let spot = rect.center() + egui::vec2(dx as f32, dy as f32);
                rect.contains(spot).then_some(Aim::Spot(spot))
            }
            Move::Curve(kind) => {
                let sk = self.docs[self.active].sketch.as_ref()?;
                let p = sk.placed.as_ref().ok()?;
                let point = |n: &String| p.solved.points.get(n).copied();
                let at = if kind == "line" {
                    // Toward its start: a menu opened here should leave the lesson's card in sight.
                    let l = p.lines.values().find(|l| !l.construction)?;
                    let (a, b) = (point(&l.from)?, point(&l.to)?);
                    [a.x + (b.x - a.x) * 0.3, a.y + (b.y - a.y) * 0.3]
                } else {
                    let c = p.circles.values().find(|c| !c.construction)?;
                    let o = point(&c.center)?;
                    [o.x + 0.5 * c.diameter.value()?, o.y]
                };
                let (dx, dy) = sk.camera.offset(at, f64::from(self.docs[self.active].sketch_rect.height()));
                let spot = self.docs[self.active].sketch_rect.center() + egui::vec2(dx as f32, dy as f32);
                self.docs[self.active].sketch_rect.contains(spot).then_some(Aim::Spot(spot))
            }
            Move::Put { level, element } => Some(Aim::Put(level.clone(), element.clone())),
        }
    }

    /// Captures the current window and session state so a hand preview or step recording can roll back.
    fn take_mark(&mut self) -> Mark {
        let mark = Mark {
            model: self.docs[self.active].model.is_some(),
            sketch: self.docs[self.active].sketch.as_ref().map(|sk| SketchMark {
                feature: sk.feature.clone(),
                selected: sk.selected.clone(),
                draft: sk.draft.clone(),
                camera: sk.camera,
            }),
            menu: self.docs[self.active].menu.clone(),
            picking: self.docs[self.active].picking,
            table: self.docs[self.active].table.as_ref().map(|t| t.0),
            next_rule: self.docs[self.active].next_rule.clone(),
            material: self.docs[self.active].material.clone(),
        };
        if mark.model {
            self.send(Request::Mark);
        }
        mark
    }

    /// Restores the window and session state previously captured by [`take_mark`].
    fn restore_mark(&mut self, ctx: &egui::Context, mark: Mark) {
        egui::Popup::close_all(ctx);
        // Still in the same sketch: it stays open, as the engineer left it.
        let kept = mark.sketch.as_ref().is_some_and(|m| self.docs[self.active].sketch.as_ref().is_some_and(|sk| sk.feature == m.feature));
        if kept {
            self.close_extrusion();
            self.close_revolve();
            self.close_trim();
            self.close_rib();
            self.close_edge_finish();
            self.close_loft();
            self.close_mirror();
            self.close_cut_pattern();
        } else {
            self.leave();
        }
        self.docs[self.active].picking = mark.picking;
        if self.docs[self.active].table.as_ref().map(|t| t.0) != mark.table {
            self.docs[self.active].table = None;
            if let Some(source) = mark.table {
                self.toggle_table(source);
            }
        }
        self.docs[self.active].next_rule = mark.next_rule;
        self.docs[self.active].material = mark.material;
        if mark.model {
            self.send(Request::Back);
            if let Some(m) = mark.sketch {
                match &mut self.docs[self.active].sketch {
                    Some(sk) if kept => {
                        (sk.selected, sk.draft, sk.camera) = (m.selected, m.draft, m.camera);
                        sk.field = None;
                        self.docs[self.active].menu = mark.menu;
                    }
                    _ => self.enter(m.feature),
                }
            }
        } else {
            self.send(Request::Close);
            crate::dock::close(&mut self.dock, crate::dock::Pane::Flat);
        }
    }

    /// Sets the window's hand to the step reached; `back`: only to show it, taking it back after.
    fn start_hand(&mut self, ctx: &egui::Context, back: bool) {
        let Some(p) = &self.playing else { return };
        let Some(lesson) = self.active_lesson(p) else { return };
        let Some(s) = lesson.steps.get(p.step) else { return };
        let moves = s.show.clone();
        let mark = back.then(|| self.take_mark());
        let cursor = ctx.pointer_latest_pos().unwrap_or_else(|| ctx.content_rect().center());
        if let Some(p) = &mut self.playing {
            p.lost = None;
            p.showing = Some(Showing { hand: crate::lessons::Hand::new(moves, cursor), back: mark });
        }
    }

    /// The hand's frame (`raw_input_hook`): its moves take the place of the engineer's input;
    /// Esc stops it.
    fn hand_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        use crate::lessons::Tick;
        use egui::Event;
        let Some(mut showing) = self.playing.as_mut().and_then(|p| p.showing.take()) else { return };
        let stop = raw.events.iter().any(|e| matches!(e, Event::Key { key: egui::Key::Escape, pressed: true, .. }));
        raw.events.retain(|e| {
            !matches!(
                e,
                Event::PointerMoved(_)
                    | Event::MouseMoved(_)
                    | Event::PointerButton { .. }
                    | Event::PointerGone
                    | Event::MouseWheel { .. }
                    | Event::Zoom(_)
                    | Event::Key { .. }
                    | Event::Text(_)
            )
        });
        let tick = if stop {
            Tick::Finished
        } else {
            showing.hand.tick(raw.predicted_dt, self.docs[self.active].busy, |m| self.aim(ctx, m), &mut raw.events)
        };
        match tick {
            Tick::Going => {}
            Tick::Put(level, element) => {
                self.send(Request::Command("put_library", json!({"level": level, "element": element})));
            }
            Tick::Finished => return self.end_hand(ctx, showing, None),
            Tick::Lost(what) => {
                crate::log::write(&format!("a lesson's hand found no place for {what}"));
                return self.end_hand(ctx, showing, Some(what));
            }
        }
        ctx.request_repaint();
        if let Some(p) = &mut self.playing {
            p.showing = Some(showing);
        }
    }

    /// The hand's work over: shown only, the window comes back to where it was.
    fn end_hand(&mut self, ctx: &egui::Context, showing: Showing, lost: Option<String>) {
        if let Some(p) = &mut self.playing {
            p.lost = lost;
        }
        if let Some(mark) = showing.back {
            self.restore_mark(ctx, mark);
        } else {
            egui::Popup::close_all(ctx);
        }
    }

    /// The step reached: past those done, unless a command is on its way and what shows is old,
    /// or the hand is at work.
    fn lesson_step(&self, playing: &Playing, lesson: &crate::lessons::Lesson) -> usize {
        if self.docs[self.active].busy || playing.showing.is_some() {
            return playing.step;
        }
        playing.step + lesson.steps[playing.step.min(lesson.steps.len())..].iter().take_while(|s| self.step_done(s)).count()
    }

    /// The card of the lesson being played, and the mark on where its step is.
    fn lesson_card(&mut self, ctx: &egui::Context) {
        self.spots.insert("view", self.docs[self.active].viewport);
        if let Some(test) = &self.lesson_test {
            paint_hand(ctx, test.hand.cursor, test.hand.pressed.as_deref());
        }
        let Some(playing) = &self.playing else { return };
        let Some(lesson) = self.active_lesson(playing) else { return };
        let (step, total) = (self.lesson_step(playing, lesson), lesson.steps.len());
        let now = lesson.steps.get(step);
        let hand = playing.showing.as_ref().map(|s| (s.hand.cursor, s.hand.pressed.clone()));
        let lost = playing.lost.clone();
        if let Some((at, pressed)) = &hand {
            paint_hand(ctx, *at, pressed.as_deref());
        } else if let Some(rect) = now.and_then(|s| s.at.iter().find_map(|name| self.spots.get(name.as_str()))) {
            let beat = (libm::sin(ctx.input(|i| i.time) * 4.0) * 0.5 + 0.5) as f32;
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("datum_lesson_mark")));
            let stroke = egui::Stroke::new(2.0 + beat, ctx.global_style().visuals.warn_fg_color);
            painter.rect_stroke(rect.expand(2.0 + beat * 2.0), 4.0, stroke, egui::StrokeKind::Outside);
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        }
        let mut open = true;
        let (mut finished, mut read, mut show, mut perform) = (false, false, false, false);
        let window = egui::Window::new(&lesson.title).id(egui::Id::new("datum_lesson")).open(&mut open).collapsible(false).resizable(false);
        window.anchor(egui::Align2::RIGHT_BOTTOM, [-16.0, -16.0]).default_width(340.0).show(ctx, |ui| match now {
            Some(s) => {
                let (n, m) = ((step + 1).to_string(), total.to_string());
                ui.weak(self.i18n.f("lesson-step", "Step { $n } of { $m }", &[("n", &n), ("m", &m)]));
                ui.strong(&s.what);
                // The key in force, not one written in the lesson: keys can be changed (D132).
                let act = s.at.iter().find_map(|name| ACTIONS.iter().find(|a| a.name == name));
                if let Some(k) = act.and_then(|a| self.keys.get(a.act)) {
                    let key = ui.ctx().format_shortcut(k);
                    ui.label(self.i18n.f("lesson-key", "Key: { $key }", &[("key", &key)]));
                }
                if !s.why.is_empty() {
                    ui.separator();
                    ui.weak(&s.why);
                }
                if !s.hint.is_empty() {
                    ui.collapsing(self.i18n.t("lesson-stuck", "Stuck?"), |ui| ui.label(&s.hint));
                }
                if hand.is_some() {
                    ui.strong(self.i18n.t("lesson-showing", "Showing… Esc stops it"));
                } else {
                    if s.own {
                        ui.weak(self.i18n.t("lesson-own", "This choice is yours: the window only shows where."));
                    }
                    if lost.is_some() {
                        ui.colored_label(
                            ui.visuals().error_fg_color,
                            self.i18n.t("lesson-lost", "The place to show is not on screen: something this step needs may be missing."),
                        );
                    }
                    ui.horizontal(|ui| {
                        if s.can_show() {
                            show = ui.button(self.i18n.t("lesson-show", "Show me")).clicked();
                        }
                        if s.can_do() {
                            perform = ui.button(self.i18n.t("lesson-do", "Do it for me")).clicked();
                        }
                        if s.done.window.is_none() && s.done.model.is_none() {
                            read = ui.button(self.i18n.t("lesson-next", "Next")).clicked();
                        }
                    });
                }
            }
            None => {
                ui.strong(self.i18n.t("lesson-finished", "Lesson finished: the model is yours."));
                finished = ui.button(self.i18n.t("ok", "OK")).clicked();
            }
        });
        if !open || finished {
            self.playing = None;
        } else if let Some(p) = &mut self.playing {
            p.step = step + usize::from(read);
            if read {
                p.lost = None;
            }
        }
        if show || perform {
            self.start_hand(ctx, show);
        }
    }

    /// Renders the floating lesson editor window and executes any emitted actions.
    fn show_lesson_editor(&mut self, ctx: &egui::Context) {
        use crate::lesson_editor::EditorAction;
        let rec_moves = self.lesson_record.as_ref().map(|r| r.recorder.moves.len());
        let testing = self.lesson_test.is_some();
        let has_model = self.docs[self.active].model.is_some();
        let save_dir = self.lessons_dir.as_deref().map(|d| crate::lessons::save_dir_for(d, self.i18n.code()));
        let actions =
            self.lesson_editor.show(ctx, &self.i18n, &self.lessons, rec_moves, self.lesson_pick_place, testing, has_model, save_dir.as_deref());
        for action in actions {
            match action {
                EditorAction::Save { group, name, lesson } => {
                    let Some(dir) = save_dir.as_deref() else {
                        self.lesson_editor.set_status(true, self.i18n.t("lesson-editor-no-folder", "Lessons folder is unavailable"));
                        continue;
                    };
                    match crate::lessons::save(dir, group.as_deref(), &name, &lesson) {
                        Ok(path) => {
                            self.reload_lessons();
                            let file = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                            let msg = self.i18n.f("lesson-editor-saved", "Saved: { $file }", &[("file", &file)]);
                            self.lesson_editor.mark_saved(path, msg);
                        }
                        Err(e) => self.lesson_editor.set_status(true, e),
                    }
                }
                EditorAction::Delete(path) => match std::fs::remove_file(&path) {
                    Ok(()) => {
                        self.reload_lessons();
                        let file = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                        self.lesson_editor.reset_new();
                        let msg = self.i18n.f("lesson-editor-deleted", "Deleted: { $file }", &[("file", &file)]);
                        self.lesson_editor.set_status(false, msg);
                    }
                    Err(e) => self.lesson_editor.set_status(true, format!("{}: {e}", path.display())),
                },
                EditorAction::CaptureStartModel { group, name } => {
                    let Some(dir) = save_dir.as_deref() else {
                        self.lesson_editor.set_status(true, self.i18n.t("lesson-editor-no-folder", "Lessons folder is unavailable"));
                        continue;
                    };
                    match crate::lessons::path_for(dir, group.as_deref(), &name) {
                        Ok(lesson_path) => {
                            let base_dir = lesson_path.parent().unwrap_or(dir).to_path_buf();
                            let file = lesson_path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "start.json".into());
                            let rel = format!(".models/{file}");
                            self.send(Request::SaveCopy(base_dir.join(&rel)));
                            let msg = self.i18n.f("lesson-editor-start-captured", "Start model saved: { $file }", &[("file", &file)]);
                            self.lesson_editor.set_start_model(rel, base_dir, msg);
                        }
                        Err(e) => self.lesson_editor.set_status(true, e),
                    }
                }
                EditorAction::StartRecord => {
                    let mark = self.take_mark();
                    let before_win = self.lesson_window();
                    let before_model = self.docs[self.active].model.as_ref().map(|m| m.inspect.clone());
                    self.lesson_record = Some(LessonRecord { mark, before_win, before_model, recorder: crate::lessons::Recorder::new() });
                }
                EditorAction::StopRecord => {
                    if let Some(rec) = self.lesson_record.take() {
                        let after_win = self.lesson_window();
                        let after_model = self.docs[self.active].model.as_ref().map(|m| m.inspect.clone());
                        let recorded = rec.recorder.finish(&rec.before_win, &after_win, rec.before_model.as_ref(), after_model.as_ref());
                        self.lesson_editor.apply_recorded(recorded);
                    }
                }
                EditorAction::RollbackRecord => {
                    if let Some(rec) = self.lesson_record.take() {
                        self.restore_mark(ctx, rec.mark);
                    }
                }
                EditorAction::StartPickPlace => {
                    self.lesson_pick_place = true;
                }
                EditorAction::CancelPickPlace => {
                    self.lesson_pick_place = false;
                }
                EditorAction::RunToStep { lesson, base_dir, target } => {
                    let model_path = lesson.model.as_deref().and_then(|rel| base_dir.as_deref().map(|d| d.join(rel)));
                    if self.prepare_lesson_start(model_path) {
                        let moves: Vec<crate::lessons::Move> = lesson.steps.iter().take(target).flat_map(|s| s.show.iter().cloned()).collect();
                        if moves.is_empty() {
                            let n = (target + 1).to_string();
                            let msg = self.i18n.f("lesson-editor-seek-ready", "Ready for step { $n }", &[("n", &n)]);
                            self.lesson_editor.set_status(false, msg);
                        } else {
                            let cursor = ctx.pointer_latest_pos().unwrap_or_else(|| ctx.content_rect().center());
                            self.lesson_test = Some(StepTest {
                                step: crate::lessons::Step::default(),
                                hand: crate::lessons::Hand::new(moves, cursor),
                                back: None,
                                seek_to: Some(target + 1),
                            });
                        }
                    }
                }
                EditorAction::TestStep(step) => {
                    let mark = self.take_mark();
                    let cursor = ctx.pointer_latest_pos().unwrap_or_else(|| ctx.content_rect().center());
                    let moves = step.show.clone();
                    self.lesson_test = Some(StepTest { step, hand: crate::lessons::Hand::new(moves, cursor), back: Some(mark), seek_to: None });
                }
                EditorAction::RunFromStart { lesson, base_dir } => {
                    self.start_draft_lesson(lesson, base_dir);
                }
            }
        }
    }

    /// Drives a single-step test run from the lesson editor, reports whether `done` matched, and rolls back.
    fn test_hand_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        use crate::lessons::Tick;
        use egui::Event;
        let Some(mut test) = self.lesson_test.take() else { return };
        let stop = raw.events.iter().any(|e| matches!(e, Event::Key { key: egui::Key::Escape, pressed: true, .. }));
        raw.events.retain(|e| {
            !matches!(
                e,
                Event::PointerMoved(_)
                    | Event::MouseMoved(_)
                    | Event::PointerButton { .. }
                    | Event::PointerGone
                    | Event::MouseWheel { .. }
                    | Event::Zoom(_)
                    | Event::Key { .. }
                    | Event::Text(_)
            )
        });
        let tick =
            if stop { Tick::Finished } else { test.hand.tick(raw.predicted_dt, self.docs[self.active].busy, |m| self.aim(ctx, m), &mut raw.events) };
        match tick {
            Tick::Going => {
                ctx.request_repaint();
                self.lesson_test = Some(test);
            }
            Tick::Put(level, element) => {
                self.send(Request::Command("put_library", json!({"level": level, "element": element})));
                ctx.request_repaint();
                self.lesson_test = Some(test);
            }
            Tick::Finished => {
                if !stop {
                    if let Some(n) = test.seek_to {
                        let n = n.to_string();
                        let msg = self.i18n.f("lesson-editor-seek-ready", "Ready for step { $n }", &[("n", &n)]);
                        self.lesson_editor.set_status(false, msg);
                    } else if test.step.done.is_empty() {
                        self.lesson_editor.set_status(false, self.i18n.t("lesson-editor-test-read-only", "Step played (read-only)"));
                    } else if self.step_done(&test.step) {
                        self.lesson_editor.set_status(false, self.i18n.t("lesson-editor-test-passed", "Step passed: done matched"));
                    } else {
                        self.lesson_editor.set_status(true, self.i18n.t("lesson-editor-test-failed", "Step did not match done"));
                    }
                }
                if let Some(back) = test.back {
                    self.restore_mark(ctx, back);
                } else {
                    egui::Popup::close_all(ctx);
                }
            }
            Tick::Lost(what) => {
                let msg = self.i18n.f("lesson-editor-test-lost", "Place not found: { $what }", &[("what", &what)]);
                self.lesson_editor.set_status(true, msg);
                if let Some(back) = test.back {
                    self.restore_mark(ctx, back);
                } else {
                    egui::Popup::close_all(ctx);
                }
            }
        }
    }

    /// Captures a single click on any UI spot to add it to the lesson editor's highlight list
    /// without triggering the clicked action (clicks on `menu.*` still open the menu so items inside
    /// can be picked).
    fn pick_place_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if !self.lesson_pick_place {
            return;
        }
        if raw.events.iter().any(|e| matches!(e, egui::Event::Key { key: egui::Key::Escape, pressed: true, .. })) {
            self.lesson_pick_place = false;
            raw.events.retain(|e| !matches!(e, egui::Event::Key { key: egui::Key::Escape, .. }));
            return;
        }
        let editor_rect = self.lesson_editor.rect;
        let picked = raw.events.iter().find_map(|e| match e {
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. }
                if !editor_rect.is_some_and(|r| r.contains(*pos)) =>
            {
                crate::lessons::pick_spot(&self.spots, *pos).filter(|name| !name.starts_with("menu."))
            }
            _ => None,
        });
        if let Some(name) = picked {
            self.lesson_editor.add_highlight(name);
            self.lesson_pick_place = false;
            raw.events.retain(|e| !matches!(e, egui::Event::PointerButton { button: egui::PointerButton::Primary, .. }));
            egui::Popup::close_all(ctx);
        }
    }

    /// Captures user input into the active lesson step recorder (ignoring clicks/typing inside the
    /// editor window, suppressing localized characters from shortcut presses, recording sketch clicks
    /// in pan/zoom-independent millimetres, and auto-selecting form text before typing).
    fn record_input(&mut self, ctx: &egui::Context, raw: &egui::RawInput) {
        use crate::lessons::Move;
        if self.lesson_record.is_none() || self.lesson_test.is_some() || self.playing.as_ref().is_some_and(|p| p.showing.is_some()) {
            return;
        }
        let editor_rect = self.lesson_editor.rect;
        let editor_focus = self.lesson_editor.has_focus;
        let wants_text = ctx.egui_wants_keyboard_input() && !editor_focus;
        let in_sketch_field = self.docs[self.active].sketch.as_ref().is_some_and(|sk| sk.field.is_some());
        let last_is_type_or_select = self
            .lesson_record
            .as_ref()
            .and_then(|r| r.recorder.moves.last())
            .is_some_and(|m| matches!(m, Move::Type(_)) || matches!(m, Move::Key(k) if k == "select_all"));
        let mut recorded_moves: Vec<Move> = Vec::new();
        let mut key_consumed_text = false;
        for event in &raw.events {
            match event {
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. } => {
                    if editor_rect.is_some_and(|r| r.contains(*pos)) {
                        continue;
                    }
                    match crate::lessons::pick_spot(&self.spots, *pos) {
                        Some(name) if name != "view" => recorded_moves.push(Move::Click(name.to_string())),
                        spot => {
                            let rect = self.docs[self.active].sketch_rect;
                            if let Some(sk) = &self.docs[self.active].sketch
                                && rect.contains(*pos)
                            {
                                let curve = if sk.draft.tool == crate::draw::Tool::Select { self.hit_first_sketch_curve(*pos) } else { None };
                                if let Some(kind) = curve {
                                    recorded_moves.push(Move::Curve(kind.to_string()));
                                } else {
                                    let d = *pos - rect.center();
                                    let h = f64::from(rect.height());
                                    let pt = sk.camera.at(f64::from(d.x), f64::from(d.y), h);
                                    let snapped = if libm::hypot(pt[0], pt[1]) / sk.camera.per_pixel(h) <= 10.0 {
                                        [0.0, 0.0]
                                    } else {
                                        [(pt[0] * 10.0).round() / 10.0, (pt[1] * 10.0).round() / 10.0]
                                    };
                                    recorded_moves.push(Move::SketchMm(snapped));
                                }
                            } else if spot == Some("view") {
                                // Picking a sketch plane in 3D: Enter always chooses XY regardless of 3D camera orbit.
                                if self.docs[self.active].picking == Some(Purpose::Sketch) {
                                    recorded_moves.push(Move::Key("enter".to_string()));
                                } else {
                                    recorded_moves.push(Move::Click("view".to_string()));
                                }
                            }
                        }
                    }
                }
                egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. } => {
                    if editor_focus {
                        continue;
                    }
                    if let Some(name) = crate::lessons::match_key(*key, *modifiers, wants_text, |k, m| self.action_for_key(k, m)) {
                        if !matches!(name.as_str(), "enter" | "escape" | "select_all") {
                            key_consumed_text = true;
                        }
                        recorded_moves.push(Move::Key(name));
                    }
                }
                egui::Event::Text(text) => {
                    if editor_focus || key_consumed_text || !(wants_text || in_sketch_field) {
                        continue;
                    }
                    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                    if !clean.is_empty() {
                        // In a form text field (e.g. extrusion depth), replace the default value instead of appending to it.
                        let already_typing = last_is_type_or_select
                            || recorded_moves.last().is_some_and(|m| matches!(m, Move::Type(_)) || matches!(m, Move::Key(k) if k == "select_all"));
                        if wants_text && !in_sketch_field && !already_typing {
                            recorded_moves.push(Move::Key("select_all".to_string()));
                        }
                        recorded_moves.push(Move::Type(clean));
                    }
                }
                _ => {}
            }
        }
        if let Some(rec) = &mut self.lesson_record {
            for m in recorded_moves {
                rec.recorder.push(m);
            }
        }
    }

    fn action_for_key(&self, key: egui::Key, modifiers: egui::Modifiers) -> Option<&'static str> {
        let cmd = modifiers.command || modifiers.ctrl;
        ACTIONS.iter().find_map(|a| {
            if !self.available(a) {
                return None;
            }
            let k = self.keys.get(a.act)?;
            let k_cmd = k.modifiers.command || k.modifiers.ctrl;
            if k.logical_key == key && k_cmd == cmd && k.modifiers.shift == modifiers.shift && k.modifiers.alt == modifiers.alt {
                Some(a.name)
            } else {
                None
            }
        })
    }

    fn hit_first_sketch_curve(&self, pos: egui::Pos2) -> Option<&'static str> {
        let sk = self.docs[self.active].sketch.as_ref()?;
        let p = sk.placed.as_ref().ok()?;
        let rect = self.docs[self.active].sketch_rect;
        let h = f64::from(rect.height());
        let to_screen = |pt: [f64; 2]| {
            let (dx, dy) = sk.camera.offset(pt, h);
            rect.center() + egui::vec2(dx as f32, dy as f32)
        };
        let line = p.lines.values().find(|l| !l.construction).and_then(|l| {
            let a = p.solved.points.get(&l.from)?;
            let b = p.solved.points.get(&l.to)?;
            Some((to_screen([a.x, a.y]), to_screen([b.x, b.y])))
        });
        let circle = p.circles.values().find(|c| !c.construction).and_then(|c| {
            let o = p.solved.points.get(&c.center)?;
            let r = 0.5 * c.diameter.value()?;
            let c_px = to_screen([o.x, o.y]);
            let rim_px = to_screen([o.x + r, o.y]);
            Some((c_px, (rim_px - c_px).length()))
        });
        crate::lessons::hit_curve(pos, line, circle, 12.0)
    }

    fn part_library_focused(&self, ctx: &egui::Context) -> bool {
        self.selected_part.as_ref().is_some_and(|(_, id)| ctx.memory(|memory| memory.has_focus(*id)))
    }

    fn part_library(&mut self, ui: &mut egui::Ui) {
        ui.heading(self.i18n.t("library-part", "Parts"));
        if let Some(error) = &self.part_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let mut place = None;
        let mut edit = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            for (i, entry) in self.stamps.iter().enumerate() {
                let name = match &entry.group {
                    Some(group) => format!("{group}/{}", entry.name()),
                    None => entry.name().to_string(),
                };
                ui.horizontal(|ui| {
                    let mut picture = None;
                    let is_stamp = entry.element.get("forming").is_some();
                    let sense = if is_stamp { egui::Sense::click_and_drag() } else { egui::Sense::click() };
                    if is_stamp {
                        let [w, h] = StampPreview::THUMBNAIL_SIZE;
                        let (rect, response) = ui.allocate_exact_size(egui::vec2(w as f32, h as f32), sense);
                        picture = Some(response);
                        if ui.is_rect_visible(rect) {
                            let thumbnail = self.stamp_thumbnails.entry(i).or_insert_with(|| {
                                let part = datum_model::library::part_definition(&entry.element).ok()?;
                                let value = part.forming_preview().ok()?;
                                let mut preview = StampPreview::new(&value, &mut MeshCache::default())?;
                                preview.restore(&entry.element["thumbnail"]);
                                Some(preview.thumbnail(ui.ctx()))
                            });
                            if let Some(image) = thumbnail {
                                StampPreview::paint(ui, rect, image);
                            }
                        }
                        let label = self.i18n.t("library-edit", "Edit element…");
                        if crate::icons::button(ui, crate::icons::Icon::Edit, label, label, true).clicked() {
                            edit = Some(Keep::of(entry));
                        }
                    }
                    let selected = entry.file.as_ref().is_some_and(|path| self.selected_part.as_ref().is_some_and(|(p, _)| p == path));
                    let row = ui
                        .add(egui::Button::selectable(selected, name).sense(sense))
                        .on_hover_text(entry.element["description"].as_str().unwrap_or_default());
                    let inputs = std::iter::once(&row).chain(picture.as_ref());
                    if is_stamp {
                        let hint = self.i18n.t("stamp-placement-start", "Drag onto a sheet or double-click, then tap the sheet");
                        if let Some(picture) = &picture {
                            picture.clone().on_hover_text(hint);
                        }
                        if let Some(drag) = inputs.clone().find_map(|response| {
                            if response.drag_started_by(egui::PointerButton::Primary) {
                                Some(true)
                            } else if response.double_clicked_by(egui::PointerButton::Primary) {
                                Some(false)
                            } else {
                                None
                            }
                        }) {
                            place = Some((entry.element.clone(), drag));
                        }
                    }
                    if inputs.clone().any(egui::Response::clicked)
                        && let Some(path) = &entry.file
                    {
                        row.request_focus();
                        self.selected_part = Some((path.clone(), row.id));
                        self.part_error = None;
                    }
                });
            }
        });
        if let Some((entry, drag)) = place {
            self.start_stamp_placement(entry, drag);
        }
        if let Some(mut edit) = edit {
            self.cancel_stamp_placement();
            edit.refresh_stamp_preview();
            self.keeping = Some(edit);
        }
        if self.removing_part.is_none()
            && self.part_library_focused(ui.ctx())
            && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Delete))
        {
            self.removing_part = self.selected_part.as_ref().map(|(path, _)| path.clone());
        }
        if let Some(path) = self.removing_part.clone() {
            let Some(entry) = self.stamps.iter().find(|entry| entry.file.as_ref() == Some(&path)) else {
                self.removing_part = None;
                return;
            };
            let prompt = self.i18n.f("stamp-delete-prompt", "Delete the library part ‘{ $name }’?", &[("name", entry.name())]);
            if let Some(remove) = confirm_library_part(ui.ctx(), "delete_part", &self.i18n, &prompt, self.i18n.t("stamp-delete", "Delete"), &path) {
                self.removing_part = None;
                if remove {
                    match datum_model::library::remove_entry(entry) {
                        Ok(_) => self.reload_library(),
                        Err(error) => self.part_error = Some(error),
                    }
                }
            }
        }
    }

    /// The library palette (D117): every sketch element with its outline, name and where it comes
    /// from, in its group's fold (D259); a double click places one (asking its parameters, then
    /// its sockets), a drag onto the sketch puts its first anchor where it is let go.
    fn palette(&mut self, ui: &mut egui::Ui) {
        ui.heading(self.i18n.t("pane-library", "Library"));
        ui.add(egui::TextEdit::singleline(&mut self.library_filter).hint_text(self.i18n.t("search", "Search")));
        ui.weak(self.i18n.t("library-hint", "Double-click to place · drag onto the sketch"));
        let current = self.docs[self.active]
            .sketch
            .as_ref()
            .filter(|s| s.draft.tool == Tool::Template)
            .and_then(|s| s.draft.template.as_ref())
            .map(|t| t["name"].clone());
        let filter = self.library_filter.trim().to_lowercase();
        let mut chosen = None;
        let mut edit = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            self.palette_tree(ui, None, &filter, current.as_ref(), &mut chosen, &mut edit);
        });
        // While dragged, the element's name follows the pointer.
        if let (Some(t), Some(pos)) = (egui::DragAndDrop::payload::<Json>(ui.ctx()), ui.input(|i| i.pointer.latest_pos())) {
            egui::Area::new(egui::Id::new("datum_library_drag")).fixed_pos(pos + egui::vec2(12.0, 12.0)).order(egui::Order::Tooltip).show(
                ui.ctx(),
                |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| ui.label(t["name"].as_str().unwrap_or_default()));
                },
            );
        }
        if let (Some(t), Some(sk)) = (chosen, &mut self.docs[self.active].sketch) {
            sk.draft.choose(t);
            sk.field = None;
        }
        if edit.is_some() {
            self.keeping = edit;
        }
    }

    /// The palette of group `prefix` (none: the level's top): its own elements as the list has
    /// them, then its groups by name, each in a fold; filtered, a group of matches is open.
    fn palette_tree(
        &self,
        ui: &mut egui::Ui,
        prefix: Option<&str>,
        filter: &str,
        current: Option<&Json>,
        chosen: &mut Option<Json>,
        edit: &mut Option<Keep>,
    ) {
        for item in self.library.iter().filter(|i| i.entry.group.as_deref() == prefix) {
            self.palette_row(ui, item, filter, current, chosen, edit);
        }
        for (name, path) in self.subgroups(prefix) {
            if !self.group_shown(&path, filter) {
                continue;
            }
            egui::CollapsingHeader::new(&name).id_salt(("datum_library_group", &path)).default_open(!filter.is_empty()).show(ui, |ui| {
                self.palette_tree(ui, Some(&path), filter, current, chosen, edit);
            });
        }
    }

    /// One element of the palette: its outline, name and where it comes from, placed by a double
    /// click or dragged onto the sketch.
    fn palette_row(
        &self,
        ui: &mut egui::Ui,
        item: &crate::templates::Item,
        filter: &str,
        current: Option<&Json>,
        chosen: &mut Option<Json>,
        edit: &mut Option<Keep>,
    ) {
        if !Self::shown(item, filter) {
            return;
        }
        let e = &item.entry.element;
        let (name, description) = (item.entry.name(), e["description"].as_str().unwrap_or_default());
        let (rect, r) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 52.0), egui::Sense::click_and_drag());
        r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
        let visuals = ui.visuals();
        if current == Some(&e["name"]) {
            ui.painter().rect_filled(rect, 4.0, visuals.selection.bg_fill);
        } else if r.hovered() {
            ui.painter().rect_filled(rect, 4.0, visuals.widgets.hovered.weak_bg_fill);
        }
        let thumb = egui::Rect::from_min_size(rect.min + egui::vec2(4.0, 4.0), egui::vec2(44.0, 44.0));
        paint_outline(ui.painter(), thumb, &item.outline, visuals.text_color());
        let text = rect.min + egui::vec2(56.0, 8.0);
        ui.painter().text(text, egui::Align2::LEFT_TOP, name, egui::FontId::proportional(14.0), visuals.strong_text_color());
        // Two of a name in one group: which file each is.
        let twin = self.library.iter().filter(|o| o.entry.name() == name && o.entry.group == item.entry.group).count() > 1;
        let file = item.entry.file.as_ref().and_then(|f| f.file_name()).map(|f| f.to_string_lossy().to_string()).filter(|_| twin);
        let from = match file {
            Some(f) => format!("{} · {f}", crate::templates::source(&item.entry, &self.i18n)),
            None => crate::templates::source(&item.entry, &self.i18n).to_string(),
        };
        ui.painter().text(text + egui::vec2(0.0, 20.0), egui::Align2::LEFT_TOP, from, egui::FontId::proportional(11.0), visuals.weak_text_color());
        let r = if description.is_empty() { r } else { r.on_hover_text(description) };
        r.context_menu(|ui| {
            if ui.button(self.i18n.t("library-edit", "Edit element…")).clicked() {
                *edit = Some(Keep::of(&item.entry));
                ui.close();
            }
        });
        if r.double_clicked() {
            *chosen = Some(e.clone());
        }
        if r.drag_started() {
            egui::DragAndDrop::set_payload(ui.ctx(), e.clone());
        }
    }

    /// The groups directly in `prefix` (none: the level's top), by name: the name shown and the
    /// group's path.
    fn subgroups(&self, prefix: Option<&str>) -> Vec<(String, String)> {
        crate::lessons::subgroups(self.library.iter().filter_map(|i| i.entry.group.as_deref()), prefix)
    }

    /// Whether group `path` or a group below it holds an element the filter lets through.
    fn group_shown(&self, path: &str, filter: &str) -> bool {
        let inside = |g: &str| g == path || g.strip_prefix(path).is_some_and(|r| r.starts_with('/'));
        self.library.iter().any(|i| i.entry.group.as_deref().is_some_and(inside) && Self::shown(i, filter))
    }

    /// Whether element `item` passes the palette's filter: its name or description holds it.
    fn shown(item: &crate::templates::Item, filter: &str) -> bool {
        let name = item.entry.name();
        let description = item.entry.element["description"].as_str().unwrap_or_default();
        filter.is_empty() || name.to_lowercase().contains(filter) || description.to_lowercase().contains(filter)
    }

    /// The dialog keeping a selection in the library: its name, description and the order its
    /// parameters are asked in; saved where the engineer chooses, the library's folder first.
    fn keep(&mut self, ctx: &egui::Context) {
        if self.keeping.is_none() {
            return;
        }
        let project = self.current_project();
        let Some(k) = &mut self.keeping else { return };
        let (mut save, mut close, mut presets) = (false, false, false);
        let stamp = k.element.get("forming").is_some();
        let title = if stamp { self.i18n.t("keep-stamp", "Save stamp to library") } else { self.i18n.t("keep-title", "To library") };
        egui::Window::new(title).collapsible(false).resizable(false).show(ctx, |ui| {
            egui::Grid::new("datum_keep").num_columns(2).show(ui, |ui| {
                for (key, label) in [("name", self.i18n.t("table-name", "Name")), ("description", self.i18n.t("table-description", "Description"))] {
                    ui.label(label);
                    let mut text = k.element[key].as_str().unwrap_or_default().to_string();
                    if ui.add_enabled(!(stamp && key == "name" && k.file.is_some()), egui::TextEdit::singleline(&mut text)).changed() {
                        k.element[key] = json!(text);
                    }
                    ui.end_row();
                }
            });
            let mut finish = |ui: &mut egui::Ui, error: Option<&str>| {
                if let Some(e) = error {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
                ui.horizontal(|ui| {
                    let label = if stamp { self.i18n.t("save", "Save") } else { self.i18n.t("keep-save", "Save…") };
                    save = ui.button(label).clicked();
                    close = ui.button(self.i18n.t("cancel", "Cancel")).clicked();
                });
            };
            if stamp {
                stamp_dimensions(ui, k, &self.i18n);
                presets = keep_presets(ui, &k.element, &self.i18n);
                ui.label(self.i18n.t("stamp-preview-sheet", "Reference sheet · thickness 0.5 mm"));
                if let Some(preview) = &mut k.preview {
                    preview.show(ui);
                    ui.weak(self.i18n.t("stamp-preview-orbit", "Drag to rotate · scroll to zoom"));
                } else {
                    ui.weak(self.i18n.t("stamp-preview-unavailable", "Preview unavailable"));
                }
                finish(ui, k.error.as_deref());
                return;
            }
            // Where the element is put: the engineer's choice of its points (D98).
            let anchors = datum_model::library::anchors(&k.element);
            egui::Grid::new("datum_keep_anchors").num_columns(3).show(ui, |ui| {
                for (i, label, hint) in [
                    (
                        0,
                        self.i18n.t("keep-insertion", "Insertion point"),
                        self.i18n.t("keep-insertion-hint", "The point of the element that goes where the first click is"),
                    ),
                    (
                        1,
                        self.i18n.t("keep-second", "Second point"),
                        self.i18n.t(
                            "keep-second-hint",
                            "Only for an element put by two clicks: a rectangle by its corners, or a section between two points of a chain",
                        ),
                    ),
                ] {
                    ui.label(label).on_hover_text(hint);
                    ui.strong(anchors.get(i).map_or("—", String::as_str));
                    ui.horizontal(|ui| {
                        let hint = self.i18n.t("keep-pick-hint", "Click a point of the selection in the sketch");
                        if !k.of_library
                            && ui
                                .add_enabled(i <= anchors.len(), egui::Button::new(self.i18n.t("keep-pick", "Pick")).selected(k.picking == Some(i)))
                                .on_hover_text(hint)
                                .clicked()
                        {
                            k.picking = if k.picking == Some(i) { None } else { Some(i) };
                        }
                        if i == 1
                            && anchors.len() > 1
                            && crate::icons::button(
                                ui,
                                crate::icons::Icon::Remove,
                                self.i18n.t("keep-no-second", "No second point"),
                                self.i18n.t("keep-no-second-hint", "No second point: the element is moved as it is"),
                                true,
                            )
                            .clicked()
                        {
                            k.anchor(1, None);
                        }
                    });
                    ui.end_row();
                }
            });
            if k.picking.is_some() {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    self.i18n.t("keep-picking", "Click a point of the selection in the sketch · Esc cancels"),
                );
            }
            if anchors.len() > 1 {
                let mut fit = k.element["fit"].as_str().unwrap_or("stretch").to_string();
                let stretch = self.i18n.t("keep-stretch", "Stretch along the axes to the second point (a rectangle by its corners)");
                ui.radio_value(&mut fit, "stretch".into(), stretch);
                let align = self.i18n.t("keep-align", "Turn toward the second point (a section between two points of a chain)");
                ui.radio_value(&mut fit, "align".into(), align);
                k.element["fit"] = json!(fit);
            }
            // The dimensions: a tick makes one a question of the element, under the name beside it.
            use datum_model::library::{dimensions, parameter_names, parametrize, rename_parameter, unparametrize};
            let dims = dimensions(&k.element);
            if dims.is_empty() {
                ui.weak(self.i18n.t("keep-no-dims", "The selection has no dimensions: the element goes in as it is."));
            } else {
                ui.label(self.i18n.t("keep-dims", "Dimensions — ticked ones are asked when the element is placed:"));
            }
            let names = parameter_names(&k.element).unwrap_or_default();
            let mut change: Option<Result<(), String>> = None;
            egui::Grid::new("datum_keep_dims").num_columns(3).show(ui, |ui| {
                for d in &dims {
                    let asked = d.value.as_str().map(str::trim).filter(|t| names.iter().any(|n| n == t)).map(str::to_string);
                    let mut on = asked.is_some();
                    let given = d.value.is_number() || asked.is_some();
                    if ui.add_enabled(given, egui::Checkbox::new(&mut on, &d.label)).changed() {
                        change = Some(match &asked {
                            Some(n) => unparametrize(&mut k.element, n),
                            None => {
                                let free = (1..).map(|i| format!("d{i}")).find(|n| !names.contains(n)).unwrap_or_default();
                                parametrize(&mut k.element, &d.label, &free)
                            }
                        });
                    }
                    match &asked {
                        Some(n) => {
                            let text = k.naming.entry(d.label.clone()).or_insert_with(|| n.clone());
                            if ui.add(egui::TextEdit::singleline(text).desired_width(90.0)).changed() {
                                match rename_parameter(&mut k.element, n, text.trim()) {
                                    Ok(()) => change = Some(Ok(())),
                                    Err(e) => k.error = Some(e),
                                }
                            }
                        }
                        None => {
                            k.naming.remove(&d.label);
                            ui.label("");
                        }
                    }
                    // The value: a parameter's own, a number or an expression as given.
                    let value = asked
                        .as_ref()
                        .and_then(|n| k.element["parameters"].as_array()?.iter().find(|p| p["name"] == n.as_str()).map(|p| p["value"].clone()));
                    ui.weak(crate::dims::text_of(value.as_ref().unwrap_or(&d.value)));
                    ui.end_row();
                }
            });
            match change {
                Some(Ok(())) => k.error = None,
                Some(Err(e)) => k.error = Some(e),
                None => {}
            }
            // Constraints reaching out of the selection: asked to be completed when placing (D116).
            let links = k.element["links"].as_array().cloned().unwrap_or_default();
            if !links.is_empty() {
                ui.label(self.i18n.t("keep-links", "Constraints to what is outside — ticked ones are completed by a click when placing:"));
                for (i, l) in links.iter().enumerate() {
                    let mut names = Vec::new();
                    datum_model::visit_names(&mut l["constraint"].clone(), &mut |n| names.push(n.clone()));
                    let label = self.i18n.f(
                        "keep-link",
                        "{ $type } { $names } (? a { $kind })",
                        &[
                            ("type", l["constraint"]["type"].as_str().unwrap_or_default()),
                            ("names", &names.join(" ")),
                            ("kind", l["kind"].as_str().unwrap_or_default()),
                        ],
                    );
                    let mut on = !k.unlinked.contains(&i);
                    if ui.checkbox(&mut on, label).changed() {
                        if on {
                            k.unlinked.remove(&i);
                        } else {
                            k.unlinked.insert(i);
                        }
                    }
                }
            }
            if let Some(list) = k.element.get_mut("parameters").and_then(Json::as_array_mut) {
                ui.label(self.i18n.t("keep-order", "Asked in this order:"));
                let mut up = None;
                for (i, p) in list.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if crate::icons::button(
                            ui,
                            crate::icons::Icon::Up,
                            self.i18n.t("keep-up", "Up"),
                            self.i18n.t("keep-up-hint", "Ask it earlier"),
                            i > 0,
                        )
                        .clicked()
                        {
                            up = Some(i);
                        }
                        ui.label(format!("{} = {}", p["name"].as_str().unwrap_or_default(), crate::dims::text_of(&p["value"])));
                    });
                }
                if let Some(i) = up {
                    list.swap(i - 1, i);
                }
            }
            // The presets, edited in the table window (D176).
            presets = keep_presets(ui, &k.element, &self.i18n);
            if parameter_names(&k.element).unwrap_or_default().is_empty() {
                ui.weak(self.i18n.t("keep-no-presets", "Presets need parameters: tick dimensions above."));
            }
            finish(ui, k.error.as_deref());
        });
        let replace = k.replacing.clone().filter(|path| {
            let name = k.element["name"].as_str().unwrap_or_default();
            let prompt = self.i18n.f("stamp-replace-prompt", "Replace the library part ‘{ $name }’?", &[("name", name)]);
            let result = confirm_library_part(ctx, "replace_part", &self.i18n, &prompt, self.i18n.t("stamp-replace", "Replace"), path);
            if result.is_some() {
                k.replacing = None;
            }
            result == Some(true)
        });
        if stamp && (save || replace.is_some()) {
            use datum_model::library;
            let lib = library::load("part", project.as_deref());
            let name = k.element["name"].as_str().unwrap_or_default().trim();
            let existing = match &k.file {
                Some(path) => lib.entries.iter().find(|entry| entry.file.as_ref() == Some(path)),
                None => lib.get_in(None, name),
            };
            if k.file.is_some() && existing.is_none() {
                k.error = Some(self.i18n.t("library-part-changed", "The library entry has changed. Select it again.").to_string());
            } else if replace.is_none()
                && let Some(entry) = existing
            {
                if let Some(path) = &entry.file {
                    k.replacing = Some(path.clone());
                    k.error = None;
                    ctx.request_repaint();
                } else {
                    k.error = Some(self.i18n.f("stamp-name-taken", "A part named { $name } already exists", &[("name", name)]));
                }
            } else {
                let saved = (|| {
                    if k.preview.is_none() {
                        library::part_definition(&k.element)?.forming_preview().map_err(|e| e.to_string())?;
                    }
                    if let Some(preview) = &k.preview {
                        k.element["thumbnail"] = preview.pose().map_err(|e| e.to_string())?;
                    }
                    if let Some(path) = replace {
                        if existing.and_then(|e| e.file.as_ref()) != Some(&path) {
                            return Err(self.i18n.t("library-part-changed", "The library entry has changed. Select it again.").to_string());
                        }
                        library::check("part", &k.element)?;
                        library::write(&path, &k.element)?;
                        Ok(path)
                    } else {
                        library::save("part", &k.element, None, None, project.as_deref(), &lib)
                    }
                })();
                match saved {
                    Ok(path) => {
                        let thumbnail = k.preview.as_ref().map(|preview| preview.thumbnail(ctx));
                        close = true;
                        self.reload_library();
                        if let Some(i) = self.stamps.iter().position(|entry| entry.file.as_ref() == Some(&path)) {
                            self.stamp_thumbnails.insert(i, thumbnail);
                        }
                        crate::dock::open(&mut self.dock, crate::dock::Pane::Library);
                    }
                    Err(e) => k.error = Some(e),
                }
            }
        } else if save {
            let mut element = k.element.clone();
            if let Some(links) = element.get_mut("links").and_then(Json::as_array_mut) {
                let mut i = 0;
                links.retain(|_| {
                    i += 1;
                    !k.unlinked.contains(&(i - 1))
                });
                if links.is_empty()
                    && let Some(o) = element.as_object_mut()
                {
                    o.remove("links");
                }
            }
            let name = element["name"].as_str().unwrap_or_default().to_string();
            let folder = k
                .file
                .as_ref()
                .and_then(|f| f.parent().map(PathBuf::from))
                .or_else(|| kept_in(project.as_deref(), "library").map(|l| l.join("sketch")));
            let file_name = k
                .file
                .as_ref()
                .and_then(|f| f.file_name())
                .map_or_else(|| datum_model::library::file_name(&name), |f| f.to_string_lossy().to_string());
            let mut dialog = rfd::FileDialog::new().add_filter(self.i18n.t("keep-filter", "Datum element"), &["json"]).set_file_name(file_name);
            if let Some(f) = folder.filter(|f| std::fs::create_dir_all(f).is_ok()) {
                dialog = dialog.set_directory(f);
            }
            let written = datum_model::library::check("sketch", &element).and_then(|()| match dialog.save_file() {
                Some(path) => {
                    // A file named otherwise in the dialog names the element: the palette shows
                    // what the folder does.
                    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    if !stem.is_empty() && datum_model::library::file_name(&name) != datum_model::library::file_name(&stem) {
                        element["name"] = json!(stem);
                    }
                    serde_json::to_string_pretty(&element)
                        .map_err(|e| e.to_string())
                        .and_then(|t| std::fs::write(&path, t).map_err(|e| format!("{}: {e}", path.display())))
                        .and_then(|()| datum_model::library::drop_moved(k.file.as_deref(), &path))
                        .map(|()| true)
                }
                None => Ok(false),
            });
            match written {
                Ok(true) => {
                    close = true;
                    self.reload_library();
                }
                Ok(false) => {}
                Err(e) => k.error = Some(e),
            }
        }
        if close {
            self.keeping = None;
        }
        if presets {
            self.toggle_table(crate::table::Source::Presets);
        }
    }

    fn send(&mut self, r: Request) {
        self.send_to(self.active, r);
    }

    /// Sends a command to document `i`'s session: its own worker answers, not the active tab's.
    fn send_to(&mut self, i: usize, mut r: Request) {
        if i == self.active
            && let Some(rec) = &mut self.lesson_record
            && let Request::Command("put_library", params) = &r
            && let (Some(level), Some(element)) = (params.get("level").and_then(Json::as_str), params.get("element"))
        {
            rec.recorder.record_put(level, element.clone());
        }
        if let Some(component) = &self.docs[i].forming_owner
            && let Request::Command("edit_sketch" | "edit_metadata", params) = &mut r
        {
            params["component"] = json!(component);
        }
        let _ = self.docs[i].requests.send(r);
        self.docs[i].busy = true;
    }

    /// Starts editing sketch feature `name`, once the model brings its context.
    fn enter(&mut self, name: String) {
        self.enter_sketch(name, None);
    }

    fn enter_sketch(&mut self, name: String, component: Option<String>) {
        self.close_extrusion();
        self.close_edge_finish();
        self.close_loft();
        self.docs[self.active].picking = None;
        let request = match &component {
            Some(component) => Request::EditingForming { component: component.clone(), sketch: name.clone() },
            None => Request::Editing(Some(name.clone())),
        };
        let d = &mut self.docs[self.active];
        d.metadata = None;
        d.menu = None;
        d.sketch = None;
        d.forming_owner = component;
        d.entering = Some(name);
        self.send(request);
    }

    fn leave(&mut self) {
        self.close_bend();
        self.close_extrusion();
        self.close_revolve();
        self.close_trim();
        self.close_rib();
        self.close_edge_finish();
        self.close_loft();
        self.close_mirror();
        self.close_cut_pattern();
        self.docs[self.active].metadata = None;
        self.docs[self.active].menu = None;
        if let Some(sk) = &self.docs[self.active].sketch {
            self.modes = sk.modes;
        }
        if self.docs[self.active].sketch.is_some() || self.docs[self.active].entering.is_some() {
            self.docs[self.active].sketch = None;
            self.docs[self.active].entering = None;
            self.docs[self.active].forming_owner = None;
            let _ = self.docs[self.active].requests.send(Request::Editing(None));
        }
    }

    /// A new sketch feature from `fields` (its plane or face), edited at once.
    /// S, as in Inventor: a sketch on an origin plane or a plane face, to be clicked; XY is
    /// picked from the start, Enter or a right click takes it.
    fn start_sketch(&mut self) {
        self.pick(Purpose::Sketch);
    }

    /// The line selected in the open sketch, if that is all that is selected.
    fn selected_line(&self) -> Option<PlaneLine> {
        let sk = self.sketch_in_3d()?;
        let [crate::sketch::Pick::Curve(name)] = sk.selected.as_slice() else { return None };
        let ends = line_ends(sk.placed.as_ref().ok()?, name)?;
        Some(PlaneLine { sketch: sk.feature.clone(), line: name.clone(), ends })
    }

    /// Starts picking a plane or a face for `purpose`, or stops if already picking for it.
    fn pick(&mut self, purpose: Purpose) {
        self.close_edge_finish();
        self.docs[self.active].picking = if self.docs[self.active].picking == Some(purpose) { None } else { Some(purpose) };
        self.docs[self.active].under = None;
    }

    fn new_sketch(&mut self, mut fields: Json) {
        let taken: Vec<&str> = self.docs[self.active]
            .model
            .as_ref()
            .map(|m| m.inspect["features"].as_array().into_iter().flatten().filter_map(|f| f["name"].as_str()).collect())
            .unwrap_or_default();
        let name = (1..).map(|k| format!("sketch{k}")).find(|n| !taken.contains(&n.as_str())).unwrap_or_default();
        fields["name"] = json!(name);
        fields["op"] = json!("sketch");
        fields["sketch"] = json!({"points": {}});
        self.send(Request::Command("add", fields));
        self.enter(name);
    }

    /// Brings the sketch being edited up to the model just received, or starts one asked for.
    fn sync_sketch(&mut self, i: usize) {
        let active = i == self.active;
        let d = &mut self.docs[i];
        let Some(m) = &d.model else { return };
        let features = m.inspect["features"].as_array().map_or(&[][..], Vec::as_slice);
        let feature = |name: &str| features.iter().find(|f| f["name"] == name);
        let wanted = d.sketch.as_ref().map(|s| s.feature.clone()).or_else(|| d.entering.clone());
        let Some(name) = wanted else { return };
        let (exists, context) = if let Some(owner) = &d.forming_owner {
            let exists = feature(owner).is_some_and(|f| ["section", "boundary"].iter().any(|role| f["part"]["forming"][*role] == name));
            let context = m.forming_edit.as_ref().filter(|(component, edit)| component == owner && edit.feature["name"] == name).map(|(_, edit)| {
                (Context { id: edit.id, inputs: edit.inputs.clone(), sources: edit.sources.clone() }, edit.feature.clone(), edit.params.clone())
            });
            (exists, context)
        } else {
            let feature = feature(&name);
            let context = m.editing.as_ref().filter(|(n, _)| *n == name).zip(feature).map(|((_, context), feature)| {
                let params = m.inspect["parameters"]
                    .as_object()
                    .map(|p| p.iter().filter_map(|(n, v)| Some((n.clone(), v["value"].as_f64()?))).collect())
                    .unwrap_or_default();
                let mut fields = feature.clone();
                if !fields["flat"].is_null()
                    && let Some(k) = m.feature_values.get(&name).and_then(|v| v.sketch()).and_then(|s| s.k_factor)
                {
                    fields["k_factor"] = json!(k);
                }
                (context.clone(), fields, params)
            });
            (feature.is_some(), context)
        };
        match context {
            Some((context, json, params)) => match &mut d.sketch {
                Some(s) => {
                    s.refresh(context, json, params);
                    s.draft.fillet_presets = self.fillet_presets.clone();
                    s.draft.chamfer_presets = self.chamfer_presets.clone();
                }
                None => {
                    let scene =
                        m.scene.bounds.filter(|_| d.forming_owner.is_none()).map(|(lo, hi)| (m.scene.anchor(), (hi - lo).dot(hi - lo).sqrt() * 0.5));
                    let mut sk = SketchEdit::new(name, context, json, params, scene);
                    sk.modes = self.modes;
                    // On the blank: in the flat pattern pane, framing the blank (there).
                    if sk.on_blank() {
                        d.flat.chosen = sk.json["inputs"][0].as_str().map(String::from);
                        d.blank_fitted = false;
                        if active {
                            crate::dock::open(&mut self.dock, crate::dock::Pane::Flat);
                        }
                    }
                    sk.draft.fillet_presets = self.fillet_presets.clone();
                    sk.draft.chamfer_presets = self.chamfer_presets.clone();
                    d.sketch = Some(sk);
                    if active {
                        // Its section under the part's, the library beside the 3D view (D163).
                        self.side_bar.visible = true;
                        crate::dock::open(&mut self.dock, crate::dock::Pane::Library);
                    }
                    d.entering = None;
                }
            },
            // Still on its way, or gone (undone, or the model replaced).
            None if exists && d.sketch.is_none() => {}
            _ => {
                if active {
                    self.leave();
                } else {
                    // The tab is not shown: its own sketch goes, the window's forms are left alone.
                    d.sketch = None;
                    d.entering = None;
                    d.forming_owner = None;
                    let _ = d.requests.send(Request::Editing(None));
                }
            }
        }
    }

    /// The menu and the toolbar in one row (the bar takes the whole width): the menu is narrow,
    /// the model gets the height.
    fn top_row(&mut self, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            self.menu(ui);
            ui.separator();
            self.toolbar(ui);
        });
    }

    /// The toolbar beside the menu; a `.json` dropped on the window opens.
    fn toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if let Ok(n) = self.update.try_recv() {
                self.newer = Some(n);
            }
            if let Some((version, url)) = &self.newer {
                ui.hyperlink_to(self.i18n.f("update-out", "Datum { $version } is out", &[("version", version)]), url)
                    .on_hover_text(self.i18n.t("update-hint", "Its page: what is new, and the download"));
                ui.separator();
            }
            use crate::icons::button;
            for (act, icon) in [(Act::Undo, Icon::Undo), (Act::Redo, Icon::Redo)] {
                let a = act.action();
                if button(ui, icon, self.i18n.label(act), &self.keys.hint(ui.ctx(), &self.i18n, act), self.available(a)).clicked() {
                    self.run(ui, act);
                }
            }
            ui.separator();
            // Icons, as undo and redo: the name and what it does on hover.
            for (act, icon) in [
                (Act::NewSketch, Icon::NewSketch),
                (Act::Extrude, Icon::Extrude),
                (Act::Revolve, Icon::Revolve),
                (Act::Loft, Icon::Loft),
                (Act::EdgeFinish, Icon::Fillet),
                (Act::Group, Icon::Group),
                (Act::MirrorPart, Icon::Mirror),
                (Act::Pattern, Icon::Pattern),
                (Act::FlatPane, Icon::Flat),
                (Act::WorkPlane, Icon::WorkPlane),
                (Act::WorkAxis, Icon::WorkAxis),
                (Act::LookAt, Icon::LookAt),
                (Act::Measure, Icon::Measure),
            ] {
                if act == Act::Measure {
                    ui.separator();
                }
                if act == Act::Group && self.docs[self.active].sketch.is_some() {
                    continue;
                }
                let hint = if act == Act::Group {
                    format!(
                        "{}\n{}",
                        self.keys.labelled(ui.ctx(), &self.i18n, act),
                        self.i18n.t("feature-group-about", "Ctrl-click features or edges in their selection mode, then group them.")
                    )
                } else if act == Act::Pattern && self.docs[self.active].sketch.is_none() {
                    format!(
                        "{}\n{}",
                        self.keys.labelled(ui.ctx(), &self.i18n, act),
                        self.i18n.t(
                            "part-pattern-about",
                            "Select sheet-metal operations to repeat. Set the count and spacing along the flat pattern axes."
                        ),
                    )
                } else {
                    format!("{}\n{}", self.i18n.label(act), self.keys.hint(ui.ctx(), &self.i18n, act))
                };
                let (on, enabled) = (self.checked(act), self.available(act.action()));
                let r = crate::icons::tile(ui, self.i18n.label(act), &hint, on, enabled, |p, c, colour| crate::icons::paint(p, c, icon, colour));
                self.spots.insert(act.action().name, r.rect);
                if r.clicked() {
                    self.run(ui, act);
                }
            }
            ui.separator();
            self.material_and_rule(ui);
            self.selection_mode_menu(ui);
        });
        let dropped = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).find(|p| p.extension().is_some_and(|e| e == "json")));
        if let Some(p) = dropped {
            self.open_path(ui.ctx(), p);
        }
    }

    /// The active part (D169): the variant's, else the one last clicked in 3D.
    fn active_part(&self) -> Option<String> {
        let m = self.docs[self.active].model.as_ref()?;
        match m.inspect["level"].as_str() {
            Some(level) => m.inspect["levels"].as_array()?.iter().find(|l| l["name"] == level)?["part"].as_str().map(String::from),
            None => self.docs[self.active].part.clone(),
        }
    }

    /// The rule a new part would take: the one chosen while no part is active, if it is a part's.
    fn part_rule(&self) -> Option<String> {
        self.next_rule_of("part")
    }

    /// The same, if it is a sheet's: what E on an open chain makes sheet metal by.
    fn sheet_rule(&self) -> Option<String> {
        self.next_rule_of("sheet")
    }

    fn next_rule_of(&self, kind: &str) -> Option<String> {
        let rule = self.docs[self.active].next_rule.as_ref()?;
        self.rules.iter().any(|r| r["name"] == *rule && r["kind"] == kind).then(|| rule.clone())
    }

    fn toolbar_rule(&self, part: Option<&str>) -> Option<&str> {
        let Some(part) = part else { return self.docs[self.active].next_rule.as_deref() };
        let inspect = &self.docs[self.active].model.as_ref()?.inspect;
        let row = if let Some(level) = inspect["level"].as_str() {
            inspect["levels"].as_array()?.iter().find(|l| l["name"] == level)
        } else {
            inspect["parts"].as_array()?.iter().find(|r| r["part"] == part)
        };
        row?.get("rule")?.as_str()
    }

    /// The current sheet rule in the top toolbar, including when a sheet part is selected.
    fn loft_toolbar_rule(&self) -> Option<String> {
        let part = self.active_part();
        let rule = self.toolbar_rule(part.as_deref())?;
        self.rules.iter().any(|r| r["name"] == rule && r["kind"] == "sheet").then(|| rule.to_string())
    }

    fn selection_mode_menu(&mut self, ui: &mut egui::Ui) {
        let d = &mut self.docs[self.active];
        let label = |mode| match mode {
            SelectionMode::Elements => self.i18n.t("selection-mode-elements", "Elements"),
            SelectionMode::Bodies => self.i18n.t("selection-mode-bodies", "Bodies"),
            SelectionMode::Edges => self.i18n.t("selection-mode-edges", "Edges"),
            SelectionMode::Auxiliary => self.i18n.t("selection-mode-auxiliary", "Auxiliary geometry"),
        };
        let before = d.selection_mode;
        ui.add_enabled_ui(d.model.is_some() && d.sketch.is_none(), |ui| {
            egui::ComboBox::from_id_salt("model-selection-mode")
                .selected_text(label(before))
                .show_ui(ui, |ui| {
                    for mode in [SelectionMode::Elements, SelectionMode::Bodies, SelectionMode::Edges, SelectionMode::Auxiliary] {
                        ui.selectable_value(&mut d.selection_mode, mode, label(mode));
                    }
                })
                .response
                .on_hover_text(self.i18n.t("selection-mode-label", "Selection mode"));
        });
        if d.selection_mode != before {
            d.model_selection.clear();
            if d.selection_mode == SelectionMode::Edges
                && let (Some(model), Some(group)) = (&d.model, &d.tree.selected)
                && let Some((body, edges)) = model.edge_group(group)
            {
                d.model_selection
                    .extend(edges.filter(|id| model.edge_segments(body, *id).is_some()).map(|id| ModelSelection::Edge(body.to_owned(), id)));
            }
        }
    }

    /// The toolbar's material and rule of the active part, or of the next new part.
    fn material_and_rule(&mut self, ui: &mut egui::Ui) {
        let part = self.active_part();
        let enabled = self.docs[self.active].model.is_some();
        let features = self.docs[self.active].model.iter().flat_map(|m| m.inspect["features"].as_array().into_iter().flatten());
        // The kind a part's rules must be of: its first feature's; any, for a new part.
        let kind = part.as_ref().map(|p| {
            if features.clone().any(|f| f["name"] == *p && matches!(f["op"].as_str(), Some("sheet" | "plate" | "loft" | "rolled"))) {
                "sheet"
            } else {
                "part"
            }
        });
        // The variant's own rule (or the nearest up its chain) while one is active, else the part's.
        let rule = self.toolbar_rule(part.as_deref()).map(String::from);
        let record = rule.as_ref().and_then(|n| self.rules.iter().find(|r| r["name"] == *n));
        let material = record
            .and_then(|r| r["material"].as_str())
            .map(String::from)
            .or_else(|| self.docs[self.active].material.iter().find(|(p, _)| *p == part).map(|(_, m)| m.clone()));
        let mut apply: Option<Option<String>> = None;
        let mut pick_material: Option<Option<String>> = None;
        ui.add_enabled_ui(enabled, |ui| {
            ui.label(self.i18n.t("toolbar-material", "Material"));
            let material_box = egui::ComboBox::from_id_salt("datum_toolbar_material")
                .selected_text(material.as_deref().unwrap_or("—"))
                .show_ui(ui, |ui| {
                    if ui.selectable_label(material.is_none(), "—").clicked() {
                        pick_material = Some(None);
                    }
                    let mut sheet_material = false;
                    for name in self.materials.iter().filter_map(|e| e["name"].as_str()) {
                        let mut r = ui.selectable_label(material.as_deref() == Some(name), name);
                        if !sheet_material && !rules_of(&self.rules, Some(name), Some("sheet")).is_empty() {
                            sheet_material = true;
                            self.spots.insert("toolbar.material.sheet", r.rect);
                        }
                        if rules_of(&self.rules, Some(name), kind).is_empty() {
                            r = r.on_hover_text(self.i18n.t("toolbar-no-rules", "No rules of this material: add one in the View menu, Rules"));
                        }
                        if r.clicked() {
                            pick_material = Some(Some(name.to_string()));
                        }
                    }
                })
                .response;
            self.spots.insert("toolbar.material", material_box.rect);
            material_box.on_hover_text(self.i18n.t("toolbar-material-hint", "The active part's material; with no part, for the next new one"));
            ui.label(self.i18n.t("toolbar-rule", "Rule"));
            let rules = material.as_deref().map_or_else(Vec::new, |m| rules_of(&self.rules, Some(m), kind));
            let r = egui::ComboBox::from_id_salt("datum_toolbar_rule").selected_text(rule.as_deref().unwrap_or("—")).show_ui(ui, |ui| {
                if ui.selectable_label(rule.is_none(), "—").clicked() {
                    apply = Some(None);
                }
                let mut sheet_rule = false;
                for name in &rules {
                    let r = ui.selectable_label(rule.as_deref() == Some(name), *name);
                    if !sheet_rule && self.rules.iter().any(|e| e["name"] == *name && e["kind"] == "sheet") {
                        sheet_rule = true;
                        self.spots.insert("toolbar.rule.sheet", r.rect);
                    }
                    if r.clicked() {
                        apply = Some(Some(name.to_string()));
                    }
                }
            });
            self.spots.insert("toolbar.rule", r.response.rect);
            r.response.on_hover_text(self.i18n.t(
                "toolbar-rule-hint",
                "The active part's rule: material, and for a sheet its thickness and bend radius; with no part, for the next new one (E)",
            ));
        });
        if let Some(chosen) = pick_material {
            // The first rule of the material; none: the material alone is shown.
            apply = Some(chosen.as_deref().and_then(|m| rules_of(&self.rules, Some(m), kind).first().map(|r| r.to_string())));
            self.docs[self.active].material = chosen.map(|m| (part.clone(), m));
        }
        if let Some(rule) = apply {
            match part {
                Some(body) => self.send(Request::Command("set_part", json!({"body": body, "rule": rule}))),
                None => self.docs[self.active].next_rule = rule,
            }
        }
    }

    /// Takes the models every document's worker sent: each is applied to its own document, and
    /// what the window shows follows the active one.
    fn receive(&mut self) {
        for i in 0..self.docs.len() {
            while let Ok(m) = self.docs[i].models.try_recv() {
                self.took(i, m);
            }
        }
    }

    /// Applies model `m` sent by the worker of document `i`.
    fn took(&mut self, i: usize, mut m: Model) {
        let active = i == self.active;
        if active && let Some((stamp, preview)) = m.stamp.take() {
            self.keeping = Some(Keep { preview, ..Keep::new(stamp) });
        }
        {
            let d = &mut self.docs[i];
            d.busy = false;
            // Fitted when it arrives, not when asked for: until then the view holds the last model.
            // Again when it becomes empty or stops being so: a new model, its first sketch.
            let empty = |m: &Model| m.scene.bounds.is_none();
            d.fitted &= !m.opened && d.model.as_ref().map(empty) == Some(empty(&m));
            d.geometry = m.geometry.clone();
            if let Some(p) = m.inspect["parameters"].as_object() {
                d.edits = p.iter().map(|(n, v)| (n.clone(), definition(&v["definition"]))).collect();
            }
            if m.opened || m.closed {
                d.model_selection.clear();
                d.selection_mode = SelectionMode::default();
            } else {
                d.model_selection.retain(|selection| match selection {
                    ModelSelection::Element(name) => m.feature_values.contains_key(name),
                    ModelSelection::Body(name) => m.bodies.contains(name),
                    ModelSelection::Edge(name, id) => m.edge_segments(name, *id).is_some(),
                    ModelSelection::Origin(_) => true,
                    ModelSelection::CylinderFace(body, face) => m.cylinder_axis(body, *face).is_some(),
                    ModelSelection::Axis(name) => matches!(m.feature_values.get(name).map(AsRef::as_ref), Some(datum_ops::Value::Axis(_))),
                    ModelSelection::Plane(name) => {
                        m.inspect["features"].as_array().into_iter().flatten().any(|f| f["name"] == *name && f["status"]["plane"].is_object())
                    }
                });
            }
            d.offsets = offsets(&m.inspect);
        }
        // A save that failed while closing the window: it stays open, the error shown.
        if self.quitting == Some(true) && m.error.is_some() {
            self.quitting = None;
        }
        // Library records were written in this rebuild: the tables read them again.
        if m.records {
            self.reload_library();
            self.reload_library_records();
            if let (Some((_, editor)), Some(why)) = (&mut self.docs[i].table, &m.error) {
                editor.error = Some(why.clone());
            }
        }
        if active && m.opened {
            self.reload_library();
            self.reload_library_records();
            let sheet = m.inspect["features"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|f| matches!(f["op"].as_str(), Some("sheet" | "plate" | "rolled" | "loft")));
            if sheet && self.stamps.iter().any(|entry| entry.element.get("forming").is_some()) {
                crate::dock::open(&mut self.dock, crate::dock::Pane::Library);
            }
        }
        if self.docs[i].part.as_ref().is_some_and(|p| !m.inspect["parts"].as_array().into_iter().flatten().any(|r| r["part"] == *p)) {
            self.docs[i].part = None;
        }
        {
            let d = &mut self.docs[i];
            if d.model.as_ref().is_none_or(|old| !Arc::ptr_eq(&old.edge_base, &m.edge_base)) {
                d.edge_hover = None;
            }
        }
        if active && let Some(applied) = m.edge_applied {
            self.edge_finish_applied(applied);
        }
        // The file this rebuild opened or saved: its state now, for the next Open to compare.
        if let Some(p) = &m.wrote {
            self.docs[i].file_state = file_stamp(p);
        }
        if let Some(form) = &mut self.docs[i].flange
            && let Some((group, path)) = &mut form.path
        {
            *path = m.flange_path(group);
        }
        self.docs[i].model = if m.closed { None } else { Some(m) };
        self.sync_sketch(i);
    }

    /// The base and its parts (D152, D169): the root makes every part; each part a list of the
    /// base and its variants, one chosen for the product; a click works in it; a new variant is
    /// named here.
    fn levels_panel(&mut self, ui: &mut egui::Ui) {
        let mut go: Option<Option<String>> = None;
        let mut choose: Option<(String, Option<String>)> = None;
        let mut show: Option<(String, bool)> = None;
        let mut remove: Option<String> = None;
        let mut clicked_part: Option<Option<String>> = None;
        let mut set_cmd: Option<(&str, String)> = None;
        let mut add: Option<(Option<String>, String, String)> = None;
        let active: Option<String>;
        {
            let d = &mut self.docs[self.active];
            let Some(m) = &d.model else { return };
            active = m.inspect["level"].as_str().map(String::from);
            // Depth first: a variant, then those below it.
            let levels: Vec<LevelRow> = m.inspect["levels"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|l| {
                    let s = |k: &str| l[k].as_str().map(String::from);
                    (s("name").unwrap_or_default(), s("parent"), l["depth"].as_u64().unwrap_or(0) as usize, s("part"), s("error"))
                })
                .collect();
            let base = self
                .i18n
                .t("set-base-hint", "The base: every part as the root makes it, the product shown whole; a change here reaches every variant")
                .to_string();
            if ui.selectable_label(active.is_none() && d.part.is_none(), self.i18n.t("set-base", "Base")).on_hover_text(base).clicked() {
                go = Some(None);
                clicked_part = Some(None);
            }
            // The product's variants (D169): each part's variant and what is hidden, by name.
            let current = m.inspect["set"].as_str();
            ui.horizontal(|ui| {
                ui.label(self.i18n.t("set", "Set"))
                    .on_hover_text(self.i18n.t("set-hint", "A product variant: the variant of each part and the parts hidden, switched at once"));
                egui::ComboBox::from_id_salt("datum_set").selected_text(current.unwrap_or("—")).show_ui(ui, |ui| {
                    for n in m.inspect["sets"].as_array().into_iter().flatten().filter_map(Json::as_str) {
                        if ui.selectable_label(current == Some(n), n).clicked() {
                            set_cmd = Some(("apply_set", n.to_string()));
                        }
                    }
                    ui.separator();
                    if ui
                        .button(self.i18n.t("set-save-as", "Save as set…"))
                        .on_hover_text(self.i18n.t("set-save-as-hint", "The product as it is now, under a name"))
                        .clicked()
                    {
                        let taken: Vec<&str> = m.inspect["sets"].as_array().into_iter().flatten().filter_map(Json::as_str).collect();
                        d.new_set = (1..).map(|k| format!("Set {k}")).find(|n| !taken.contains(&n.as_str()));
                    }
                });
                if let Some(c) = current
                    && crate::icons::button(
                        ui,
                        crate::icons::Icon::Remove,
                        self.i18n.t("set-remove", "Remove set"),
                        &self.i18n.f("set-remove-hint", "Remove set `{ $name }`: the product stays as it is", &[("name", c)]),
                        true,
                    )
                    .clicked()
                {
                    set_cmd = Some(("remove_set", c.to_string()));
                }
            });
            if let Some(name) = &mut d.new_set {
                ui.horizontal(|ui| {
                    ui.label(self.i18n.t("set-new", "New set:"));
                    let r = ui.add(egui::TextEdit::singleline(name).desired_width(120.0));
                    r.request_focus();
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if (ui.button(self.i18n.t("save", "Save")).clicked() || enter) && !name.trim().is_empty() {
                        set_cmd = Some(("save_set", name.trim().to_string()));
                    }
                    if ui.button(self.i18n.t("cancel", "Cancel")).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        set_cmd = Some(("", String::new()));
                    }
                });
            }
            for p in m.inspect["parts"].as_array().into_iter().flatten() {
                let (Some(part), Some(name)) = (p["part"].as_str(), p["name"].as_str()) else { continue };
                let chosen = p["chosen"].as_str().map(String::from);
                let family: Vec<_> = levels.iter().filter(|l| l.3.as_deref() == Some(part)).collect();
                // Worked in: a variant of it, or in the base, the part clicked (the toolbar's material and rule are its).
                let here = match &active {
                    Some(a) => family.iter().any(|l| &l.0 == a),
                    None => d.part.as_deref() == Some(part),
                };
                ui.horizontal(|ui| {
                    let mut visible = p["visible"].as_bool().unwrap_or(true);
                    if ui
                        .checkbox(&mut visible, "")
                        .on_hover_text(self.i18n.t("part-visible-hint", "Shown in the product: in the base, and faint around another part"))
                        .changed()
                    {
                        show = Some((part.to_string(), visible));
                    }
                    if ui
                        .selectable_label(here, name)
                        .on_hover_text(self.i18n.t("part-work-hint", "Work in this part, in the variant chosen beside it"))
                        .clicked()
                    {
                        go = Some(chosen.clone());
                        clicked_part = Some(Some(part.to_string()));
                    }
                    egui::ComboBox::from_id_salt(("datum_part", part)).selected_text(chosen.clone().unwrap_or_else(|| "base".into())).show_ui(
                        ui,
                        |ui| {
                            if ui.selectable_label(chosen.is_none(), self.i18n.t("variant-none", "base")).clicked() {
                                choose = Some((part.to_string(), None));
                                go = Some(None);
                            }
                            for (n, _, d, _, err) in &family {
                                let r = ui.selectable_label(chosen.as_ref() == Some(n), format!("{}{n}", "   ".repeat(*d + 1)));
                                let r = match err {
                                    Some(e) => r.on_hover_text(e),
                                    None => r,
                                };
                                if r.clicked() {
                                    choose = Some((part.to_string(), Some(n.clone())));
                                    go = Some(Some(n.clone()));
                                }
                            }
                            ui.separator();
                            let below = chosen.clone().unwrap_or_else(|| self.i18n.t("variant-none", "base").to_string());
                            if ui
                                .button(self.i18n.t("variant-new", "+ New variant"))
                                .on_hover_text(self.i18n.f(
                                    "variant-new-hint",
                                    "Below { $below }: it differs only where you change it",
                                    &[("below", &below)],
                                ))
                                .clicked()
                            {
                                d.new_level = Some((chosen.clone(), part.to_string(), fresh(&levels, "Variant")));
                            }
                        },
                    );
                    if here
                        && let Some(a) = &active
                        && crate::icons::button(
                            ui,
                            crate::icons::Icon::Remove,
                            self.i18n.t("variant-remove", "Remove"),
                            &self.i18n.f("variant-remove-hint", "Remove `{ $name }` (if nothing is below it)", &[("name", a)]),
                            true,
                        )
                        .clicked()
                    {
                        remove = Some(a.clone());
                    }
                });
                for (n, _, _, _, err) in &family {
                    if let Some(e) = err {
                        crate::icons::marked(ui, Icon::Failed, ui.visuals().error_fg_color, &format!("{n}: {e}"));
                    }
                }
            }
            // The surroundings (D247): shown and hidden as parts, kept in sets; not worked in.
            let environment = m.inspect["environment"].as_array().map_or(&[][..], Vec::as_slice);
            if !environment.is_empty() {
                ui.label(egui::RichText::new(self.i18n.t("section-environment", "Surroundings")).weak());
            }
            for p in environment {
                let (Some(part), Some(name), Some(of)) = (p["part"].as_str(), p["name"].as_str(), p["of"].as_str()) else { continue };
                ui.horizontal(|ui| {
                    let mut visible = p["visible"].as_bool().unwrap_or(true);
                    if ui.checkbox(&mut visible, "").on_hover_text(self.i18n.t("environment-visible-hint", "Shown in the model")).changed() {
                        show = Some((part.to_string(), visible));
                    }
                    ui.label(name).on_hover_text(self.i18n.f("environment-hint", "The same part turned: { $of }", &[("of", of)]));
                    ui.label(egui::RichText::new(of).weak());
                });
            }
            if let Some((parent, part, name)) = &mut d.new_level {
                ui.horizontal(|ui| {
                    ui.label(self.i18n.f(
                        "variant-of",
                        "New variant of { $parent }:",
                        &[("parent", parent.as_deref().unwrap_or_else(|| self.i18n.t("variant-none", "base")))],
                    ));
                    let r = ui.add(egui::TextEdit::singleline(name).desired_width(120.0));
                    r.request_focus();
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if (ui.button(self.i18n.t("create", "Create")).clicked() || enter) && !name.trim().is_empty() {
                        add = Some((parent.clone(), part.clone(), name.trim().to_string()));
                    }
                    if ui.button(self.i18n.t("cancel", "Cancel")).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        add = Some((None, String::new(), String::new()));
                    }
                });
            }
        }
        if let Some((parent, part, name)) = add {
            self.docs[self.active].new_level = None;
            // A new variant is the one its part shows in the product.
            if !name.is_empty() {
                self.send(Request::Command("add_level", json!({"name": name, "parent": parent, "part": part})));
                self.send(Request::Command("choose", json!({ "level": name })));
            }
        }
        if let Some((command, name)) = set_cmd {
            if command == "save_set" || command.is_empty() {
                self.docs[self.active].new_set = None;
            }
            if !command.is_empty() {
                self.send(Request::Command(command, json!({ "name": name })));
            }
        }
        if let Some((part, level)) = choose {
            self.send(Request::Command("choose", json!({ "level": level, "part": part })));
        }
        if let Some((part, visible)) = show {
            self.send(Request::Command("show", json!({ "part": part, "visible": visible })));
        }
        if let Some(p) = clicked_part {
            self.docs[self.active].part = p;
        }
        if let Some(level) = go
            && level != active
        {
            self.send(Request::Command("activate", json!({ "level": level })));
        }
        if let Some(level) = remove {
            self.send(Request::Command("remove_level", json!({ "name": level })));
        }
    }

    /// The side bar (D162, D163): the model's state, then the sections of the set its icon chose,
    /// one under another, each as tall as what it holds; the sketch's only while one is edited.
    fn side(&mut self, ui: &mut egui::Ui) {
        use crate::sidebar::{HEADER, Section, header};
        self.status(ui);
        ui.separator();
        let list: Vec<Section> =
            self.side_bar.container.sections().iter().copied().filter(|s| *s != Section::Sketch || self.docs[self.active].sketch.is_some()).collect();
        for (k, s) in list.iter().enumerate() {
            let hint = match s {
                Section::Parts => self.i18n.t("levels-hint", LEVELS),
                Section::Parameters => self.i18n.t("formulas-hint", FORMULAS),
                _ => "",
            };
            if header(ui, s.title(&self.i18n), self.side_bar.is_open(*s), hint) {
                self.side_bar.toggle(*s);
            }
            if !self.side_bar.is_open(*s) {
                continue;
            }
            // As tall as it is, leaving room for the titles below: a long one scrolls.
            let room = (ui.available_height() - HEADER * (list.len() - k - 1) as f32).max(HEADER);
            egui::ScrollArea::vertical().id_salt(("datum_section", *s)).auto_shrink([false, true]).max_height(room).show(ui, |ui| match s {
                Section::Parts => {
                    let editing = self.docs[self.active].sketch.is_some();
                    ui.add_enabled_ui(!editing, |ui| self.levels_panel(ui))
                        .response
                        .on_disabled_hover_text(self.i18n.t("levels-sketch-first", "Done with the sketch first"));
                }
                Section::Parameters => self.parameters_section(ui),
                Section::Features => self.features_section(ui),
                Section::Sketch => self.sketch_section(ui),
            });
        }
    }

    /// The activity bar (D162): an icon for each set of sections; clicked, the side bar shows it,
    /// or hides if it shows it already. The bar dragged to the other half of the window takes the
    /// side bar there; its menu (a right click) moves or hides it (D168).
    fn activity(&mut self, ui: &mut egui::Ui) {
        use crate::sidebar::Container;
        // Under the icons: they take clicks, the bar drags.
        let bar = ui.interact(ui.max_rect(), ui.id().with("datum_activity_bar"), egui::Sense::click_and_drag());
        let mut menus = vec![bar.clone()];
        ui.add_space(6.0);
        for c in Container::ALL {
            let (rect, r) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 40.0), egui::Sense::click());
            menus.push(r.clone());
            let on = self.side_bar.visible && self.side_bar.container == c;
            let visuals = ui.visuals();
            let colour = if on || r.hovered() { visuals.strong_text_color() } else { visuals.weak_text_color() };
            crate::sidebar::icon(ui.painter(), rect.center(), c, colour);
            if on {
                // The mark of the set shown, at the edge toward the side bar.
                let x = if self.side_bar.right { rect.left() + 1.0 } else { rect.right() - 1.0 };
                ui.painter().vline(x, rect.y_range(), egui::Stroke::new(2.0, visuals.strong_text_color()));
            }
            if r.on_hover_text(c.title(&self.i18n)).clicked() {
                self.side_bar.click(c);
            }
        }
        // Dragged: the edge it would go to, marked; let go, it goes there.
        let screen = ui.ctx().content_rect();
        let right = ui.ctx().pointer_latest_pos().map(|p| p.x > screen.center().x);
        if bar.dragged()
            && let Some(right) = right
        {
            let band = if right {
                egui::Rect::from_min_max(egui::pos2(screen.right() - 60.0, screen.top()), screen.right_bottom())
            } else {
                egui::Rect::from_min_max(screen.left_top(), egui::pos2(screen.left() + 60.0, screen.bottom()))
            };
            let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("datum_side_drop")));
            painter.rect_filled(band, 0.0, ui.visuals().selection.bg_fill.gamma_multiply(0.5));
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        }
        if bar.drag_stopped()
            && let Some(right) = right
        {
            self.side_bar.right = right;
        }
        for r in menus {
            r.context_menu(|ui| {
                self.item(ui, Act::SideBarRight, false);
                self.item(ui, Act::SideBar, false);
            });
        }
    }

    /// The model's state over the side bar: the version, the journal of actions, the last error
    /// and what the last commands changed beyond what they asked.
    fn status(&mut self, ui: &mut egui::Ui) {
        let Some(m) = &self.docs[self.active].model else {
            ui.label(if self.docs[self.active].busy { self.i18n.t("opening", "Opening…") } else { self.i18n.t("no-model", "No model open.") });
            if !self.docs[self.active].busy {
                let key = |act| self.keys.get(act).map_or_else(String::new, |k| ui.ctx().format_shortcut(k));
                ui.weak(self.i18n.f(
                    "no-model-start",
                    "Start in the File menu: New ({ $new }) or Open ({ $open }); then S begins a sketch.",
                    &[("new", &key(Act::New)), ("open", &key(Act::Open))],
                ));
                ui.separator();
                self.lesson_list(ui, false);
            }
            return;
        };
        ui.weak(self.i18n.f(
            "status-log",
            "Datum { $version } · problems are logged to { $path }",
            &[("version", env!("CARGO_PKG_VERSION")), ("path", &crate::log::path().display().to_string())],
        ));
        let mut on = crate::log::recording();
        let hint = self.i18n.t(
            "record-hint",
            "Every command you run, as a line an agent can read and repeat; begun anew each time. Off by default: models may be confidential",
        );
        if ui.checkbox(&mut on, self.i18n.t("record", "Record actions for an agent")).on_hover_text(hint).changed() {
            crate::log::record(on);
        }
        if on {
            ui.weak(self.i18n.f("recording-to", "Recording to { $path }", &[("path", &crate::log::actions_path().display().to_string())]));
        }
        if let Some(e) = &m.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        for n in &m.notes {
            crate::icons::marked(ui, Icon::Warning, ui.visuals().warn_fg_color, n);
        }
    }

    /// The sketch being edited: its state, tools, constraints, groups, Done.
    fn sketch_section(&mut self, ui: &mut egui::Ui) {
        let d = &mut self.docs[self.active];
        let Some(m) = &d.model else { return };
        let (mut done, mut pattern) = (false, false);
        let mut sent = Vec::new();
        if let Some(sk) = &mut d.sketch {
            ui.heading(self.i18n.f("sketch-heading", "Sketch { $name }", &[("name", &sk.feature)]));
            match &sk.placed {
                Ok(p) if p.solved.dof == 0 => ui.label(self.i18n.t("fully-defined", "Fully defined")),
                Ok(p) => ui.colored_label(
                    crate::sketch::free_text(ui),
                    self.i18n.f("sketch-dof", "{ $n } degrees of freedom: blue points can still move", &[("n", &p.solved.dof.to_string())]),
                ),
                Err(e) => ui.colored_label(ui.visuals().error_fg_color, e),
            };
            if let Some(n) = &sk.notice {
                ui.colored_label(ui.visuals().warn_fg_color, n);
            }
            // What the sketch breaks downstream: why the model behind did not change.
            for f in m.inspect["features"].as_array().into_iter().flatten().filter(|f| f["name"] != sk.feature.as_str()) {
                if let (Some(name), Some(e)) = (f["name"].as_str(), f["error"].as_str()) {
                    crate::icons::marked(ui, Icon::Failed, ui.visuals().error_fg_color, &format!("{name}: {e}"));
                }
            }
            // One under another (D166): what to draw, what to constrain, what to do with the
            // selection.
            ui.horizontal_wrapped(|ui| {
                for act in TOOLS {
                    let tool = tool(act);
                    let icon = match act {
                        Act::Line => crate::icons::Icon::Line,
                        Act::Arc => crate::icons::Icon::Arc,
                        Act::Circle => crate::icons::Icon::Circle,
                        Act::Point => crate::icons::Icon::Point,
                        Act::Project => crate::icons::Icon::Project,
                        Act::TrimExtend => crate::icons::Icon::Trim,
                        Act::Fillet => crate::icons::Icon::Fillet,
                        Act::Mirror => crate::icons::Icon::Mirror,
                        Act::Offset => crate::icons::Icon::Offset,
                        Act::Polygon => crate::icons::Icon::Polygon,
                        Act::Dimension => crate::icons::Icon::Dimension,
                        _ => crate::icons::Icon::Select,
                    };
                    let hint = self.keys.hint(ui.ctx(), &self.i18n, act);
                    // The mirror works on the selection: there must be one (D244); the polygon
                    // on a circle or an arc of it.
                    let enabled = match act {
                        Act::Mirror => !sk.selected.is_empty(),
                        Act::Polygon => crate::polygon::curve(sk).is_some(),
                        _ => true,
                    };
                    let r = crate::icons::tile(ui, self.i18n.label(act), &hint, sk.draft.tool == tool, enabled, |p, c, colour| {
                        crate::icons::paint(p, c, icon, colour)
                    });
                    self.spots.insert(act.action().name, r.rect);
                    if r.clicked() {
                        if act == Act::Mirror && sk.draft.tool != Tool::Mirror {
                            sk.start_mirror();
                        } else {
                            sk.draft.press(tool);
                        }
                    }
                }
                let hint = self.keys.hint(ui.ctx(), &self.i18n, Act::Pattern);
                let open = d.menu.is_some();
                if crate::icons::tile(ui, self.i18n.label(Act::Pattern), &hint, open, true, |p, c, colour| {
                    crate::icons::paint(p, c, crate::icons::Icon::Pattern, colour)
                })
                .clicked()
                {
                    pattern = true;
                }
            });
            // A mode as a checkbox, its key beside it (D167).
            let check = |ui: &mut egui::Ui, on: &mut bool, act: Act| {
                ui.checkbox(on, self.keys.labelled(ui.ctx(), &self.i18n, act)).on_hover_text(self.keys.hint(ui.ctx(), &self.i18n, act));
            };
            ui.horizontal_wrapped(|ui| {
                // Checked: drawing construction geometry; with curves selected, the key changes theirs.
                check(ui, &mut sk.draft.construction, Act::Construction);
                check(ui, &mut sk.modes.infer, Act::Infer);
                check(ui, &mut sk.modes.presets, Act::Presets);
                if sk.draft.tool == Tool::Line && sk.draft.chain.as_ref().is_some_and(|c| c.last.is_some()) {
                    ui.checkbox(&mut sk.draft.tangent, self.keys.labelled(ui.ctx(), &self.i18n, Act::Tangent));
                }
                // The dimension tool's sub-mode, by the mouse too.
                if sk.draft.tool == Tool::Dimension {
                    for (axis, label, hint) in [
                        (
                            Axis::Horizontal,
                            self.i18n.t("dim-horizontal", "Horizontal (H)"),
                            self.i18n.t("dim-horizontal-hint", "A line's ends or two points: their horizontal distance"),
                        ),
                        (
                            Axis::Vertical,
                            self.i18n.t("dim-vertical", "Vertical (V)"),
                            self.i18n.t("dim-vertical-hint", "A line's ends or two points: their vertical distance"),
                        ),
                    ] {
                        if ui.selectable_label(sk.draft.axis == Some(axis), label).on_hover_text(hint).clicked() {
                            sk.toggle_axis(axis);
                        }
                    }
                }
            });
            // Geometric constraints by hand: a kind, then a click on each thing it ties (D118).
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for (kind, glyph) in crate::constrain::KINDS {
                    let (name, what) = crate::constrain::text(&self.i18n, kind);
                    let on = sk.draft.tool == Tool::Constrain(kind);
                    let r = crate::icons::tile(ui, name, &format!("{name}: {what}"), on, true, |p, c, colour| {
                        crate::sketch::paint_glyph(p, c, glyph, colour)
                    });
                    if r.clicked() {
                        sk.draft.press(Tool::Constrain(kind));
                    }
                }
            });
            ui.horizontal_wrapped(|ui| {
                check(ui, &mut sk.modes.badges, Act::Badges);
                check(ui, &mut sk.modes.dimensions, Act::Dimensions);
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let hint = self.i18n.t(
                    "to-library-hint",
                    "The selection as a library element: you choose where it is put, which dimensions it asks and what it ties to outside",
                );
                if ui.add_enabled(!sk.selected.is_empty(), egui::Button::new(self.i18n.t("to-library", "To library…"))).on_hover_text(hint).clicked()
                {
                    self.keeping = sk.extract(self.i18n.t("keep-new", "New element"), Some(&sk.params)).map(Keep::new);
                }
                // Groups: a name for elements together (a pattern's cell, a path); its
                // badge marks them, a click on it selects them.
                match sk.selected_group() {
                    Some(g) => {
                        if ui
                            .button(self.i18n.t("ungroup", "Ungroup"))
                            .on_hover_text(self.i18n.f("ungroup-hint", "Take group `{ $name }` apart: its elements stay", &[("name", &g)]))
                            .clicked()
                        {
                            sent.push(Request::Command("edit_sketch", sk.ungroup(&g)));
                        }
                    }
                    None => {
                        let hint = self.keys.hint(ui.ctx(), &self.i18n, Act::Group);
                        if ui.add_enabled(!sk.selected.is_empty(), egui::Button::new(self.i18n.label(Act::Group))).on_hover_text(hint).clicked() {
                            sent.extend(sk.group_selection().map(|p| Request::Command("edit_sketch", p)));
                        }
                    }
                }
            });
            check(ui, &mut sk.modes.names, Act::Names);
            // A dimension that would over-constrain the sketch: as a reference one, or not at all.
            let (mut reference, mut dismiss) = (false, false);
            if let Some(c) = &sk.conflict {
                ui.colored_label(ui.visuals().error_fg_color, &c.why);
                ui.horizontal(|ui| {
                    reference = !c.constraint.is_null()
                        && ui
                            .button(self.i18n.t("add-reference", "Add as reference"))
                            .on_hover_text(self.i18n.t("add-reference-hint", "Measured, holding nothing"))
                            .clicked();
                    dismiss = ui.button(self.i18n.t("dismiss", "Dismiss")).clicked();
                });
            }
            if dismiss {
                sk.conflict = None;
            }
            if reference && let Some(p) = sk.conflict_as_reference() {
                sent.push(Request::Command("edit_sketch", p));
            }
            let how = match sk.draft.tool {
                Tool::Select => self.i18n.t(
                    "how-select",
                    "Drag a blue point, a curve or the selection · double-click a dimension to change it · click to select, Shift or Ctrl to add or take away · frame: to the right what is inside, to the left what it touches (Shift or Ctrl: added) · Ctrl+C, Ctrl+V · Del removes · Esc clears, then leaves · Enter or a right click: the last command again · the right button held half a second: the menu — a pattern by what is selected (a point or circle: around it, one or two lines: along them, lines and arcs joined into a contour, or a group: along it, or filling it if it closes, nothing: the axes), or the copies selected shifted, left out, their pattern edited · a pattern's badge (squares): a click selects its copies, the right button held on it edits the pattern",
                ),
                Tool::Dimension => self.i18n.t(
                    "how-dimension",
                    "Click a line, arc or circle and type the value, Enter · then a point or a parallel line: the distance to it, another line: the angle · an arc's two ends: its length, the arc again: its angle · H, V: horizontal, vertical · two points: then click where it goes",
                ),
                Tool::Measure => self.i18n.t(
                    "how-measure",
                    "Click a point, a curve or a pattern's copy: its size · then another: the distance, the angle, the gap between circles · a click inside a closed region: its area, holes taken away · Shift: regions added up · Ctrl+C copies the values · Esc or F3 ends",
                ),
                Tool::Constrain(_) => self.i18n.t(
                    "how-constrain",
                    "Click what the constraint ties, one by one · it is added once enough is picked · Esc or a right click ends",
                ),
                Tool::Template => self.i18n.t(
                    "how-template",
                    "Click the base point (a rectangle: a corner, then the other; from its centre: the centre, then a corner), then its sockets (Enter skips one), \
                     then the sizes: Tab to the next · F4: a preset from the list · Enter puts it · Esc or a right click cancels",
                ),
                Tool::Polygon => self.i18n.t("how-polygon", "Type the sides count, Enter · Esc ends"),
                _ => self.i18n.t(
                    "how-draw",
                    "Click to place · type a number for the length (diameter, radius), Enter · snaps to points, middles, curves and the face's edges · Shift: no snaps · Esc, a right click or the tool's button again ends the command",
                ),
            };
            // Register project `fonts/` directories (walking up from the open file) before program `fonts/`.
            let mut extra_fonts = Vec::new();
            if let Some(file) = d.path.as_deref() {
                for anc in file.ancestors().skip(1).take(4) {
                    let cand = anc.join("fonts");
                    if cand.is_dir() && !extra_fonts.contains(&cand) {
                        extra_fonts.push(cand);
                    }
                }
            }
            if let Ok(dirs) = datum_model::workspace::font_dirs(None) {
                for dir in dirs {
                    if !extra_fonts.contains(&dir) {
                        extra_fonts.push(dir);
                    }
                }
            }
            datum_sketch::text::set_extra_font_dirs(extra_fonts);
            // Text blocks in the sketch (with optional stencil bridges for DXF cutting).
            let mut export_sketch_dxf = None;
            ui.collapsing(self.i18n.t("sketch-text", "Text"), |ui| {
                if ui.button(self.i18n.t("sketch-text-add", "+ Add text")).clicked() {
                    sent.push(Request::Command("edit_sketch", sk.add_text()));
                }
                let fonts = datum_sketch::text::available_fonts();
                let texts = sk.texts();
                for (tname, mut t) in texts {
                    ui.separator();
                    let mut changed = false;
                    let mut remove = false;
                    ui.horizontal(|ui| {
                        ui.strong(&tname);
                        ui.weak(format!("@ {}", t.at));
                        if ui.small_button("×").clicked() {
                            remove = true;
                        }
                    });
                    if ui.add(egui::TextEdit::multiline(&mut t.text).desired_rows(2)).changed() {
                        changed = true;
                    }
                    ui.horizontal(|ui| {
                        ui.label(self.i18n.t("sketch-text-font", "Font"));
                        if fonts.is_empty() {
                            ui.weak(self.i18n.t("sketch-text-no-fonts", "No fonts in fonts/"));
                        } else {
                            let shown = if fonts.iter().any(|f| f.eq_ignore_ascii_case(&t.font)) { t.font.as_str() } else { fonts[0].as_str() };
                            egui::ComboBox::from_id_salt(("sketch_text_font", &tname)).selected_text(shown).width(150.0).show_ui(ui, |ui| {
                                for fname in &fonts {
                                    if ui.selectable_value(&mut t.font, fname.clone(), fname).changed() {
                                        changed = true;
                                    }
                                }
                            });
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(self.i18n.t("sketch-text-height", "H (mm)"));
                        let mut h = t.height.value().unwrap_or(5.0);
                        if ui.add(egui::DragValue::new(&mut h).speed(0.1).range(0.5..=500.0)).changed() {
                            t.height = h.into();
                            changed = true;
                        }
                        ui.label(self.i18n.t("sketch-text-angle", "°"));
                        let mut a = t.angle.value().unwrap_or(0.0);
                        if ui.add(egui::DragValue::new(&mut a).speed(1.0).range(-360.0..=360.0)).changed() {
                            t.angle = a.into();
                            changed = true;
                        }
                    });
                    ui.horizontal(|ui| {
                        let mut bridged = t.bridge_width.is_some();
                        if ui.checkbox(&mut bridged, self.i18n.t("sketch-text-bridge", "Bridges (mm)")).changed() {
                            t.bridge_width = if bridged { Some(1.0.into()) } else { None };
                            changed = true;
                        }
                        if let Some(bw) = &mut t.bridge_width {
                            let mut w = bw.value().unwrap_or(1.0);
                            if ui.add(egui::DragValue::new(&mut w).speed(0.05).range(0.1..=50.0)).changed() {
                                *bw = w.into();
                                changed = true;
                            }
                            ui.label("×");
                            let mut cnt = t.bridge_count.clamp(1, 4);
                            if ui
                                .add(egui::DragValue::new(&mut cnt).speed(0.1).range(1..=4))
                                .on_hover_text(self.i18n.t("sketch-text-bridge-count-hint", "Number of bridges per island (1–4)"))
                                .changed()
                            {
                                t.bridge_count = cnt;
                                changed = true;
                            }
                        }
                    });
                    if remove {
                        sent.push(Request::Command("edit_sketch", sk.remove_text(&tname)));
                    } else if changed {
                        sent.push(Request::Command("edit_sketch", sk.update_text(&tname, &t)));
                    }
                }
                for w in &sk.text_warnings {
                    ui.colored_label(ui.visuals().warn_fg_color, w);
                }
            });
            ui.collapsing(self.i18n.t("sketch-dxf-options", "DXF Export"), |ui| {
                ui.checkbox(&mut sk.dxf_opts.with_bridges, self.i18n.t("sketch-dxf-bridges", "With bridges (cut, layer 0)"));
                ui.checkbox(&mut sk.dxf_opts.engrave_hatch, self.i18n.t("sketch-dxf-engrave", "Engrave without bridges + hatch (ENGRAVE)"));
                if sk.dxf_opts.engrave_hatch {
                    ui.horizontal(|ui| {
                        ui.label(self.i18n.t("sketch-dxf-hatch-step", "Step (mm)"));
                        ui.add(egui::DragValue::new(&mut sk.dxf_opts.hatch_step).speed(0.05).range(0.05..=10.0));
                        ui.label(self.i18n.t("sketch-text-angle", "°"));
                        ui.add(egui::DragValue::new(&mut sk.dxf_opts.hatch_angle).speed(1.0).range(-180.0..=180.0));
                    });
                }
                let curve_label = |mode: datum_ops::DxfCurveMode| match mode {
                    datum_ops::DxfCurveMode::Arc => self.i18n.t("sketch-dxf-curves-arc", "Arcs (ARC)"),
                    datum_ops::DxfCurveMode::Polyline => self.i18n.t("sketch-dxf-curves-poly", "Polyline (LINE)"),
                    datum_ops::DxfCurveMode::Spline => self.i18n.t("sketch-dxf-curves-spline", "Splines (SPLINE)"),
                };
                ui.horizontal(|ui| {
                    ui.label(self.i18n.t("sketch-dxf-curves", "Curves"));
                    egui::ComboBox::from_id_salt("sketch_dxf_curves").selected_text(curve_label(sk.dxf_opts.curves)).show_ui(ui, |ui| {
                        for mode in [datum_ops::DxfCurveMode::Arc, datum_ops::DxfCurveMode::Polyline, datum_ops::DxfCurveMode::Spline] {
                            ui.selectable_value(&mut sk.dxf_opts.curves, mode, curve_label(mode));
                        }
                    });
                });
                if sk.dxf_opts.curves != datum_ops::DxfCurveMode::Spline {
                    ui.horizontal(|ui| {
                        ui.label(self.i18n.t("sketch-dxf-tol", "Tolerance (mm)"));
                        ui.add(egui::DragValue::new(&mut sk.dxf_opts.tolerance).speed(0.002).range(0.001..=0.5));
                    });
                }
            });
            ui.horizontal(|ui| {
                let r = ui.button(self.i18n.t("done", "Done"));
                self.spots.insert("sketch.done", r.rect);
                done = r.clicked();
                if ui
                    .button(self.i18n.t("sketch-export-dxf", "DXF"))
                    .on_hover_text(self.i18n.t("sketch-export-dxf-hint", "Export sketch and text splines to DXF R2000"))
                    .clicked()
                {
                    export_sketch_dxf = Some((sk.feature.clone(), sk.dxf_opts.clone()));
                }
                ui.weak(self.i18n.t("how", "How?")).on_hover_text(how);
            });
            ui.separator();
            if let Some((sname, opts)) = export_sketch_dxf {
                // Handled below outside the `sk` borrow.
                sent.push(Request::Command("__export_sketch_dxf_dialog", json!({"name": sname, "opts": opts})));
            }
        }
        if done {
            self.leave();
        }
        if pattern {
            self.run(ui, Act::Pattern);
        }
        for r in sent {
            if let Request::Command("__export_sketch_dxf_dialog", ref p) = r
                && let Some(sname) = p["name"].as_str()
            {
                if let Some(path) = self.exported("dxf", sname).save_file() {
                    let mut cmd = p["opts"].as_object().cloned().unwrap_or_default();
                    cmd.insert("name".into(), json!(sname));
                    cmd.insert("path".into(), json!(path.display().to_string()));
                    self.send(Request::Command("export_sketch_dxf", Json::Object(cmd)));
                }
                continue;
            }
            self.send(r);
        }
    }

    /// The parameters of the level worked in: changed in place, added, removed or back as the
    /// parent has them.
    fn parameters_section(&mut self, ui: &mut egui::Ui) {
        let Some(m) = &self.docs[self.active].model else { return };
        let level = m.inspect["level"].as_str().map(String::from);
        let (changed, own, set, own_parameters) = marks(&m.inspect);
        let mut revert: Option<Json> = None;
        let _ = (&changed, &own);
        let params = m.inspect["parameters"].as_object().cloned().unwrap_or_default();
        let (mut send, mut removed, mut added) = (Vec::new(), None, false);
        let field = |ui: &mut egui::Ui, text: &mut String, hint: &str| {
            ui.add_sized([170.0, ui.spacing().interact_size.y], egui::TextEdit::singleline(text).hint_text(hint))
        };
        egui::Grid::new("parameters").num_columns(4).striped(true).show(ui, |ui| {
            for (name, p) in &params {
                ui.label(name);
                let text = self.docs[self.active].edits.entry(name.clone()).or_default();
                // A grid cell is as wide as its column was: sized explicitly, the field widens it.
                let r = field(ui, text, "");
                // Applied when the field is left (Enter, Tab or a click elsewhere) changed. The
                // field itself takes the Enter key, so asking for it here would never fire.
                if r.lost_focus() && *text != definition(&p["definition"]) {
                    send.push((name.clone(), text.clone()));
                }
                match (p["value"].as_f64(), p["error"].as_str()) {
                    (Some(v), _) => ui.weak(format!("= {v}")),
                    (_, Some(e)) => ui.colored_label(ui.visuals().error_fg_color, e),
                    _ => ui.label(""),
                };
                // In a level: one it sets otherwise goes back to the parent's; one it inherits stays.
                if set.contains(name) {
                    let hint = self.i18n.t("param-reset-hint", "Set in this variant: back to the parent's value");
                    if crate::icons::button(ui, Icon::Undo, self.i18n.t("revert-name", "Back to the parent's"), hint, true).clicked() {
                        revert = Some(json!({"parameter": name}));
                    }
                } else if (level.is_none() || own_parameters.contains(name))
                    && crate::icons::button(
                        ui,
                        crate::icons::Icon::Remove,
                        self.i18n.t("param-remove", "Remove the parameter"),
                        self.i18n.t("param-remove-hint", "Remove the parameter: what uses it then fails and says so"),
                        true,
                    )
                    .clicked()
                {
                    removed = Some(name.clone());
                } else if level.is_some() && !own_parameters.contains(name) {
                    ui.weak("·").on_hover_text(self.i18n.t("param-inherited-hint", "From the parent: type another value to set it in this variant"));
                }
                ui.end_row();
            }
            // A new parameter: its name, then its value; Enter in the value or Add adds it.
            self.docs[self.active].new_parameter.resize(2, String::new());
            let (name, value) = self.docs[self.active].new_parameter.split_at_mut(1);
            let (name, value) = (&mut name[0], &mut value[0]);
            ui.add_sized([60.0, ui.spacing().interact_size.y], egui::TextEdit::singleline(name).hint_text(self.i18n.t("param-name", "name")));
            let r = field(ui, value, self.i18n.t("param-value", "value or formula"));
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            added = (ui.button(self.i18n.t("add", "Add")).on_hover_text(self.i18n.t("formulas-hint", FORMULAS)).clicked() || enter)
                && !name.trim().is_empty();
            ui.end_row();
        });
        ui.weak(self.i18n.t("param-formula-note", "A value may be a formula: w / 2 - gap. Sketch dimensions and depths take parameters too"))
            .on_hover_text(self.i18n.t("formulas-hint", FORMULAS));
        if ui.button(self.i18n.t("table-open", "Open as table")).on_hover_text(self.i18n.about(Act::ParameterTable)).clicked() {
            self.run(ui, Act::ParameterTable);
        }
        if added {
            let mut cells = std::mem::take(&mut self.docs[self.active].new_parameter);
            cells.resize(2, String::new());
            let (name, value) = (cells[0].trim().to_string(), std::mem::take(&mut cells[1]));
            if params.contains_key(&name) {
                self.docs[self.active].local_error =
                    Some(self.i18n.f("param-taken", "`{ $name }` is a parameter already: change its value in its row", &[("name", &name)]));
                self.docs[self.active].new_parameter = vec![name, value];
            } else {
                self.docs[self.active].local_error = None;
                send.push((name, if value.trim().is_empty() { "0".into() } else { value }));
            }
        }
        if let Some(e) = &self.docs[self.active].local_error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        if let Some(name) = removed {
            let _ = self.docs[self.active].requests.send(Request::Command("remove_parameter", json!({"name": name})));
            self.docs[self.active].busy = true;
        }
        for (name, text) in send {
            let _ = self.docs[self.active].requests.send(Request::SetParameter(name, value_of(&text)));
            self.docs[self.active].busy = true;
        }
        if let Some(r) = revert {
            self.send(Request::Command("revert", r));
        }
    }

    fn feature_group_params(&self, from_tree: bool) -> Option<Json> {
        let d = &self.docs[self.active];
        let model = d.model.as_ref()?;
        let features = model.inspect["features"].as_array()?;
        if d.selection_mode == SelectionMode::Edges {
            let mut selected = d.model_selection.iter();
            if let Some(ModelSelection::Edge(body, first)) = selected.next() {
                let mut edges = vec![format!("{first:?}")];
                for selection in selected {
                    let ModelSelection::Edge(owner, id) = selection else { return None };
                    if body != owner {
                        return None;
                    }
                    edges.push(format!("{id:?}"));
                }
                let editing = d.tree.selected.as_deref().filter(|name| {
                    d.tree.additional.is_empty()
                        && features
                            .iter()
                            .any(|f| f["name"] == *name && f["op"] == "feature_group" && f["inputs"][0] == *body && f["edges"].is_array())
                });
                if from_tree && editing.is_none() {
                    return None;
                }
                return Some(json!({
                    "name": editing.map(str::to_owned).unwrap_or_else(|| free_feature_name(&model.inspect, "group")),
                    "body": body, "edges": edges, "editing": editing.is_some()
                }));
            }
        }
        let params = |names: Vec<&str>| {
            let mut groups = Vec::new();
            let mut members = Vec::new();
            for name in names {
                let feature = features.iter().find(|feature| feature["name"] == name)?;
                if feature["op"] == "feature_group" {
                    if feature["edges"].is_array() {
                        return None;
                    }
                    groups.push(name);
                } else if feature["status"]["volume"].is_number() {
                    members.push(name);
                } else {
                    return None;
                }
            }
            let editing = match groups.as_slice() {
                [] if members.len() >= 2 => None,
                [group] if !members.is_empty() => Some(*group),
                _ => return None,
            };
            Some(json!({
                "name": editing.map(str::to_owned).unwrap_or_else(|| free_feature_name(&model.inspect, "group")),
                "members": members,
                "editing": editing.is_some()
            }))
        };
        if !from_tree {
            let selected = d
                .model_selection
                .iter()
                .filter_map(|selection| match selection {
                    ModelSelection::Element(name) => Some(name.as_str()),
                    _ => None,
                })
                .collect();
            if let Some(group) = params(selected) {
                return Some(group);
            }
        }
        params(d.tree.selected.iter().chain(&d.tree.additional).map(String::as_str).collect())
    }

    /// The features of the level worked in: their state, on or off, what to do with each.
    fn features_section(&mut self, ui: &mut egui::Ui) {
        if self.docs[self.active].model.is_none() {
            return;
        }
        let group_params = self.feature_group_params(true);
        // A sketch row clicked while an extrusion waits for one, and where.
        let waiting = self.docs[self.active].extrusion.as_ref().is_some_and(|x| x.sketch.is_none());
        // Out of `self` while the rows borrow it.
        let mut offsets = std::mem::take(&mut self.docs[self.active].offsets);
        let mut tree = std::mem::take(&mut self.docs[self.active].tree);
        let Some(m) = &self.docs[self.active].model else { return };
        let (changed, own, set, own_parameters) = marks(&m.inspect);
        let mut revert: Option<Json> = None;
        let _ = (&set, &own_parameters);
        let (mut export, mut edit, mut enter) = (None, None, None);
        let mut enter_forming = None;
        let mut reedit: Option<String> = None;
        let mut toggle: Option<(String, Json)> = None;
        let mut show_flat: Option<String> = None;
        let features: BTreeMap<_, _> =
            m.inspect["features"].as_array().into_iter().flatten().filter_map(|feature| Some((feature["name"].as_str()?, feature))).collect();
        let group_command = group_params.filter(|params| {
            let label = if params["editing"] == true {
                self.i18n.t("feature-group-edit", "Change group members")
            } else {
                self.i18n.t("feature-group-create", "Group features")
            };
            ui.button(label).clicked()
        });
        let owners: BTreeMap<_, _> = features
            .values()
            .filter(|feature| feature["op"] == "feature_group")
            .flat_map(|group| {
                group["members"].as_array().into_iter().flatten().filter_map(|member| Some((member.as_str()?, group["name"].as_str()?)))
            })
            .collect();
        let mut ordered = Vec::new();
        for feature in m.inspect["features"].as_array().into_iter().flatten() {
            let Some(name) = feature["name"].as_str() else { continue };
            if owners.contains_key(name) {
                continue;
            }
            ordered.push((None, feature));
            if feature["op"] == "feature_group" {
                ordered.extend(
                    feature["members"].as_array().into_iter().flatten().filter_map(|member| Some((Some(name), *features.get(member.as_str()?)?))),
                );
            }
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            // Under the rows, which win a click: what is left selects nothing, as Esc does.
            let empty = ui.interact(ui.available_rect_before_wrap(), ui.id().with("tree"), egui::Sense::click());
            if empty.clicked() || (tree.renaming.is_none() && !ui.ctx().text_edit_focused() && ui.input(|i| i.key_pressed(egui::Key::Escape))) {
                tree.selected = None;
                tree.additional.clear();
            }
            for (group, f) in ordered {
                let group_id = |name: &str| ui.make_persistent_id(("feature-group", self.docs[self.active].id, name));
                if group.is_some_and(|name| !ui.data(|data| data.get_temp::<bool>(group_id(name)).unwrap_or(false))) {
                    continue;
                }
                let bare = f["name"].as_str().unwrap_or_default();
                let expansion_id = group_id(bare);
                let op = f["op"].as_str().unwrap_or_default();
                // In a level: what it changes of its parent's (a dot, the undo arrow back), what is its own (+).
                let (is_changed, is_own) = (changed.iter().any(|c| c == bare), own.iter().any(|c| c == bare));
                let mut row = |ui: &mut egui::Ui| match f["error"].as_str() {
                    None if op == "feature_group" => {
                        let open = ui.data(|data| data.get_temp::<bool>(expansion_id).unwrap_or(false));
                        ui.horizontal(|ui| {
                            if ui
                                .small_button(if open { "−" } else { "+" })
                                .on_hover_text(self.i18n.t("feature-group-members", "Group members"))
                                .clicked()
                            {
                                ui.data_mut(|data| data.insert_temp(expansion_id, !open));
                            }
                            let label = if f["edges"].is_array() {
                                self.i18n.t("feature-group-edges", "Edge group")
                            } else {
                                self.i18n.t("feature-group-name", "Group")
                            };
                            tree.label(ui, &self.i18n, f, Icon::Done, label);
                        });
                        if open {
                            for id in f["edges"].as_array().into_iter().flatten().filter_map(Json::as_str) {
                                ui.indent(expansion_id, |ui| {
                                    ui.monospace(id);
                                });
                            }
                        }
                    }
                    // A flat blank: its size, and its DXF for the turret press.
                    None if f["status"]["flat"].is_object() => {
                        let flat = &f["status"]["flat"];
                        ui.horizontal(|ui| {
                            let (w, h) = (flat["width"].as_f64().unwrap_or(0.0), flat["height"].as_f64().unwrap_or(0.0));
                            tree.label(ui, &self.i18n, f, Icon::Done, &format!("{op}  ·  {w:.1} × {h:.1}"));
                            if ui
                                .button(self.i18n.t("feature-show", "Show"))
                                .on_hover_text(self.i18n.t("feature-show-hint", "In the flat pattern pane"))
                                .clicked()
                            {
                                show_flat = Some(bare.to_string());
                            }
                            if ui.button("DXF…").clicked()
                                && let Some(p) = self.exported("dxf", bare).save_file()
                            {
                                export = Some((bare.to_string(), p));
                            }
                        });
                    }
                    // A work plane: what it is offset from, and the offset, changed in place.
                    None if op == "plane" => {
                        ui.horizontal(|ui| {
                            let from = match (f["inputs"][0].as_str(), f["face"].is_string()) {
                                (Some(body), true) => self.i18n.f("face-of", "a face of { $body }", &[("body", body)]),
                                (Some(plane), false) => plane.to_string(),
                                (None, _) => f["base"].as_str().unwrap_or("xy").to_uppercase(),
                            };
                            tree.label(ui, &self.i18n, f, Icon::Done, &format!("{from} +"));
                            let text = offsets.entry(bare.to_string()).or_default();
                            let r = ui
                                .add(egui::TextEdit::singleline(text).desired_width(90.0).hint_text(self.i18n.t("offset", "offset")))
                                .on_hover_text(self.i18n.t("formulas-hint", FORMULAS));
                            // Applied when the field is left changed, as a parameter's value is.
                            if r.lost_focus() && *text != definition(&f["offset"]) {
                                edit = Some((bare.to_string(), json!({"offset": value_of(text)})));
                            }
                        });
                    }
                    // Changed in the form it was made in, its values in it.
                    None if matches!(
                        op,
                        "revolve"
                            | "rolled"
                            | "trim"
                            | "mirror"
                            | "mirror_cuts"
                            | "mirror_flange"
                            | "extrude"
                            | "sheet"
                            | "plate"
                            | "flange"
                            | "bend"
                            | "loft"
                            | "edge_finish"
                            | "pattern_cuts"
                    ) =>
                    {
                        ui.horizontal(|ui| {
                            let tail = match op {
                                "edge_finish" => self.i18n.label(Act::EdgeFinish),
                                "pattern_cuts" => self.i18n.label(Act::Pattern),
                                "mirror_cuts" | "mirror_flange" => self.i18n.label(Act::MirrorPart),
                                "bend" => self.i18n.t("bend-title", "Bend"),
                                _ => op,
                            };
                            tree.label(ui, &self.i18n, f, Icon::Done, tail);
                            let hint = self.i18n.t("edit-feature", "Change it");
                            if crate::icons::button(ui, crate::icons::Icon::Edit, hint, hint, true).clicked() {
                                reedit = Some(bare.to_string());
                            }
                        });
                    }
                    None if op == "sketch" => {
                        ui.horizontal(|ui| {
                            if !f["flat"].is_null() {
                                let (rect, r) = ui.allocate_exact_size(egui::Vec2::splat(16.0), egui::Sense::hover());
                                crate::icons::paint(ui.painter(), rect.center(), crate::icons::Icon::Flat, ui.visuals().text_color());
                                r.on_hover_text(self.i18n.t("feature-flat-sketch", "Drawn on the blank"));
                            }
                            tree.label(ui, &self.i18n, f, Icon::Done, op);
                            if crate::icons::button(
                                ui,
                                crate::icons::Icon::Edit,
                                self.i18n.t("edit-sketch", "Edit the sketch"),
                                self.i18n.t("edit-sketch", "Edit the sketch"),
                                true,
                            )
                            .clicked()
                            {
                                enter = Some(bare.to_string());
                            }
                        });
                    }
                    None => {
                        let tail = if matches!(op, "mirror_cuts" | "mirror_flange") { self.i18n.label(Act::MirrorPart) } else { op };
                        ui.horizontal(|ui| tree.label(ui, &self.i18n, f, Icon::Done, tail));
                    }
                    Some(e) => {
                        ui.horizontal(|ui| tree.label(ui, &self.i18n, f, Icon::Failed, op));
                        ui.add(egui::Label::new(egui::RichText::new(e).small()).wrap());
                    }
                };
                let mut header = |ui: &mut egui::Ui| {
                    ui.horizontal(|ui| {
                        if is_changed
                            && crate::icons::button(
                                ui,
                                Icon::Undo,
                                self.i18n.t("revert-name", "Back to the parent's"),
                                self.i18n.t("feature-reset-hint", "Changed in this variant: back as the parent has it"),
                                true,
                            )
                            .clicked()
                        {
                            revert = Some(json!({"feature": bare}));
                        }
                        // On or off (D159); by a formula, it says which and is changed in the JSON.
                        match &f["enabled"] {
                            Json::String(formula) => {
                                ui.weak("ƒ").on_hover_text(self.i18n.f("feature-on-hint", "On while { $formula } is not 0", &[("formula", formula)]));
                            }
                            e => {
                                let mut on = e.as_f64().is_none_or(|v| v != 0.0);
                                let hint = self.i18n.t(
                                    "feature-off-hint",
                                    "Off: the feature passes its input on unchanged — a variant does without a parent's feature so",
                                );
                                if ui.checkbox(&mut on, "").on_hover_text(hint).changed() {
                                    toggle = Some((bare.to_string(), json!({ "enabled": on })));
                                }
                            }
                        }
                        // Drawn, not a glyph: the window's font may lack one.
                        let (r, painter) = ui.allocate_painter(egui::vec2(10.0, 10.0), egui::Sense::hover());
                        let colour = ui.visuals().widgets.active.fg_stroke.color;
                        if is_changed {
                            painter.circle_filled(r.rect.center(), 3.5, colour);
                            r.on_hover_text(self.i18n.t("changed-here", "Changed in this variant"));
                        } else if is_own {
                            let c = r.rect.center();
                            let stroke = egui::Stroke::new(1.5, colour);
                            painter.line_segment([c - egui::vec2(4.0, 0.0), c + egui::vec2(4.0, 0.0)], stroke);
                            painter.line_segment([c - egui::vec2(0.0, 4.0), c + egui::vec2(0.0, 4.0)], stroke);
                            r.on_hover_text(self.i18n.t("own-here", "This variant's own"));
                        }
                        ui.vertical(|ui| row(ui));
                    })
                };
                let forming = &f["part"]["forming"];
                if op == "component" && forming.is_object() {
                    let id = ui.make_persistent_id(("forming-sketches", self.docs[self.active].id, bare));
                    let (arrow, _, _) =
                        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false).show_header(ui, header).body(|ui| {
                            for (role, label) in
                                [("section", self.i18n.t("forming-section", "Section")), ("boundary", self.i18n.t("forming-boundary", "Boundary"))]
                            {
                                if let Some(name) = forming[role].as_str()
                                    && ui.button(format!("{label} · {name}")).on_hover_text(self.i18n.t("edit-sketch", "Edit the sketch")).clicked()
                                {
                                    enter_forming = Some((name.to_string(), bare.to_string()));
                                }
                            }
                        });
                    let hint = self.i18n.t("forming-sketches", "Stamp sketches");
                    arrow.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, hint));
                    arrow.on_hover_text(hint);
                } else {
                    if group.is_some() {
                        ui.indent(("feature-group-member", bare), header);
                    } else {
                        header(ui);
                    }
                }
            }
        });
        self.docs[self.active].offsets = offsets;
        let (clicked, renamed) = (tree.clicked.take(), tree.renamed.take());
        // Removed by its row's menu, or by Delete on the row selected (no sketch open, nothing
        // typed): the model refuses one another feature uses, and says which.
        let delete = tree.additional.is_empty()
            && !self.part_library_focused(ui.ctx())
            && self.removing_part.is_none()
            && !self.keeping.as_ref().is_some_and(|keep| keep.replacing.is_some())
            && self.docs[self.active].sketch.is_none()
            && !ui.ctx().text_edit_focused()
            && ui.input(|i| i.key_pressed(egui::Key::Delete));
        let removed = tree.removed.take().or_else(|| delete.then(|| tree.selected.clone()).flatten());
        self.docs[self.active].tree = tree;
        if let Some(command) = group_command {
            self.send(Request::Command("feature_group", command));
        }
        if let Some(name) = removed {
            if self.docs[self.active].tree.selected.as_ref() == Some(&name) {
                self.docs[self.active].tree.selected = None;
            }
            self.docs[self.active].tree.additional.retain(|other| *other != name);
            self.send(Request::Command("remove", json!({"name": name})));
        }
        // A sketch row clicked while an extrusion waits for one gives it its sketch, and where;
        // otherwise a click selects a row, a second click on the selected row renames it.
        let mut picked: Option<(String, egui::Pos2)> = None;
        if let Some(key) = clicked {
            let op = self.docs[self.active]
                .model
                .as_ref()
                .and_then(|model| model.inspect["features"].as_array()?.iter().find(|f| f["name"] == key)?["op"].as_str());
            let is_sketch = op == Some("sketch");
            let is_group = op == Some("feature_group");
            let d = &self.docs[self.active];
            let flange_picking = d.flange.as_ref().is_some_and(|f| f.picking_profile);
            if flange_picking && is_sketch {
                if let Some(f) = &mut self.docs[self.active].flange {
                    f.profile_sketch = key;
                    f.picking_profile = false;
                }
            } else if self.loft_is_picking() && is_sketch {
                self.pick_loft_profile(&key);
            } else if waiting && is_sketch {
                picked = Some((key, ui.input(|i| i.pointer.interact_pos()).unwrap_or_default()));
            } else {
                let sync_selection = is_group || (is_sketch && !waiting && d.sketch.is_none() && d.picking.is_none());
                let tree = &mut self.docs[self.active].tree;
                if ui.input(|i| i.modifiers.command || i.modifiers.ctrl) {
                    if tree.selected.as_ref() == Some(&key) {
                        tree.selected = (!tree.additional.is_empty()).then(|| tree.additional.remove(0));
                    } else if let Some(i) = tree.additional.iter().position(|other| *other == key) {
                        tree.additional.remove(i);
                    } else if tree.selected.is_some() {
                        tree.additional.push(key);
                    } else {
                        tree.selected = Some(key);
                    }
                } else if tree.additional.is_empty() && tree.selected.as_ref() == Some(&key) {
                    self.start_rename();
                } else {
                    tree.selected = Some(key);
                    tree.additional.clear();
                }
                if sync_selection {
                    let d = &mut self.docs[self.active];
                    d.selection_mode = SelectionMode::Elements;
                    d.model_selection = d.tree.selected.iter().chain(&d.tree.additional).cloned().map(ModelSelection::Element).collect();
                }
            }
        }
        if let Some((name, text)) = renamed {
            // The key itself or nothing: back to the key.
            let title = Some(text.trim()).filter(|t| !t.is_empty() && *t != name);
            self.send(Request::Command("set_title", json!({"name": name, "title": title})));
        }
        let edit = edit.or(toggle);
        if let Some(f) = show_flat {
            self.docs[self.active].flat.chosen = Some(f);
            crate::dock::open(&mut self.dock, crate::dock::Pane::Flat);
        }
        if let (Some((sketch, at)), true) = (picked, self.docs[self.active].extrusion.is_some()) {
            // Where the sketch lies decides what is made of it.
            let kind = self.plain_kind(Some(&sketch));
            let name = self.feature_name(kind.command());
            if let Some(x) = &mut self.docs[self.active].extrusion {
                (x.sketch, x.at, x.kind, x.name) = (Some(sketch), at, kind, name);
            }
        }
        if let Some(r) = revert {
            self.send(Request::Command("revert", r));
        }
        if let Some((name, mut fields)) = edit {
            fields["name"] = json!(name);
            self.send(Request::Command("edit", fields));
        }
        if let Some((name, path)) = export
            && let Some(approximate) = self.dxf_approved(&name)
        {
            self.send(Request::Command("export_dxf", json!({"name": name, "path": path.display().to_string(), "approximate": approximate})));
        }
        if let Some(name) = enter {
            self.enter(name);
        }
        if let Some((name, component)) = enter_forming {
            self.enter_sketch(name, Some(component));
        }
        if let Some(name) = reedit {
            self.reedit(&name);
        }
    }

    /// The selected feature's title made a field: the title, or the key without one.
    fn start_rename(&mut self) {
        let Some(key) = self.docs[self.active].tree.selected.clone() else { return };
        let feature =
            self.docs[self.active].model.as_ref().and_then(|m| m.inspect["features"].as_array()?.iter().find(|f| f["name"] == key.as_str()));
        if let Some(f) = feature {
            let text = f["title"].as_str().unwrap_or(&key).to_string();
            self.docs[self.active].tree.renaming = Some(Renaming { key, text, fresh: true });
        }
    }

    /// The sketch edited, as the pane showing it paints it: the model's view for most, the flat
    /// pattern for one on the blank.
    fn sketch_in_3d(&self) -> Option<&SketchEdit> {
        self.docs[self.active].sketch.as_ref().filter(|s| !s.on_blank())
    }

    /// The sketch edited, its draft, measures and frame, over what the pane has painted.
    fn paint_sketch(&self, painter: &egui::Painter, rect: egui::Rect) {
        let Some(sk) = &self.docs[self.active].sketch else { return };
        if let Some(t) = &sk.turned {
            t.paint(
                sk,
                painter,
                rect,
                self.i18n
                    .t("project-turned-hint", "Drag to turn · click an edge, a vertex or a face to project it · Esc: back to the sketch's plane"),
            );
            return;
        }
        sk.paint(painter, rect);
        sk.draft.paint(sk, painter, rect, &self.i18n);
        let measured = crate::measure::lines(&sk.draft.measured, &self.i18n);
        sk.paint_measure(painter, rect, &measured);
        sk.paint_frame(painter, rect);
        // The values along the bottom too, as a status line: Ctrl+C copies them (D177).
        if !measured.is_empty() {
            painter.text(
                rect.center_bottom() - egui::vec2(0.0, 12.0),
                egui::Align2::CENTER_BOTTOM,
                measured.join(" · "),
                egui::FontId::proportional(13.0),
                egui::Color32::from_rgb(60, 65, 75),
            );
        }
        if let Some(k) = self.keeping.as_ref().filter(|k| !k.of_library) {
            sk.paint_anchors(painter, rect, &datum_model::library::anchors(&k.element));
        }
    }

    /// Resolve the visible object allowed by the document's selection mode.
    fn model_selection_at(&self, rect: egui::Rect, cursor: egui::Pos2) -> Option<ModelSelection> {
        let d = &self.docs[self.active];
        let m = d.model.as_ref()?;
        let (anchor, radius) = sphere(&m.scene);
        let aspect = f64::from(rect.width() / rect.height().max(1.0));
        let offset = cursor - rect.center();
        let x = f64::from(2.0 * offset.x / rect.width().max(1.0));
        let y = f64::from(-2.0 * offset.y / rect.height().max(1.0));
        let (origin, dir) = d.camera.ray(x, y, aspect, anchor, radius);
        let pattern_picking = d.cut_pattern.as_ref().is_some_and(|f| f.picking);
        let mirror_picking = d.mirror.as_ref().is_some_and(|f| f.picking_sources);
        let profile_picking = d.flange.as_ref().is_some_and(|f| f.picking_profile);
        let mode = if pattern_picking || mirror_picking || profile_picking { SelectionMode::Elements } else { d.selection_mode };
        if mode == SelectionMode::Edges {
            let forms::EdgeHover::Edge { body, id, .. } = self.edge_target_at(rect, cursor, &m.scene.bodies, forms::EdgeTargets::Visible)? else {
                return None;
            };
            return Some(ModelSelection::Edge(m.bodies.get(body)?.clone(), id));
        }
        let hit = if profile_picking { None } else { m.scene.pick(origin, dir) };
        match mode {
            SelectionMode::Bodies => return Some(ModelSelection::Body(m.bodies.get(hit?.body)?.clone())),
            SelectionMode::Auxiliary => {
                if let Some((name, _)) = self.work_axis_at(rect, cursor) {
                    return Some(ModelSelection::Axis(name.into()));
                }
                let work = self.work_planes();
                let squares: Vec<_> = work.iter().map(|(_, s)| s.clone()).collect();
                let size = crate::origin::half(m.scene.bounds);
                let base = crate::origin::hit(&crate::origin::origin_squares(), origin, dir, size).map(|(t, i)| (t, ModelSelection::Origin(i)));
                let plane = crate::origin::hit(&squares, origin, dir, size).map(|(t, i)| (t, ModelSelection::Plane(work[i].0.clone())));
                return [base, plane]
                    .into_iter()
                    .flatten()
                    .filter(|(t, _)| hit.is_none_or(|face| *t <= face.distance))
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(_, selection)| selection)
                    .or_else(|| {
                        let hit = hit?;
                        let body = m.bodies.get(hit.body)?;
                        m.cylinder_axis(body, hit.face)?;
                        Some(ModelSelection::CylinderFace(body.clone(), hit.face))
                    });
            }
            SelectionMode::Elements | SelectionMode::Edges => {}
        }
        let (vp, _) = d.camera.matrices(anchor, aspect, radius);
        let project = |p| on_screen(&vp, p - anchor, rect);
        let on_segment = |[a, b]: [datum_math::Vec3; 2]| {
            let (a, b) = (project(a)?, project(b)?);
            let dir = b - a;
            let t = ((cursor - a).dot(dir) / dir.length_sq().max(f32::MIN_POSITIVE)).clamp(0.0, 1.0);
            Some((a + dir * t).distance(cursor))
        };
        let curves = m
            .shown_sketches
            .iter()
            .zip(&m.scene.sketch_ranges)
            .flat_map(|(name, range)| m.scene.sketch_lines[range.clone()].iter().filter_map(|&line| Some((name.as_str(), on_segment(line)?))));
        let points = m.spots.iter().filter_map(|(spot, p)| {
            if spot["axis_only"] == true {
                return None;
            }
            spot.get("point")?;
            Some((spot["of"].as_str()?, project(*p)?.distance(cursor)))
        });
        let sketch = curves.chain(points).filter(|(_, dist)| *dist < 6.0).min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((name, _)) = sketch.filter(|_| !pattern_picking && !mirror_picking) {
            return Some(ModelSelection::Element(name.into()));
        }
        if profile_picking {
            return None;
        }
        let hit = hit?;
        let face = m
            .cut_rims(hit)
            .iter()
            .filter_map(|&(line, wall)| Some((wall, on_segment(line)?)))
            .filter(|(_, distance)| *distance < 6.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map_or(hit.face, |(face, _)| face);
        let name = m.face_element(face)?;
        if pattern_picking && !m.inspect["features"].as_array()?.iter().any(|f| f["name"] == name && is_pattern_source(f)) {
            return None;
        }
        if mirror_picking && !m.inspect["features"].as_array()?.iter().any(|f| f["name"] == name && is_mirror_source(f)) {
            return None;
        }
        Some(ModelSelection::Element(name.into()))
    }

    fn select_model_object(&mut self, hit: Option<ModelSelection>, toggle: bool) {
        let d = &mut self.docs[self.active];
        if !toggle {
            d.model_selection.clear();
        }
        if let Some(hit) = hit {
            if let Some(index) = d.model_selection.iter().position(|selected| *selected == hit) {
                d.model_selection.remove(index);
            } else {
                d.model_selection.push(hit);
            }
        }
    }

    fn viewport(&mut self, ui: &mut egui::Ui, rs: Option<&egui_wgpu::RenderState>) {
        let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
        self.docs[self.active].viewport = rect;
        let aspect = f64::from(rect.width() / rect.height().max(1.0));
        let offset = r.hover_pos().or(r.interact_pointer_pos()).map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
        // A sketch on the blank is edited in the flat pattern pane: here the model stays a model.
        let sketched = self.sketch_in_3d().is_some();
        let placing_stamp = self.stamp_placement.is_some();
        if sketched {
            self.docs[self.active].sketch_rect = rect;
            self.sketch_input(ui, rect, &r, offset);
            self.sketch_menu(ui.ctx());
            // A stamp sketch is drawn in its definition's frame. The placed part is in model space.
            if self.docs[self.active].forming_owner.is_some() {
                if r.double_clicked()
                    && let Some(sk) = self.docs[self.active].sketch.as_mut().filter(|sk| sk.hover.is_none())
                {
                    sk.fit(None, true);
                }
                self.paint_sketch(&ui.painter().with_clip_rect(rect), rect);
                return;
            }
        } else if self.stamp_placement.is_some() {
            self.stamp_pointer(ui, rect, &r);
        } else {
            self.view_input(ui, rect, &r);
        }
        let profile_picking = self.docs[self.active].flange.as_ref().is_some_and(|f| f.picking_profile);
        let select_feature = !placing_stamp
            && self.docs[self.active].sketch.is_none()
            && self.docs[self.active].picking.is_none()
            && !self.waits_for_sketch()
            && !self.loft_is_picking()
            && !self.edge_finish_is_picking()
            && self.docs[self.active].cut_pattern.as_ref().is_none_or(|f| f.picking)
            && self.docs[self.active].mirror.as_ref().is_none_or(|f| !f.editing || f.picking_sources)
            && !ui.input(|i| i.modifiers.alt || i.modifiers.shift || i.key_down(egui::Key::Space));
        let mut instance_hover = None;
        let (loft_hover, edge_hover) = if placing_stamp || profile_picking {
            (None, None)
        } else if self.loft_is_picking() {
            let hover = r.hover_pos().or(r.interact_pointer_pos()).and_then(|cursor| self.loft_profile_at(rect, cursor));
            if r.clicked()
                && let Some(name) = hover.and_then(|i| self.docs[self.active].model.as_ref()?.loft_profiles.get(i)).map(|p| p.name.clone())
            {
                self.pick_loft_profile(&name);
            }
            (hover, None)
        } else if self.docs[self.active].cut_pattern.as_ref().is_some_and(|f| f.instances.picking) {
            instance_hover = self.pattern_instance_picker(ui, rect, &r);
            (None, None)
        } else if self.docs[self.active].cut_pattern.as_ref().is_some_and(|f| f.picking_axis) {
            (None, self.pattern_axis_picker(rect, &r))
        } else if self.edge_finish_is_picking() {
            (None, self.edge_finish_picker(rect, &r))
        } else {
            self.pick_input(ui, rect, &r, offset);
            (None, None)
        };
        let (lo, hi, radius, scene, anchor) = {
            let Some(m) = &self.docs[self.active].model else { return };
            let (lo, hi) = crate::origin::held(m.scene.bounds);
            let radius = sphere(&m.scene).1;
            let scene = m.scene.bounds.map(|_| (m.scene.anchor(), radius));
            (lo, hi, radius, scene, m.scene.anchor())
        };
        // A model just opened is fitted once, where the view's shape is known; an empty one to
        // the origin planes, until something is in it.
        if r.double_clicked() || !self.docs[self.active].fitted {
            match self.docs[self.active].sketch.as_mut().filter(|_| sketched) {
                // On a dimension, a double click changes it; elsewhere it fits the view.
                Some(sk) if r.double_clicked() => {
                    if sk.hover.is_none() {
                        sk.fit(scene, true);
                    }
                }
                _ => self.docs[self.active].camera.fit(Some((lo, hi)), aspect),
            }
            self.docs[self.active].fitted = true;
        }
        let selection_hover = r.hover_pos().filter(|_| select_feature).and_then(|at| self.model_selection_at(rect, at));
        if select_feature {
            if r.clicked()
                && !r.double_clicked()
                && let Some(at) = r.interact_pointer_pos()
            {
                let hit = if r.hover_pos() == Some(at) { selection_hover.clone() } else { self.model_selection_at(rect, at) };
                if profile_picking {
                    if let Some(ModelSelection::Element(name)) = hit
                        && let Some(f) = &mut self.docs[self.active].flange
                    {
                        f.profile_sketch = name;
                        f.picking_profile = false;
                    }
                } else {
                    self.select_model_object(hit, ui.input(|i| i.modifiers.command || i.modifiers.ctrl));
                }
            }
            if !profile_picking && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.docs[self.active].model_selection.clear();
            }
        }
        if !sketched {
            let d = &mut self.docs[self.active];
            if let Some(m) = &mut d.model {
                let sketch = d.model_selection.iter().find_map(|selection| match selection {
                    ModelSelection::Element(name) if m.feature_values.get(name).is_some_and(|v| v.sketch().is_some()) => Some(name.as_str()),
                    _ => None,
                });
                let profile = d.flange.as_ref().map(|f| f.profile_sketch.as_str()).filter(|name| !name.is_empty());
                let hover = match &selection_hover {
                    Some(ModelSelection::Element(name)) if profile_picking => Some(name.as_str()),
                    _ => None,
                };
                m.update_feature_outline(hover.or(profile).or(sketch).or(d.tree.selected.as_deref()));
            }
        }
        let Some(m) = &self.docs[self.active].model else { return };
        let (view_projection, eye) = match self.docs[self.active].sketch.as_ref().filter(|_| sketched) {
            Some(SketchEdit { turned: Some(t), .. }) => t.camera.matrices(anchor, aspect, radius),
            Some(sk) => sk.camera.matrices(anchor, aspect, radius),
            None => self.docs[self.active].camera.matrices(anchor, aspect, radius),
        };
        let ppp = ui.ctx().pixels_per_point();
        let [w, h] = [rect.width(), rect.height()].map(|x| (x * ppp).round() as u32);
        if w == 0 || h == 0 {
            return;
        }
        // While the camera moves, frames are drawn without multisampling, twice as fast on a weak
        // GPU; once it stops, the view is drawn smooth again.
        let moving = self.drawn.is_some_and(|d| (d.1, d.2) != (view_projection, eye));
        let smooth_now = self.smooth && !moving;
        let document = &self.docs[self.active];
        let elements: Vec<_> = document
            .model_selection
            .iter()
            .map(|s| (s, true))
            .chain(selection_hover.iter().filter(|s| !document.model_selection.contains(s)).map(|s| (s, false)))
            .filter_map(|(s, selected)| match s {
                ModelSelection::Element(name) if !sketched && m.feature_values.get(name).is_some_and(|v| v.body().is_some()) => {
                    Some((name.clone(), selected))
                }
                _ => None,
            })
            .collect();
        let highlight = if elements.is_empty() || rs.is_none() {
            self.element_highlight = None;
            None
        } else {
            if self.element_highlight.as_ref().is_none_or(|old| !Arc::ptr_eq(&old.geometry, &document.geometry) || old.elements != elements) {
                let faces = crate::scene::highlight_faces(&m.scene, |face| {
                    let name = m.face_element(face)?;
                    elements
                        .iter()
                        .find(|(element, _)| element == name)
                        .map(|(_, selected)| if *selected { [235, 127, 55, 255] } else { [225, 161, 110, 255] })
                });
                self.element_highlight = Some(ElementHighlight { geometry: document.geometry.clone(), elements, faces: Arc::new(faces) });
            }
            self.element_highlight.as_ref().map(|cached| cached.faces.clone())
        };
        let drawn = (
            Arc::as_ptr(&document.geometry) as usize,
            view_projection,
            eye,
            [w, h, u32::from(smooth_now)],
            highlight.as_ref().map(|p| Arc::as_ptr(p) as usize),
        );
        // No GPU (the lessons' test on a machine without one): all but the picture works.
        if self.drawn != Some(drawn)
            && let Some(rs) = rs
        {
            let renderer = self.renderer.get_or_insert_with(|| Renderer::new(&rs.device));
            let frame = Frame { geometry: document.geometry.clone(), highlight, view_projection, eye };
            let encoder = renderer.draw(&rs.device, &rs.queue, &frame, w, h, smooth_now);
            // Submitted before egui's own commands of this frame, which show the picture.
            rs.queue.submit([encoder.finish()]);
            if self.smooth && !smooth_now {
                ui.ctx().request_repaint();
            }
            if let Some(picture) = renderer.picture()
                && self.texture.is_none_or(|t| t.1 != [w, h])
            {
                let view = picture.create_view(&Default::default());
                let mut egui_renderer = rs.renderer.write();
                let id = match self.texture {
                    Some((id, _)) => {
                        egui_renderer.update_egui_texture_from_wgpu_texture(&rs.device, &view, wgpu::FilterMode::Nearest, id);
                        id
                    }
                    None => egui_renderer.register_native_texture(&rs.device, &view, wgpu::FilterMode::Nearest),
                };
                self.texture = Some((id, [w, h]));
            }
            self.drawn = Some(drawn);
        }
        if let Some((id, _)) = self.texture {
            ui.painter().image(id, rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
        }
        let painter = ui.painter().with_clip_rect(rect);
        if sketched {
            self.paint_sketch(&painter, rect);
        }
        let edge_lines =
            self.edge_finish_selection().into_iter().flatten().map(|line| (line, egui::Stroke::new(2.0, egui::Color32::from_rgb(235, 110, 20))));
        let hover_lines = edge_hover.into_iter().flatten().map(|line| (line, egui::Stroke::new(3.0, crate::draw::DRAFT)));
        let model_edges = document
            .model_selection
            .iter()
            .map(|s| (s, egui::Color32::from_rgb(235, 110, 20)))
            .chain(selection_hover.iter().filter(|s| !document.model_selection.contains(s)).map(|s| (s, crate::draw::DRAFT)))
            .filter_map(|(selection, color)| match selection {
                ModelSelection::Edge(body, id) if !sketched => Some((m.edge_segments(body, *id)?, egui::Stroke::new(3.0, color))),
                _ => None,
            })
            .flat_map(|(segments, stroke)| segments.iter().copied().map(move |line| (line, stroke)));
        let selected_group_edges = document
            .model_selection
            .iter()
            .filter(|_| !sketched)
            .filter_map(|selection| {
                let ModelSelection::Element(name) = selection else { return None };
                m.edge_group(name)
            })
            .flat_map(|(body, edges)| edges.filter_map(move |id| m.edge_segments(body, id)).flatten().copied())
            .map(|line| (line, egui::Stroke::new(3.0, egui::Color32::from_rgb(235, 110, 20))));
        for ([a, b], stroke) in edge_lines.chain(hover_lines).chain(model_edges).chain(selected_group_edges) {
            if let (Some(a), Some(b)) = (on_screen(&view_projection, a - anchor, rect), on_screen(&view_projection, b - anchor, rect)) {
                painter.line_segment([a, b], stroke);
            }
        }
        if !sketched && let Some(outline) = &m.feature_outline {
            let project = |p| on_screen(&view_projection, p - anchor, rect);
            let colour = egui::Color32::from_rgb(235, 110, 20);
            for &[a, b] in &outline.lines {
                if let (Some(a), Some(b)) = (project(a), project(b)) {
                    painter.line_segment([a, b], egui::Stroke::new(2.5, colour));
                }
            }
            for at in outline.points.iter().filter_map(|&p| project(p)) {
                painter.circle_filled(at, 4.0, colour);
            }
        }
        if let Some(f) = self.docs[self.active].cut_pattern.as_ref().filter(|f| f.instances.picking) {
            for contour in &m.pattern_contours {
                let colour = if f.instances.selected.contains(&contour.cell) {
                    egui::Color32::from_rgb(235, 110, 20)
                } else if instance_hover == Some(contour.cell) {
                    crate::draw::DRAFT
                } else if contour.suppressed {
                    ui.visuals().weak_text_color().gamma_multiply(0.55)
                } else {
                    continue;
                };
                for segment in &contour.segments {
                    if let [Some(a), Some(b)] = segment.map(|point| on_screen(&view_projection, point - anchor, rect)) {
                        painter.line_segment([a, b], egui::Stroke::new(1.5, colour));
                    }
                }
            }
        }
        let selected = &self.docs[self.active].model_selection;
        let project = |p| on_screen(&view_projection, p - anchor, rect);
        for (selection, colour) in selected
            .iter()
            .map(|s| (s, egui::Color32::from_rgb(235, 110, 20)))
            .chain(selection_hover.iter().filter(|s| !selected.contains(s)).map(|s| (s, crate::draw::DRAFT)))
        {
            if let ModelSelection::Body(name) = selection
                && let Some(ix) = m.bodies.iter().position(|body| body == name)
            {
                for &[a, b] in &m.scene.bodies[ix].edges {
                    if let (Some(a), Some(b)) = (project(a), project(b)) {
                        painter.line_segment([a, b], egui::Stroke::new(2.5, colour));
                    }
                }
            }
        }
        if let Some(cursor) = r.hover_pos().or(r.interact_pointer_pos()) {
            self.edge_finish_hints(ui, &painter, cursor);
        }
        self.paint_stamp_target(&painter, rect, &view_projection, anchor);
        if self.loft_is_picking() {
            let project = |point| on_screen(&view_projection, point - anchor, rect);
            for (i, profile) in m.loft_profiles.iter().enumerate().filter(|(_, p)| self.loft_can_pick(&p.name)) {
                let colour = if loft_hover == Some(i) { egui::Color32::from_rgb(235, 110, 20) } else { egui::Color32::from_rgb(40, 90, 200) };
                for line in profile.screen(&project) {
                    painter.line_segment(line, egui::Stroke::new(if loft_hover == Some(i) { 3.0 } else { 1.5 }, colour));
                }
            }
        }
        // Work planes always; what a click would take lit while picking (a face tinted).
        let size = crate::origin::half(m.scene.bounds);
        let (clip, screen) = (|q| crate::camera::clip(&view_projection, q - anchor), |c| in_rect(c, rect));
        let (names, work): (Vec<_>, Vec<_>) = self.work_planes().into_iter().unzip();
        if !sketched {
            let lit = |k| match (self.docs[self.active].picking, self.docs[self.active].under) {
                (Some(_), Some(Under::Work(under))) => k == under,
                _ => {
                    selection_hover.iter().chain(selected).any(|s| match s {
                        ModelSelection::Plane(name) => names.get(k) == Some(name),
                        _ => false,
                    }) || self.docs[self.active].tree.selected.as_ref().is_some_and(|name| names.get(k) == Some(name))
                }
            };
            crate::origin::paint(&painter, clip, screen, &work, size, lit, true);
        }
        if self.docs[self.active].picking.is_some_and(|p| p != Purpose::Flange)
            || (!sketched && (m.scene.bodies.is_empty() || self.docs[self.active].selection_mode == SelectionMode::Auxiliary))
        {
            let lit = self.docs[self.active].picking.and_then(|purpose| match self.docs[self.active].under {
                Some(Under::Origin(k)) => Some(k),
                Some(_) => None,
                None => (purpose == Purpose::Sketch).then_some(crate::origin::FIRST),
            });
            let lit = |k| lit == Some(k) || selection_hover.iter().chain(selected).any(|s| matches!(s, ModelSelection::Origin(i) if *i == k));
            crate::origin::paint(&painter, clip, screen, &crate::origin::origin_squares(), size, lit, false);
        }
        if !sketched {
            crate::origin::paint_origin(&painter, clip, screen, size);
            for (name, value) in &m.feature_values {
                let datum_ops::Value::Axis(axis) = value.as_ref() else { continue };
                let ends = work_axis_segment(*axis, anchor, radius);
                if let [Some(a), Some(b)] = ends.map(|p| on_screen(&view_projection, p - anchor, rect)) {
                    let selected = |s: &ModelSelection| matches!(s, ModelSelection::Axis(axis) if axis == name);
                    let d = &self.docs[self.active];
                    let stroke = if d.model_selection.iter().any(selected)
                        || selection_hover.as_ref().is_some_and(selected)
                        || d.tree.selected.as_ref() == Some(name)
                        || d.tree.additional.contains(name)
                    {
                        egui::Stroke::new(2.5, crate::draw::DRAFT)
                    } else {
                        egui::Stroke::new(1.5, egui::Color32::from_rgb(65, 110, 190))
                    };
                    painter.extend(egui::Shape::dashed_line(&[a, b], stroke, 7.0, 4.0));
                }
            }
            // The points of the sketches shown, as their lines are; while a work plane is picked
            // through points (D204), every corner of the bodies too.
            let corners = self.docs[self.active].picking == Some(Purpose::Plane);
            for (spot, p) in &m.spots {
                if spot["axis_only"] == true && self.docs[self.active].picking != Some(Purpose::Axis) {
                    continue;
                }
                let (sketch, vertex) = (spot.get("point").is_some(), spot.get("vertex").is_some());
                if !(sketch || (corners && vertex)) {
                    continue;
                }
                if let Some(at) = on_screen(&view_projection, *p - anchor, rect) {
                    let colour = if sketch { egui::Color32::from_rgb(40, 90, 200) } else { egui::Color32::from_rgb(90, 95, 105) };
                    painter.circle_filled(at, if sketch { 3.0 } else { 2.5 }, colour);
                }
            }
        }
        // The edges picked for a flange, and the face under the cursor while one is asked for.
        let tint = |face: datum_brep::TopoId, body: usize, alpha: u8| {
            let mesh = &m.scene.bodies[body];
            let mut tint = egui::Mesh::default();
            for t in mesh.triangles.iter().zip(&mesh.faces).filter(|(_, id)| **id == face).map(|(t, _)| t) {
                let corners: Option<Vec<egui::Pos2>> = t.iter().map(|&q| on_screen(&view_projection, q - anchor, rect)).collect();
                if let Some(c) = corners {
                    let base = tint.vertices.len() as u32;
                    for p in c {
                        tint.colored_vertex(p, egui::Color32::from_rgba_unmultiplied(235, 110, 20, alpha));
                    }
                    tint.add_triangle(base, base + 1, base + 2);
                }
            }
            if !tint.is_empty() {
                painter.add(egui::Shape::mesh(tint));
            }
            // An end's long edges too: it is picked by them.
            for (_, _, [a, b]) in m.ends.iter().filter(|e| e.0 == body && e.1 == face) {
                if let (Some(a), Some(b)) = (on_screen(&view_projection, *a - anchor, rect), on_screen(&view_projection, *b - anchor, rect)) {
                    painter
                        .line_segment([a, b], egui::Stroke::new(3.0, egui::Color32::from_rgba_unmultiplied(235, 110, 20, alpha.saturating_add(80))));
                }
            }
        };
        if let Some(ModelSelection::Element(name)) = &selection_hover
            && let Some(at) = r.hover_pos()
        {
            let title =
                m.inspect["features"].as_array().into_iter().flatten().find(|f| f["name"] == *name).and_then(|f| f["title"].as_str()).unwrap_or(name);
            painter.text(at + egui::vec2(12.0, 14.0), egui::Align2::LEFT_TOP, title, egui::FontId::proportional(13.0), ui.visuals().text_color());
        }
        if !sketched {
            for selected in self.docs[self.active].model_selection.iter().chain(&selection_hover) {
                if let ModelSelection::CylinderFace(feature, face) = selected
                    && let Some(body) = m.bodies.iter().position(|b| b == feature)
                {
                    tint(*face, body, 110);
                }
            }
            for (feature, face) in &self.docs[self.active].flange_edges {
                if let Some(body) = m.bodies.iter().position(|b| b == feature) {
                    tint(*face, body, 150);
                }
            }
            // The face of another body the open form reaches (D305).
            if let Some((feature, face)) = self.docs[self.active].flange.as_ref().and_then(|f| f.face.as_ref())
                && let (Some(body), Some(face)) = (m.bodies.iter().position(|b| b == feature), datum_brep::TopoId::parse(face))
            {
                tint(face, body, 150);
            }
        }
        if let Some(Under::Face(f)) = self.docs[self.active].under.filter(|_| !sketched) {
            if self.docs[self.active].picking == Some(Purpose::Axis) {
                tint(f.face, f.body, 110);
            }
            for &edge in &self.docs[self.active].contour {
                tint(edge, f.body, 110);
            }
        }
        if !sketched
            && !self.edge_finish_is_picking()
            && let Some(u) = &m.uses
        {
            let used = egui::Color32::from_rgb(235, 110, 20);
            let free = egui::Color32::from_rgb(70, 120, 210);
            let draw = |l: &[datum_math::Vec3; 2], stroke: egui::Stroke| {
                if let (Some(a), Some(b)) = (on_screen(&view_projection, l[0] - anchor, rect), on_screen(&view_projection, l[1] - anchor, rect)) {
                    painter.line_segment([a, b], stroke);
                }
            };
            for l in &u.lines {
                draw(l, egui::Stroke::new(2.0, used));
            }
            let picked = self.docs[self.active].flange.as_ref().and_then(|f| f.edges.as_ref());
            for (ends, id) in &u.edges {
                let on = picked.map_or_else(|| u.used_edges.contains(id), |p| p.contains(&format!("{id:?}")));
                let lit = self.docs[self.active].toggling == Some(crate::uses::Toggle::Edge(*id));
                if on || lit {
                    draw(ends, egui::Stroke::new(if lit { 4.0 } else { 3.0 }, if on { used } else { free }));
                }
            }
            for (k, p) in u.profiles.iter().enumerate() {
                let lit = self.docs[self.active].toggling == Some(crate::uses::Toggle::Profile(k));
                let width = if lit {
                    4.0
                } else if p.used {
                    3.0
                } else {
                    1.5
                };
                for l in &p.lines {
                    draw(l, egui::Stroke::new(width, if p.used { used } else { free }));
                }
            }
            for (_, square) in self.work_planes().iter().filter(|(n, _)| u.planes.contains(n)) {
                crate::origin::paint(&painter, clip, screen, std::slice::from_ref(square), size, |k| k == 0, true);
            }
            // The faces it reaches of other bodies (D305).
            for (feature, face) in &u.faces {
                if let Some(body) = m.bodies.iter().position(|b| b == feature) {
                    tint(*face, body, 150);
                }
            }
        }
        if (self.docs[self.active].picking.is_some() || self.waits_for_sketch())
            && let Some(Under::Face(f)) = self.docs[self.active].under
        {
            tint(f.face, f.body, if self.docs[self.active].picking.is_some_and(|p| p != Purpose::Flange) { 90 } else { 70 });
        }
        let d = &self.docs[self.active];
        let draw_bend_line = |[a, b]: [datum_math::Vec3; 2]| {
            if let (Some(a), Some(b)) = (on_screen(&view_projection, a - anchor, rect), on_screen(&view_projection, b - anchor, rect)) {
                painter.line_segment([a, b], egui::Stroke::new(3.0, egui::Color32::from_rgb(235, 110, 20)));
            }
        };
        if let Some(selection) = d.bend.as_ref().and_then(|f| f.selection.as_ref().ok()) {
            for &strip in &selection.strips {
                draw_bend_line(strip);
            }
        } else if d.picking == Some(Purpose::Flange)
            && let Some(Under::Line(k)) = d.under
            && let Some(line) = m.lines.get(k)
        {
            draw_bend_line(line.ends);
        }
        if let Some(purpose) = self.docs[self.active].picking {
            // A plane through points (D204): those picked, numbered, and the one under the cursor.
            if matches!(purpose, Purpose::Plane | Purpose::Axis) {
                let orange = egui::Color32::from_rgb(235, 110, 20);
                for (k, (_, p)) in self.docs[self.active].plane_points.iter().enumerate() {
                    if let Some(at) = on_screen(&view_projection, *p - anchor, rect) {
                        painter.circle_filled(at, 5.0, orange);
                        painter.text(
                            at + egui::vec2(7.0, -7.0),
                            egui::Align2::LEFT_BOTTOM,
                            (k + 1).to_string(),
                            egui::FontId::proportional(13.0),
                            orange,
                        );
                    }
                }
                // The line under the cursor.
                if let Some(Under::Line(k)) = self.docs[self.active].under
                    && let Some(l) = m.lines.get(k)
                    && let (Some(a), Some(b)) =
                        (on_screen(&view_projection, l.ends[0] - anchor, rect), on_screen(&view_projection, l.ends[1] - anchor, rect))
                {
                    painter.line_segment([a, b], egui::Stroke::new(3.0, orange));
                }
                if let Some(Under::Spot(k)) = self.docs[self.active].under
                    && let Some(at) = m.spots.get(k).and_then(|(_, p)| on_screen(&view_projection, *p - anchor, rect))
                {
                    painter.circle_stroke(at, 7.0, egui::Stroke::new(2.0, orange));
                }
            }
            let branch_hint;
            let hint = match purpose {
                Purpose::Sketch => "Click a plane or a plane face to sketch on · Enter or a right click: XY · Esc: cancel",
                Purpose::Look => "Click a face or a plane to look straight at · Esc: cancel",
                Purpose::Flange => self.i18n.t(
                    "flange-pick",
                    "Click a sketch line to bend, or sheet edges or a face contour for flanges · Shift or Ctrl adds or removes · Enter: the flange · Esc: cancel",
                ),
                Purpose::FlangeFace => self.i18n.t("flange-face-pick-hint", "Click the flat face of the body the flange reaches · Esc: cancel"),
                Purpose::Trim => "Click the work plane to trim the sheet by · Esc: cancel",
                Purpose::Mirror => self.i18n.t("mirror-pick-plane", "Click a plane or a flat face to mirror across · Esc: cancel"),
                Purpose::Branch => {
                    branch_hint = match &self.docs[self.active].branch_main {
                        None => "Click the main pipe · Esc: cancel".to_string(),
                        Some(main) => format!("Click the branch pipe (main: {main}) · Esc: cancel"),
                    };
                    &branch_hint
                }
                Purpose::Plane => self.i18n.t(
                    "plane-pick",
                    "Click an origin plane, a work plane or a plane face to offset the new plane from, three points for a plane through them, or a sketch line for a plane through it, square to its sketch · Esc: cancel",
                ),
                Purpose::Axis => self.i18n.t("axis-pick", "Click a cylindrical face or a point in a planar sketch · Esc: cancel"),
            };
            painter.text(
                rect.center_bottom() - egui::vec2(0.0, 12.0),
                egui::Align2::CENTER_BOTTOM,
                hint,
                egui::FontId::proportional(13.0),
                egui::Color32::from_rgb(60, 65, 75),
            );
        }
        // What the view costs, to tell a slow frame from a slow rebuild.
        let dt = f64::from(ui.input(|i| i.unstable_dt)) * 1e3;
        self.frame_ms = smooth(self.frame_ms, dt);
        let (tris, lines) = (m.geometry.triangles.indices.len() / 3, m.geometry.lines.indices.len() / 2);
        let status = format!(
            "{}frame {:.1} ms (ui {:.1}) · rebuild {:.0} ms · scene {:.0} ms · {tris} triangles · {lines} edges\n{}",
            if self.docs[self.active].busy { "rebuilding…  " } else { "" },
            self.frame_ms,
            self.ui_ms,
            m.rebuild_ms,
            m.scene_ms,
            self.adapter
        );
        ui.painter().text(
            rect.left_top() + egui::vec2(10.0, 10.0),
            egui::Align2::LEFT_TOP,
            status,
            egui::FontId::monospace(12.0),
            egui::Color32::DARK_GRAY,
        );
        self.view_cube(ui, rect);
    }

    /// The eligible sketch whose projected outline is nearest the cursor.
    fn loft_profile_at(&self, rect: egui::Rect, cursor: egui::Pos2) -> Option<usize> {
        let m = self.docs[self.active].model.as_ref()?;
        let (anchor, radius) = sphere(&m.scene);
        let aspect = f64::from(rect.width() / rect.height().max(1.0));
        let (vp, _) = self.docs[self.active].camera.matrices(anchor, aspect, radius);
        let project = |point| on_screen(&vp, point - anchor, rect);
        m.loft_profiles
            .iter()
            .enumerate()
            .filter(|(_, p)| self.loft_can_pick(&p.name))
            .flat_map(|(i, p)| {
                p.screen(&project).map(move |[a, b]| {
                    let d = b - a;
                    let t = ((cursor - a).dot(d) / d.length_sq().max(f32::MIN_POSITIVE)).clamp(0.0, 1.0);
                    (i, (a + d * t).distance(cursor))
                })
            })
            .filter(|(_, distance)| *distance < 8.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }

    /// Picking an origin plane or a face, for a sketch or to look at: the nearest under the
    /// cursor; a click takes it. For a sketch XY is picked from the start, and Enter or a right
    /// click takes it; Esc gives up.
    fn pick_input(&mut self, ui: &egui::Ui, rect: egui::Rect, r: &egui::Response, offset: Option<(f64, f64)>) {
        let aspect = f64::from(rect.width() / rect.height().max(1.0));
        self.toggle_uses(ui, rect, r, offset, aspect);
        let mut chosen = None;
        let work = self.work_planes();
        // The extrusion's wait for a sketch also takes an end of sheet metal clicked: a flange.
        let waiting = self.waits_for_sketch();
        if self.docs[self.active].picking.is_none() && !waiting {
            self.docs[self.active].under = None;
        }
        let d = &mut self.docs[self.active];
        if let (Some(purpose), Some(m)) = (d.picking.or(waiting.then_some(Purpose::Flange)), &d.model) {
            let half = (f64::from(rect.width()) * 0.5, f64::from(rect.height()) * 0.5);
            let size = crate::origin::half(m.scene.bounds);
            let squares: Vec<crate::origin::Square> = work.iter().map(|(_, s)| s.clone()).collect();
            // A work plane through points: the point nearest the cursor within a few pixels.
            let spot = match (purpose, offset) {
                (Purpose::Plane | Purpose::Axis, Some((x, y))) => {
                    let (anchor, radius) = sphere(&m.scene);
                    let (vp, _) = d.camera.matrices(anchor, aspect, radius);
                    let cursor = rect.center() + egui::vec2(x as f32, y as f32);
                    m.spots
                        .iter()
                        .enumerate()
                        .filter(|(_, (spot, _))| if purpose == Purpose::Plane { spot["axis_only"] != true } else { spot["point"].is_string() })
                        .filter_map(|(k, (_, p))| Some((k, on_screen(&vp, *p - anchor, rect)?.distance(cursor))))
                        .filter(|&(_, d)| d < 8.0)
                        .min_by(|a, b| a.1.total_cmp(&b.1))
                        .map(|(k, _)| k)
                }
                _ => None,
            };
            // Or else a line of a sketch, unless points are being picked.
            let line = match (purpose, offset) {
                (Purpose::Plane | Purpose::Flange, Some((x, y))) if purpose == Purpose::Flange || d.plane_points.is_empty() => {
                    let (anchor, radius) = sphere(&m.scene);
                    let (vp, _) = d.camera.matrices(anchor, aspect, radius);
                    let cursor = rect.center() + egui::vec2(x as f32, y as f32);
                    m.lines
                        .iter()
                        .enumerate()
                        .filter_map(|(k, l)| {
                            let (a, b) = (on_screen(&vp, l.ends[0] - anchor, rect)?, on_screen(&vp, l.ends[1] - anchor, rect)?);
                            let d = b - a;
                            let t = ((cursor - a).dot(d) / d.length_sq().max(f32::MIN_POSITIVE)).clamp(0.0, 1.0);
                            Some((k, (a + d * t).distance(cursor)))
                        })
                        .filter(|&(_, d)| d < 6.0)
                        .min_by(|a, b| a.1.total_cmp(&b.1))
                }
                _ => None,
            };
            d.under = offset.and_then(|(x, y)| {
                if let Some(k) = spot {
                    return Some(Under::Spot(k));
                }
                if purpose == Purpose::Plane
                    && let Some((k, _)) = line
                {
                    return Some(Under::Line(k));
                }
                let (anchor, radius) = sphere(&m.scene);
                let (origin, dir) = d.camera.ray(x / half.0, -y / half.1, aspect, anchor, radius);
                if purpose == Purpose::Flange {
                    // An end by its edge, within a few pixels, as a flange is picked in Inventor;
                    // else the narrow end face itself under the cursor.
                    let (anchor, radius) = sphere(&m.scene);
                    let (vp, _) = d.camera.matrices(anchor, aspect, radius);
                    let cursor = rect.center() + egui::vec2(x as f32, y as f32);
                    let near = m
                        .ends
                        .iter()
                        .filter_map(|(k, face, [a, b])| {
                            let (a, b) = (on_screen(&vp, *a - anchor, rect)?, on_screen(&vp, *b - anchor, rect)?);
                            let d = b - a;
                            let t = ((cursor - a).dot(d) / d.length_sq().max(f32::MIN_POSITIVE)).clamp(0.0, 1.0);
                            Some((*k, *face, (a + d * t).distance(cursor)))
                        })
                        .filter(|e| e.2 < 6.0)
                        .min_by(|a, b| a.2.total_cmp(&b.2));
                    if let Some((k, distance)) = line
                        && d.picking == Some(Purpose::Flange)
                        && near.is_none_or(|(_, _, edge_distance)| distance < edge_distance)
                    {
                        return Some(Under::Line(k));
                    }
                    if let Some((body, face, _)) = near {
                        return Some(Under::Face(crate::scene::Hit { distance: 0.0, body, face, normal: datum_math::Vec3::ZERO }));
                    }
                    // Else a face with a contour to take.
                    return m.scene.pick(origin, dir).filter(|f| m.contours.iter().any(|(k, c)| *k == f.body && c.face == f.face)).map(Under::Face);
                }
                // Trimming takes a work plane only: the nearest along the ray.
                if purpose == Purpose::Trim {
                    let keep: Vec<usize> = (0..work.len()).filter(|&k| is_work_plane(&m.inspect, &work[k].0)).collect();
                    let own: Vec<crate::origin::Square> = keep.iter().map(|&k| squares[k].clone()).collect();
                    return crate::origin::hit(&own, origin, dir, size).map(|(_, j)| Under::Work(keep[j]));
                }
                // A face of a body; off the bodies, the nearest origin or work plane along the ray.
                // The planes are larger than the model: the nearest would be a plane in front of
                // the face aimed at, and there is room to take a plane beside the bodies.
                if purpose == Purpose::Axis {
                    return m
                        .scene
                        .pick(origin, dir)
                        .filter(|f| {
                            m.bodies
                                .get(f.body)
                                .and_then(|name| m.feature_values.get(name))
                                .and_then(|value| value.body())
                                .and_then(|b| b.faces().binary_search_by_key(&f.face, |face| face.id).ok().map(|i| b.faces()[i].surface))
                                .is_some_and(|surface| matches!(surface, datum_brep::Surface::Cylinder(_)))
                        })
                        .map(Under::Face);
                }
                if let Some(f) = m.scene.pick(origin, dir) {
                    if purpose == Purpose::Mirror
                        && !m
                            .bodies
                            .get(f.body)
                            .filter(|name| d.mirror.as_ref().is_none_or(|form| form.name != name.as_str()))
                            .and_then(|name| m.feature_values.get(name))
                            .and_then(|value| value.body())
                            .and_then(|b| b.faces().binary_search_by_key(&f.face, |face| face.id).ok().map(|i| b.faces()[i].surface))
                            .is_some_and(|surface| surface.plane().is_some())
                    {
                        return None;
                    }
                    return Some(Under::Face(f));
                }
                let first = crate::origin::hit(&crate::origin::origin_squares(), origin, dir, size);
                let planes = crate::origin::hit(&squares, origin, dir, size);
                let (first, planes) = (first.map(|(t, k)| (t, Under::Origin(k))), planes.map(|(t, k)| (t, Under::Work(k))));
                [first, planes].into_iter().flatten().min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, u)| u)
            });
            // A face under the cursor (an edge has no normal): the contour of it nearest the cursor.
            d.contour = match (purpose, d.under, offset) {
                (Purpose::Flange, Some(Under::Face(f)), Some((x, y))) if f.normal != datum_math::Vec3::ZERO => {
                    let (anchor, radius) = sphere(&m.scene);
                    let (origin, dir) = d.camera.ray(x / half.0, -y / half.1, aspect, anchor, radius);
                    let on_body = m.contours.iter().filter(|(k, _)| *k == f.body).map(|(_, c)| c);
                    crate::uses::nearest_contour(on_body, f.face, origin + dir * f.distance)
                        .map_or_else(Vec::new, |c| c.edges.iter().map(|e| e.0).collect())
                }
                _ => Vec::new(),
            };
            if r.clicked() {
                chosen = d.under.map(|u| (purpose, u));
            } else if purpose == Purpose::Sketch && (r.secondary_clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                chosen = Some((purpose, Under::Origin(crate::origin::FIRST)));
            }
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                // The edges picked stay when a face of the flange's target was being picked (D305).
                if purpose == Purpose::Flange {
                    d.flange_edges.clear();
                }
                d.picking = None;
                d.plane_points.clear();
                d.branch_main = None;
                if purpose == Purpose::Mirror {
                    d.mirror_target = None;
                    chosen = None;
                }
            } else if d.picking == Some(Purpose::Flange) && !d.flange_edges.is_empty() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                self.open_flange();
            }
        }
        // A click on a body in 3D (no pick asked for) takes its part for the toolbar's material and
        // rule, and brings its flat pattern forward (D164).
        if self.docs[self.active].picking.is_none()
            && !waiting
            && self.docs[self.active].selection_mode == SelectionMode::Bodies
            && self.sketch_in_3d().is_none()
            && r.clicked()
        {
            let d = &mut self.docs[self.active];
            if let (Some(m), Some((x, y))) = (&d.model, offset) {
                let (anchor, radius) = sphere(&m.scene);
                let (origin, dir) = d.camera.ray(x / (f64::from(rect.width()) * 0.5), -y / (f64::from(rect.height()) * 0.5), aspect, anchor, radius);
                let hit = m.scene.pick(origin, dir);
                let named = hit.and_then(|f| m.bodies.get(f.body)).cloned();
                // A body is named by its last feature, its part by the first.
                let part = hit.and_then(|f| m.begun.get(f.body)).cloned();
                d.part = part.filter(|n| m.inspect["parts"].as_array().into_iter().flatten().any(|p| p["part"] == *n));
                // Whether the pane is open is not known here: the dock is out of `self` while the
                // panes are drawn. A pane opened later shows the body clicked last.
                if let Some(n) = named.filter(|n| m.flats.iter().any(|(f, _)| f == n)) {
                    d.flat.chosen = Some(n);
                }
            }
        }
        // What a pick refers to in a feature: an origin plane, a work plane, a body's face.
        let body = |v: &Self, f: crate::scene::Hit| v.docs[v.active].model.as_ref().map(|m| m.bodies[f.body].clone());
        match chosen {
            Some((Purpose::Axis, under)) => {
                let (input, support) = match under {
                    Under::Face(f) => (body(self, f), json!({"face": format!("{:?}", f.face)})),
                    Under::Spot(k) => {
                        let Some((spot, _)) = self.docs[self.active].model.as_ref().and_then(|m| m.spots.get(k)) else { return };
                        (spot["of"].as_str().map(str::to_owned), json!({"point": spot["point"]}))
                    }
                    _ => return,
                };
                let Some(input) = input else { return };
                self.docs[self.active].picking = None;
                self.docs[self.active].under = None;
                self.send(Request::Command("add", json!({"name": self.feature_name("axis"), "op": "axis", "inputs": [input], "support": support})));
            }
            Some((Purpose::Sketch, Under::Origin(k))) => self.new_sketch(crate::origin::sketch_fields(k)),
            Some((Purpose::Sketch, Under::Work(k))) => self.new_sketch(json!({"inputs": [work[k].0]})),
            Some((Purpose::Sketch, Under::Face(f))) => {
                let fields = json!({"inputs": [body(self, f)], "face": format!("{:?}", f.face)});
                self.new_sketch(fields);
            }
            // A third point picked: the plane through the three, its offset 0.
            Some((Purpose::Plane, Under::Spot(k))) => {
                let Some(spot) = self.docs[self.active].model.as_ref().and_then(|m| m.spots.get(k).cloned()) else { return };
                if !self.docs[self.active].plane_points.iter().any(|(s, _)| *s == spot.0) {
                    self.docs[self.active].plane_points.push(spot);
                }
                if self.docs[self.active].plane_points.len() == 3 {
                    self.docs[self.active].plane_draft = Some((through_points(&self.docs[self.active].plane_points), "0".into()));
                    self.docs[self.active].plane_points.clear();
                    self.docs[self.active].picking = None;
                }
            }
            // A line picked: the plane through it, square to its sketch.
            Some((Purpose::Plane, Under::Line(k))) => {
                self.docs[self.active].plane_draft = self.docs[self.active].model.as_ref().and_then(|m| m.lines.get(k)).map(PlaneLine::plane_draft);
                self.docs[self.active].picking = None;
            }
            // Points and lines are picked for a work plane alone.
            Some((Purpose::Sketch | Purpose::Look, Under::Spot(_) | Under::Line(_))) => {}
            Some((Purpose::Flange, Under::Line(k))) => {
                let ray = offset.and_then(|(x, y)| {
                    let d = &self.docs[self.active];
                    let (anchor, radius) = sphere(&d.model.as_ref()?.scene);
                    Some(d.camera.ray(x / (f64::from(rect.width()) * 0.5), -y / (f64::from(rect.height()) * 0.5), aspect, anchor, radius))
                });
                self.open_bend(k, ray);
            }
            // An end clicked: alone it is the selection; with Shift or Ctrl it is added or left.
            Some((Purpose::Flange, Under::Face(f))) => {
                let Some(feature) = body(self, f) else { return };
                if self.docs[self.active].extrusion.is_some() {
                    self.docs[self.active].extrusion = None;
                    self.docs[self.active].flange_edges.clear();
                }
                self.docs[self.active].picking = Some(Purpose::Flange);
                // An edge, or all the contour of the face under the cursor.
                let picks: Vec<(String, datum_brep::TopoId)> = if self.docs[self.active].contour.is_empty() {
                    vec![(feature.clone(), f.face)]
                } else {
                    self.docs[self.active].contour.iter().map(|&e| (feature.clone(), e)).collect()
                };
                let same_body = self.docs[self.active].flange_edges.first().is_none_or(|(b, _)| *b == feature);
                let adding = crate::select::adding(&ui.input(|i| i.modifiers)) && same_body;
                crate::select::click(&mut self.docs[self.active].flange_edges, picks, adding);
            }
            Some((Purpose::Flange, _)) => {}
            // A face of another body for the open flange form to reach (D305).
            Some((Purpose::FlangeFace, Under::Face(f))) => {
                let Some(feature) = body(self, f) else { return };
                self.docs[self.active].picking = None;
                if let Some(g) = self.docs[self.active].flange.as_mut() {
                    g.face = Some((feature, format!("{:?}", f.face)));
                }
            }
            Some((Purpose::FlangeFace, _)) => {}
            Some((Purpose::Trim, Under::Work(k))) => self.open_trim(work[k].0.clone()),
            Some((Purpose::Trim, _)) => {}
            Some((Purpose::Mirror, under)) => {
                let Some(target) = self.docs[self.active].mirror_target.take() else { return };
                let (plane, label) = match under {
                    Under::Origin(k) => {
                        let base = datum_ops::OriginPlane::ALL[k];
                        (json!({"base": base}), base.name().to_string())
                    }
                    Under::Work(k) => (json!({"inputs": [work[k].0]}), work[k].0.clone()),
                    Under::Face(f) => {
                        let Some(holder) = body(self, f) else { return };
                        let face = json!(format!("{:?}", f.face));
                        let plane = if holder == target.body { json!({"face": face}) } else { json!({"inputs": [holder], "face": face}) };
                        (plane, self.i18n.t("mirror-face", "face").to_string())
                    }
                    Under::Spot(_) | Under::Line(_) => return,
                };
                self.open_mirror(target, plane, label);
            }
            Some((Purpose::Branch, Under::Face(f))) => self.branch_click(f.body),
            Some((Purpose::Branch, _)) => {}
            Some((Purpose::Plane, under)) => {
                let from = match under {
                    Under::Origin(k) => json!({"base": datum_ops::OriginPlane::ALL[k]}),
                    Under::Work(k) => json!({"inputs": [work[k].0]}),
                    Under::Face(f) => json!({"inputs": [body(self, f)], "face": format!("{:?}", f.face)}),
                    Under::Spot(_) | Under::Line(_) => return,
                };
                self.docs[self.active].plane_draft = Some((from, "10".into()));
                self.docs[self.active].plane_points.clear();
                self.docs[self.active].picking = None;
            }
            Some((Purpose::Look, under)) => {
                let forward = self.docs[self.active].camera.axes().2;
                let normal = match under {
                    Under::Face(f) => f.normal,
                    Under::Origin(k) => crate::origin::origin_squares()[k].normal_towards(forward),
                    Under::Work(k) => work[k].1.normal_towards(forward),
                    Under::Spot(_) | Under::Line(_) => return,
                };
                self.docs[self.active].turn = Some(crate::cube::Turn::toward(&self.docs[self.active].camera, normal, ui.input(|i| i.time), false));
                self.docs[self.active].picking = None;
                ui.ctx().request_repaint();
            }
            None => {}
        }
    }

    /// Whether the extrusion form waits for a sketch to be clicked in the tree.
    fn waits_for_sketch(&self) -> bool {
        self.docs[self.active].picking.is_none() && self.docs[self.active].extrusion.as_ref().is_some_and(|x| x.sketch.is_none())
    }

    /// The model's work planes (D150) that are made, by feature, as squares about the model.
    fn work_planes(&self) -> Vec<(String, crate::origin::Square)> {
        let Some(m) = &self.docs[self.active].model else { return Vec::new() };
        let near = m.scene.anchor();
        m.inspect["features"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| {
                let name = f["name"].as_str()?;
                let plane: datum_ops::SketchPlane = serde_json::from_value(f["status"]["plane"].clone()).ok()?;
                Some((name.to_string(), crate::origin::square(name, &plane, near)))
            })
            .collect()
    }

    /// The fillet presets' editor in a window of its own (D284): the radiuses and the chamfer
    /// sizes typed in; OK parses them, applies at once and writes them into `settings.json`.
    fn presets_window(&mut self, ctx: &egui::Context, frame: Option<&eframe::Frame>) {
        let Some(mut ed) = self.fillet_presets_editor.take() else { return };
        let (mut close, mut save) = (false, false);
        let title = self.i18n.t("presets-title", "Fillet presets");
        let close_requested = self.native_windows.show(
            ctx,
            frame,
            native_windows::Target { id: egui::ViewportId::from_hash_of("fillet_presets"), key: "fillet_presets" },
            title,
            egui::vec2(360.0, 420.0),
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let width = 70.0;
                    ui.heading(self.i18n.t("presets-fillet", "Fillet radiuses"));
                    let mut gone = None;
                    for (i, row) in ed.fillet.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(row).desired_width(width));
                            if ui.button("\u{2212}").clicked() {
                                gone = Some(i);
                            }
                        });
                    }
                    if let Some(i) = gone {
                        ed.fillet.remove(i);
                    }
                    if ui.button(self.i18n.t("presets-add", "Add")).clicked() {
                        ed.fillet.push(String::new());
                    }
                    ui.separator();
                    ui.heading(self.i18n.t("presets-chamfer", "Chamfer sizes (the second waits for the geometry)"));
                    let mut gone = None;
                    for (i, (a, b)) in ed.chamfer.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(a).desired_width(width));
                            ui.label("x");
                            ui.add(egui::TextEdit::singleline(b).desired_width(width));
                            if ui.button("\u{2212}").clicked() {
                                gone = Some(i);
                            }
                        });
                    }
                    if let Some(i) = gone {
                        ed.chamfer.remove(i);
                    }
                    if ui.button(self.i18n.t("presets-add", "Add")).clicked() {
                        ed.chamfer.push((String::new(), String::new()));
                    }
                    if let Some(e) = &ed.error {
                        ui.colored_label(egui::Color32::from_rgb(220, 40, 40), e.clone());
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button(self.i18n.t("ok", "OK")).clicked() {
                            save = true;
                        }
                        if ui.button(self.i18n.t("cancel", "Cancel")).clicked() {
                            close = true;
                        }
                    });
                });
            },
        );
        close |= close_requested;
        if save {
            match ed.parse() {
                Ok((fillet, chamfer)) => {
                    let sections = [
                        ("fillet_presets".to_string(), crate::settings::fillet_json(&fillet)),
                        ("chamfer_presets".to_string(), crate::settings::chamfer_json(&chamfer)),
                    ];
                    match crate::settings::path().map(|p| crate::settings::save(&p, &sections)) {
                        None => ed.error = Some(self.i18n.t("presets-no-file", "The settings file is not found").into()),
                        Some(Err(e)) => ed.error = Some(e),
                        Some(Ok(())) => {
                            self.fillet_presets = fillet;
                            self.chamfer_presets = chamfer;
                            self.sync_preset_drafts();
                            close = true;
                        }
                    }
                }
                Err(e) => ed.error = Some(e),
            }
        }
        self.fillet_presets_editor = (!close).then_some(ed);
    }

    /// The settings window (D376): every action with its key in force, the interface's settings
    /// and the settings file, as an editable table of its own. An edit applies at once — as the
    /// menu does — and the sections it touched are written into `settings.json`; what the file
    /// cannot take is said under the table. The window belongs to the window, not to a document.
    fn settings_window(&mut self, ctx: &egui::Context, frame: Option<&eframe::Frame>) {
        let path = crate::settings::path();
        self.settings_window_at(ctx, frame, path.as_deref());
    }

    /// [`Self::settings_window`], the settings file given: the window as the tests open it.
    fn settings_window_at(&mut self, ctx: &egui::Context, frame: Option<&eframe::Frame>, path: Option<&Path>) {
        use crate::table::SettingsSection;
        let Some(mut ed) = self.settings_editor.take() else {
            self.settings_capture = None;
            return;
        };
        let section = self.settings_tab;
        if section == SettingsSection::Keys {
            if let Some(message) = self.settings_capture_step(ctx, path) {
                ed.error = Some(message);
            }
        } else {
            self.settings_capture = None;
        }
        let title = self.i18n.t("settings-title", "Settings…");
        let table = crate::table::settings(ctx, &self.keys, &self.settings_state(path), section, &self.i18n);
        let width = datum_table::layout(&table).size()[0] as f32 * crate::table::SCALE * self.table_zoom + 40.0;
        let (keys, i18n) = (&self.keys, &self.i18n);
        let hover = |row: usize, column: usize| -> String {
            match row.checked_sub(1).and_then(|k| ACTIONS.get(k)) {
                Some(a) if column == 3 => keys.hint(ctx, i18n, a.act),
                _ => String::new(),
            }
        };
        let prompt = i18n.t("settings-capture", "Press a key combination…");
        let capture_cell = |row: usize, column: usize| column == 1 && (1..=ACTIONS.len()).contains(&row);
        let capture = crate::table::Capture { cell: &capture_cell, at: self.settings_capture.map(|row| ((row, 1), prompt)) };
        let keys_tab = section == SettingsSection::Keys;
        // Language and theme are words of the settings file: their cells offer the set rather
        // than typed text (D377).
        let choices = |row: usize, column: usize| -> Vec<String> {
            match (section, column, row) {
                (SettingsSection::Interface, 1, 1) => crate::i18n::languages().into_iter().map(|(code, _)| code.to_string()).collect(),
                (SettingsSection::Interface, 1, 2) => crate::settings::THEMES.iter().map(|(word, _)| (*word).to_string()).collect(),
                _ => Vec::new(),
            }
        };
        let extra = crate::table::Extra {
            hover: keys_tab.then_some(&hover as &dyn Fn(usize, usize) -> String),
            capture: keys_tab.then_some(&capture),
            choices: (!keys_tab).then_some(&choices as &dyn Fn(usize, usize) -> Vec<String>),
        };
        let editable = |row: usize, column: usize| crate::table::editable_settings(section, row, column);
        let exists = path.is_some_and(|p| p.exists());
        let (mut open, mut create, mut tab, mut out) = (false, false, None, Default::default());
        let closed = self.native_windows.show(
            ctx,
            frame,
            native_windows::Target { id: egui::ViewportId::from_hash_of("table.settings"), key: crate::table::Source::Settings.window_key() },
            title,
            egui::vec2(width, 500.0),
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for (s, label) in [
                            (SettingsSection::Keys, i18n.t("settings-tab-keys", "Hotkeys")),
                            (SettingsSection::Interface, i18n.t("settings-tab-interface", "Interface")),
                        ] {
                            if ui.selectable_label(section == s, label).clicked() {
                                tab = Some(s);
                            }
                        }
                    });
                    if section == SettingsSection::Interface {
                        ui.horizontal(|ui| {
                            open = ui.add_enabled(exists, egui::Button::new(self.i18n.t("settings-open-file", "Open file"))).clicked();
                            create = ui
                                .add_enabled(!exists && path.is_some(), egui::Button::new(self.i18n.t("settings-create-file", "Create file")))
                                .clicked();
                        });
                    }
                    out = ed.show(ui, &table, &editable, self.table_zoom, &self.i18n, &extra);
                });
            },
        );
        if let Some(section) = tab {
            self.settings_tab = section;
            self.settings_capture = None;
        }
        // A key cell taken by a double click waits for the key; the prompt shows meanwhile.
        if let Some((row, _)) = out.start_capture
            && (1..=ACTIONS.len()).contains(&row)
        {
            self.settings_capture = Some(row);
        }
        let acted = !out.edits.is_empty() || open || create;
        if acted {
            ed.error = self.settings_commands(ctx, path, section, &out.edits, open, create);
        }
        self.settings_editor = (!closed).then_some(ed);
        if closed {
            self.settings_capture = None;
        }
    }

    /// One step of the settings window's key capture (D376): the first key pressed for the
    /// captured cell stands, consumed so the table does not type it; Esc, a click or a lost focus
    /// cancels. Returns what to say under the table: a key taken from another action.
    fn settings_capture_step(&mut self, ctx: &egui::Context, path: Option<&Path>) -> Option<String> {
        let row = self.settings_capture?;
        if ctx.input(|i| i.viewport().focused == Some(false) || i.pointer.any_pressed()) {
            self.settings_capture = None;
            return None;
        }
        let mut captured = None;
        let mut escape = false;
        ctx.input_mut(|i| {
            let mut kept = Vec::with_capacity(i.events.len());
            for event in std::mem::take(&mut i.events) {
                if captured.is_none()
                    && !escape
                    && let egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. } = &event
                {
                    if *key == egui::Key::Escape {
                        escape = true;
                    } else {
                        captured = Some(egui::KeyboardShortcut::new(*modifiers, *key));
                    }
                    continue;
                }
                kept.push(event);
            }
            i.events = kept;
        });
        if escape {
            self.settings_capture = None;
            return None;
        }
        let captured = captured?;
        self.settings_capture = None;
        let text = ctx.format_shortcut(&captured);
        let (taken, error) = self.settings_apply_changes(ctx, path, crate::table::SettingsSection::Keys, &[(row, 1, text.clone())]);
        let names: Vec<String> = taken.iter().map(|a| format!("`{}`", a.action().name)).collect();
        let conflict = (!names.is_empty()).then(|| {
            self.i18n.f("settings-taken-from", "{ $key } is taken from { $names }", &[("key", &format!("`{text}`")), ("names", &names.join(", "))])
        });
        error.or(conflict)
    }

    /// The settings as the window shows them (D376), `file` being the settings file.
    fn settings_state<'a>(&'a self, file: Option<&'a Path>) -> crate::table::SettingsState<'a> {
        crate::table::SettingsState {
            language: &self.language,
            theme: crate::settings::word(self.theme),
            table_zoom: self.table_zoom,
            fillet_presets: &self.fillet_presets,
            chamfer_presets: &self.chamfer_presets,
            file,
        }
    }

    /// What the settings window does after its table drew: the edits applied and the sections
    /// they touched written into the settings at `path`, then the file buttons. The last error is
    /// what the window says; none: all stands.
    fn settings_commands(
        &mut self,
        ctx: &egui::Context,
        path: Option<&Path>,
        section: crate::table::SettingsSection,
        edits: &[crate::table::Edit],
        open: bool,
        create: bool,
    ) -> Option<String> {
        let error = self.settings_apply(ctx, path, section, edits);
        if let Some(p) = path {
            if open && let Err(e) = crate::settings::open(p) {
                return Some(e);
            }
            if create && let Err(e) = crate::settings::save(p, &[]) {
                return Some(e);
            }
        }
        error
    }

    /// Applies the edits of the settings table (D376) to the window's state at once and writes
    /// the sections they changed. A value the file cannot take changes nothing.
    fn settings_apply(
        &mut self,
        ctx: &egui::Context,
        path: Option<&Path>,
        section: crate::table::SettingsSection,
        edits: &[crate::table::Edit],
    ) -> Option<String> {
        self.settings_apply_changes(ctx, path, section, edits).1
    }

    /// [`Self::settings_apply`], with the actions a key was taken from: what the window says when
    /// a captured combination was another action's.
    fn settings_apply_changes(
        &mut self,
        ctx: &egui::Context,
        path: Option<&Path>,
        section: crate::table::SettingsSection,
        edits: &[crate::table::Edit],
    ) -> (Vec<Act>, Option<String>) {
        use crate::table::Change;
        let (changes, error) = {
            let state = self.settings_state(path);
            crate::table::settings_edits(section, &self.keys, &state, edits, &self.i18n)
        };
        let mut taken = Vec::new();
        let mut touched = std::collections::BTreeSet::new();
        for change in changes {
            match change {
                Change::Key(act, key) => {
                    taken.extend(self.keys.set(act, key));
                    touched.insert("keys");
                }
                Change::Language(code) => {
                    self.set_language(&code);
                    touched.insert("language");
                }
                Change::Theme(word) => {
                    if let Some(pref) = crate::settings::theme(&word) {
                        self.set_theme(ctx, pref);
                        touched.insert("theme");
                    }
                }
                Change::Zoom(zoom) => {
                    self.table_zoom = zoom;
                    touched.insert("table");
                }
                Change::Fillet(presets) => {
                    self.fillet_presets = presets;
                    self.sync_preset_drafts();
                    touched.insert("fillet_presets");
                }
                Change::Chamfer(presets) => {
                    self.chamfer_presets = presets;
                    self.sync_preset_drafts();
                    touched.insert("chamfer_presets");
                }
            }
        }
        let sections: Vec<(String, Json)> = touched.into_iter().map(|name| (name.to_string(), self.settings_section(name))).collect();
        let written = if sections.is_empty() {
            None
        } else {
            match path {
                Some(p) => crate::settings::save(p, &sections).err(),
                None => Some(self.i18n.t("presets-no-file", "The settings file is not found").to_string()),
            }
        };
        (taken, written.or(error))
    }

    /// Section `name` of `settings.json` as the window's state has it now (D376).
    fn settings_section(&self, name: &str) -> Json {
        match name {
            "keys" => crate::settings::keys_json(&self.keys),
            "language" => json!(self.language),
            "theme" => json!(crate::settings::word(self.theme)),
            "table" => json!({"zoom": self.table_zoom}),
            "fillet_presets" => crate::settings::fillet_json(&self.fillet_presets),
            "chamfer_presets" => crate::settings::chamfer_json(&self.chamfer_presets),
            _ => unreachable!("a section the window does not write"),
        }
    }

    /// The active sketch's draft gets the presets the window has now, as the presets' editor does
    /// (D284).
    fn sync_preset_drafts(&mut self) {
        if let Some(sk) = &mut self.docs[self.active].sketch {
            sk.draft.fillet_presets = self.fillet_presets.clone();
            sk.draft.chamfer_presets = self.chamfer_presets.clone();
        }
    }

    /// The parameters, the materials or the rules of one material in a window of its own (D178,
    /// D134): rebuilt every frame from the model or the library read last, the edits sent as the
    /// side bar sends them. Every document's window is shown, the active tab or not, and its
    /// editor works on its own model.
    fn table_window(&mut self, ctx: &egui::Context, frame: Option<&eframe::Frame>) {
        for i in 0..self.docs.len() {
            self.table_of(i, ctx, frame);
        }
    }

    /// The table window of document `i`, while it has one open. A table whose model is gone (or
    /// whose presets' element is not kept any more) closes: it is not put back.
    fn table_of(&mut self, i: usize, ctx: &egui::Context, frame: Option<&eframe::Frame>) {
        use crate::table::{MATERIALS, RULES, Source, TOOLS};
        let doc_id = self.docs[i].id;
        let Some((source, mut editor)) = self.docs[i].table.take() else { return };
        // The presets are those of the element being kept; the others are the model's or the library's.
        if source == Source::Presets && self.keeping.is_none() || source != Source::Presets && self.docs[i].model.is_none() {
            return;
        }
        let null = Json::Null;
        let d = &mut self.docs[i];
        let inspect = d.model.as_ref().map_or(&null, |m| &m.inspect);
        let element = self.keeping.as_ref().map_or(&null, |k| &k.element);
        let materials: Vec<String> = self.materials.iter().filter_map(|e| e["name"].as_str().map(String::from)).collect();
        if source == Source::Rules && !self.rule_material.as_ref().is_some_and(|s| materials.contains(s)) {
            self.rule_material = materials.first().cloned();
        }
        let selected = self.rule_material.clone();
        let rules: Vec<Json> = self.rules.iter().filter(|r| selected.as_ref().is_some_and(|s| r["material"] == *s)).cloned().collect();
        let (table, title) = match source {
            Source::Parameters => (crate::table::parameters(inspect, &d.new_parameter, &self.i18n), self.i18n.t("table-title", "Parameters")),
            Source::Materials => (
                crate::table::records(&MATERIALS, &self.materials, &self.new_material, &self.i18n),
                self.i18n.t("table-materials-title", "Materials"),
            ),
            Source::Rules => (crate::table::records(&RULES, &rules, &self.new_rule, &self.i18n), self.i18n.t("table-rules-title", "Rules")),
            Source::Tools => (crate::table::records(&TOOLS, &self.tools, &self.new_tool, &self.i18n), self.i18n.t("table-tools-title", "Tools")),
            Source::Presets => (crate::table::presets(element, &self.new_preset, &self.i18n), self.i18n.t("table-presets-title", "Presets")),
            // The settings window is the window's own, never a document's (D376).
            Source::Settings => unreachable!("the settings window is global"),
        };
        let rows = table.rows().len();
        let editable: Box<dyn Fn(usize, usize) -> bool> = match source {
            Source::Parameters => Box::new(crate::table::editable(rows)),
            Source::Materials | Source::Rules | Source::Tools => Box::new(crate::table::editable_records),
            Source::Presets => Box::new(crate::table::editable_presets),
            Source::Settings => unreachable!("the settings window is global"),
        };
        let (mut out, mut picked) = (Default::default(), None);
        let width = datum_table::layout(&table).size()[0] as f32 * crate::table::SCALE * self.table_zoom + 40.0;
        // The window belongs to the document (its id); where it opens is remembered by the source,
        // the same for every tab (D293, D134).
        let closed = self.native_windows.show(
            ctx,
            frame,
            native_windows::Target { id: egui::ViewportId::from_hash_of(("datum_table", doc_id, source.window_key())), key: source.window_key() },
            title,
            egui::vec2(width, 400.0),
            |ui| {
                // The viewport's root draws nothing under its widgets: the theme's panel is its background.
                egui::CentralPanel::default().show(ui, |ui| {
                    if source == Source::Rules {
                        if materials.is_empty() {
                            ui.label(self.i18n.t("table-rules-no-material", "No materials yet: add one in the View menu, Materials"));
                            return;
                        }
                        let rows = (6.0 * ui.spacing().interact_size.y).min(ui.available_height() * 0.3);
                        egui::ScrollArea::vertical().id_salt("datum_rule_materials").max_height(rows).show(ui, |ui| {
                            for name in &materials {
                                if ui.selectable_label(selected.as_ref() == Some(name), name).clicked() {
                                    picked = Some(name.clone());
                                }
                            }
                        });
                        ui.separator();
                    }
                    out = editor.show(ui, &table, &editable, self.table_zoom, &self.i18n, &crate::table::Extra::default());
                });
            },
        );
        if let Some(name) = picked.filter(|n| selected.as_ref() != Some(n)) {
            self.rule_material = Some(name);
            self.new_rule.clear();
        }
        let i18n = &self.i18n;
        let library = |rec, elements: &[Json], base, pending: &mut crate::table::Pending| {
            let (mut sent, error) = crate::table::record_requests(rec, elements, &base, pending, &out.edits, i18n);
            sent.extend(crate::table::remove_record_requests(rec, elements, &out.delete));
            (sent, error)
        };
        let (mut sent, error) = match (source, &selected) {
            (Source::Parameters, _) => {
                let (mut sent, error) = crate::table::parameter_requests(inspect, &mut d.new_parameter, &out.edits, i18n);
                sent.extend(crate::table::remove_requests(inspect, &out.delete));
                (sent, error)
            }
            (Source::Presets, _) => {
                let Some(k) = &mut self.keeping else { return };
                let parameters = (!out.edits.is_empty() && k.element.get("forming").is_some()).then(|| k.element["parameters"].clone());
                let error = crate::table::preset_edits(&mut k.element, &mut self.new_preset, &out.edits, i18n);
                crate::table::remove_presets(&mut k.element, &out.delete);
                if parameters.is_some_and(|parameters| parameters != k.element["parameters"]) {
                    k.refresh_stamp_preview();
                }
                (Vec::new(), error)
            }
            (Source::Materials, _) => library(&MATERIALS, &self.materials, json!({}), &mut self.new_material),
            (Source::Rules, Some(material)) => library(&RULES, &rules, json!({"material": material}), &mut self.new_rule),
            (Source::Rules, None) => Default::default(),
            (Source::Tools, _) => library(&TOOLS, &self.tools, json!({"kind": "roll"}), &mut self.new_tool),
            (Source::Settings, _) => unreachable!("the settings window is global"),
        };
        if !out.edits.is_empty() {
            editor.error = error;
        }
        for r in sent.drain(..) {
            self.send_to(i, r);
        }
        self.docs[i].table = (!closed).then_some((source, editor));
    }

    fn selected_flange_path(&self) -> Option<(&str, Option<&str>)> {
        let d = &self.docs[self.active];
        if d.sketch.is_some() || d.picking == Some(Purpose::Flange) || !d.flange_edges.is_empty() {
            return None;
        }
        let model = d.model.as_ref()?;
        fn resolve<'a>(model: &Model, names: Vec<&'a str>) -> Option<(&'a str, Option<&'a str>)> {
            let (mut group, mut sketch) = (None, None);
            for name in names {
                if model.edge_group(name).is_some_and(|(body, _)| model.bodies.iter().any(|visible| visible == body)) && group.is_none() {
                    group = Some(name);
                } else if model.feature_values.get(name).is_some_and(|v| v.sketch().is_some()) && sketch.is_none() {
                    sketch = Some(name);
                } else {
                    return None;
                }
            }
            Some((group?, sketch))
        }
        let from_tree = resolve(model, d.tree.selected.iter().chain(&d.tree.additional).map(String::as_str).collect());
        if matches!(from_tree, Some((_, Some(_)))) {
            return from_tree;
        }
        let from_model = d
            .model_selection
            .iter()
            .map(|selected| match selected {
                ModelSelection::Element(name) => Some(name.as_str()),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .and_then(|names| resolve(model, names));
        from_model.or(from_tree)
    }

    /// E: the form of an extrusion at `at`, for the sketch open (left), else the only one not
    /// used yet, else the one clicked in the tree.
    fn extrude(&mut self, at: egui::Pos2) {
        // Ends of sheet metal picked: a flange on them, not an extrusion.
        if self.docs[self.active].sketch.is_none() && !self.docs[self.active].flange_edges.is_empty() {
            self.open_flange();
            return;
        }
        if let Some((group, sketch)) = self.selected_flange_path().map(|(group, sketch)| (group.to_owned(), sketch.unwrap_or_default().to_owned())) {
            let path = self.docs[self.active]
                .model
                .as_ref()
                .ok_or_else(|| "the group's sheet body is missing".to_string())
                .and_then(|m| m.flange_path(&group));
            self.leave();
            self.docs[self.active].flange_edges.clear();
            self.open_flange();
            if let Some(form) = &mut self.docs[self.active].flange {
                form.path = Some((group, path));
                form.profile_sketch = sketch;
            }
            return;
        }
        // The contours selected in the open sketch; with none selected and several regions, they
        // are to be selected first.
        let profiles: Vec<String> = self.docs[self.active].sketch.as_ref().map_or_else(Vec::new, |sk| {
            let keeps = |n: &str| {
                sk.placed.as_ref().is_ok_and(|p| {
                    p.lines
                        .get(n)
                        .map(|l| !l.construction)
                        .or_else(|| p.arcs.get(n).map(|a| !a.construction))
                        .or_else(|| p.circles.get(n).map(|c| !c.construction))
                        .unwrap_or(false)
                })
            };
            sk.selected.iter().filter_map(|p| if let Pick::Curve(n) = p { Some(n.clone()) } else { None }).filter(|n| keeps(n)).collect()
        });
        // On a face or the blank of sheet metal a cut takes all the sketch holds, as a perforation
        // does: closed contours and lines alike (D235). What is not to be cut is construction, or
        // another sketch.
        let cuts_sheet = self.docs[self.active].sketch.as_ref().is_some_and(|sk| matches!(self.plain_kind(Some(&sk.feature)), Kind::SheetCut));
        let chain = self.docs[self.active]
            .sketch
            .as_ref()
            .filter(|_| !cuts_sheet)
            .and_then(|sk| sheet_chain(sk, &profiles, at, self.docs[self.active].sketch_rect));
        let profiles = if chain.is_some() || cuts_sheet { Vec::new() } else { profiles };
        if profiles.is_empty()
            && !cuts_sheet
            && chain.is_none()
            && let Some(sk) = &self.docs[self.active].sketch
            && let Ok(p) = &sk.placed
            && let (regions, chains) = candidates(sk, p)
            && regions + chains.len() > 1
        {
            self.docs[self.active].contour_hint = Some((at, std::time::Instant::now(), Act::Extrude));
            return;
        }
        let sketch = self.sketch_to_use();
        let kind = match chain {
            Some((path, start)) => Kind::Sheet(path, start),
            None => self.plain_kind(sketch.as_deref()),
        };
        let name = self.feature_name(kind.command());
        let mode = if matches!(kind, Kind::SheetCut) && self.adds_by_default(&profiles) { Some("join") } else { None };
        self.docs[self.active].extrusion = Some(Extrusion {
            sketch,
            name,
            profiles,
            depth: "10".into(),
            symmetric: false,
            through: false,
            mode,
            kind,
            flip: false,
            side: datum_ops::Side::Left,
            at,
            sent: None,
            selected: false,
            editing: false,
            picked: None,
            blank_only: false,
        });
    }

    /// Whether the open sketch lies on a blank and its profile `profiles` is off it (`adds_to_blank`).
    fn adds_by_default(&self, profiles: &[String]) -> bool {
        let Some(sk) = self.docs[self.active].sketch.as_ref().filter(|sk| sk.on_blank()) else { return false };
        let Ok(placed) = &sk.placed else { return false };
        let input = sk.json["inputs"][0].as_str();
        let Some((_, Ok(flat))) = self.docs[self.active].model.as_ref().and_then(|m| m.flats.iter().find(|(n, _)| Some(n.as_str()) == input)) else {
            return false;
        };
        let outline: Vec<Vec2> = flat.ends.iter().map(|e| e[0]).collect();
        adds_to_blank(&outline, &profile_points(placed, profiles))
    }

    /// The sketch E and R work on: the one open (left, as the form comes), else the only one drawn
    /// and not used yet.
    fn sketch_to_use(&mut self) -> Option<String> {
        let open = self.docs[self.active].sketch.as_ref().map(|s| s.feature.clone());
        self.leave();
        let features = self.docs[self.active].model.as_ref()?.inspect["features"].as_array().map_or(&[][..], Vec::as_slice);
        let used = |name: &str| {
            features.iter().any(|f| f["op"] != "sketch" && f["inputs"].as_array().is_some_and(|i| i.iter().any(|n| n.as_str() == Some(name))))
        };
        // A sketch of points alone (where a work plane goes through) has nothing to extrude.
        let drawn = |f: &Json| {
            ["lines", "arcs", "circles"].iter().any(|k| f["sketch"][k].as_object().is_some_and(|m| m.values().any(|c| c["construction"] != true)))
        };
        let mut unused = features.iter().filter(|f| f["op"] == "sketch" && drawn(f)).filter_map(|f| f["name"].as_str()).filter(|n| !used(n));
        let lone = unused.next().filter(|_| unused.next().is_none());
        open.or_else(|| lone.map(String::from))
    }

    /// R at `at`: the form of a revolution of the sketch chosen as for E, about a line of it; with
    /// one line beside the axis, rolled sheet metal by the toolbar's sheet rule.
    fn revolve(&mut self, at: egui::Pos2) {
        let found = self.sketch_to_use().and_then(|name| {
            let f = self.docs[self.active].model.as_ref()?.inspect["features"].as_array()?.iter().find(|f| f["name"] == name.as_str())?;
            let sketch = &f["sketch"];
            let lines: BTreeMap<String, bool> = sketch["lines"].as_object()?.iter().map(|(n, l)| (n.clone(), l["construction"] == true)).collect();
            let curved = ["arcs", "circles"].iter().any(|k| sketch[k].as_object().is_some_and(|m| m.values().any(|c| c["construction"] != true)));
            // The axis: the only construction line, else a line with a loose end (not in a contour),
            // else the first.
            let mut construction = lines.iter().filter(|(_, c)| **c).map(|(n, _)| n);
            let ends = |n: &String| ["from", "to"].map(|k| sketch["lines"][n][k].as_str().unwrap_or_default().to_string());
            let mut degree: BTreeMap<String, usize> = BTreeMap::new();
            for n in lines.iter().filter(|(_, c)| !**c).map(|(n, _)| n) {
                ends(n).into_iter().for_each(|p| *degree.entry(p).or_default() += 1);
            }
            for a in sketch["arcs"].as_object().into_iter().flat_map(|m| m.values()).filter(|a| a["construction"] != true) {
                ["from", "to"].iter().filter_map(|e| a[*e].as_str()).for_each(|p| *degree.entry(p.to_string()).or_default() += 1);
            }
            let loose = lines.keys().find(|n| !lines[*n] && ends(n).iter().any(|p| degree.get(p) == Some(&1)));
            let axis = construction.next().filter(|_| construction.next().is_none()).or(loose).or_else(|| lines.keys().next())?.clone();
            let beside = lines.iter().filter(|(n, c)| !**c && **n != axis).count();
            Some((name, lines.into_iter().collect::<Vec<_>>(), axis, beside == 1 && !curved))
        });
        let Some((sketch, lines, axis, single)) = found else {
            self.docs[self.active].contour_hint = Some((at, std::time::Instant::now(), Act::Revolve));
            return;
        };
        self.docs[self.active].flange = None;
        self.docs[self.active].flange_edges.clear();
        self.docs[self.active].picking = None;
        // One line has no closed profile to turn into a body: it can only be rolled, by a rule.
        let turned = if single { Turned::Rolled } else { Turned::Revolve };
        let name = self.feature_name(if turned == Turned::Rolled { "rolled" } else { "revolve" });
        self.docs[self.active].revolve = Some(RevolveForm {
            name,
            sketch,
            lines,
            axis,
            turned,
            angle: "360".into(),
            gap: "2".into(),
            side: datum_ops::Side::Left,
            editing: false,
            picked: None,
            fresh: true,
            sent: None,
        });
    }

    /// The lines of sketch feature `sketch`, with whether each is a construction line.
    fn sketch_lines(&self, sketch: &str) -> Vec<(String, bool)> {
        let features = self.docs[self.active].model.as_ref().and_then(|m| m.inspect["features"].as_array()).map_or(&[][..], Vec::as_slice);
        let f = features.iter().find(|f| f["name"] == sketch);
        f.and_then(|f| f["sketch"]["lines"].as_object())
            .map_or_else(Vec::new, |m| m.iter().map(|(n, l)| (n.clone(), l["construction"] == true)).collect())
    }

    /// The form of feature `name` (a revolution, rolled sheet or trim), opened from the tree with
    /// its values: OK changes it.
    fn reedit(&mut self, name: &str) {
        let Some(f) =
            self.docs[self.active].model.as_ref().and_then(|m| m.inspect["features"].as_array()?.iter().find(|f| f["name"] == name).cloned())
        else {
            return;
        };
        self.leave();
        let input = |k: usize| f["inputs"][k].as_str().unwrap_or_default().to_string();
        match f["op"].as_str() {
            Some(op @ ("revolve" | "rolled")) => {
                let sketch = input(0);
                self.docs[self.active].revolve = Some(RevolveForm {
                    name: name.to_string(),
                    lines: self.sketch_lines(&sketch),
                    sketch,
                    axis: f["axis"].as_str().unwrap_or_default().to_string(),
                    turned: if op == "rolled" { Turned::Rolled } else { Turned::Revolve },
                    angle: if f["angle"].is_null() { "360".into() } else { definition(&f["angle"]) },
                    gap: if f["gap"].is_null() { "2".into() } else { definition(&f["gap"]) },
                    side: serde_json::from_value(f["side"].clone()).unwrap_or(datum_ops::Side::Left),
                    editing: true,
                    picked: None,
                    fresh: true,
                    sent: None,
                });
            }
            Some("mirror" | "mirror_cuts" | "mirror_flange") => {
                let elements = f["op"] != "mirror";
                let support = if elements { f["support"].as_str() } else { f["inputs"].get(1).and_then(Json::as_str) };
                let (plane, plane_label) = if f["auto"] == true {
                    (json!({"auto": true}), self.i18n.t("mirror-auto-plane", "Midplane between the edges").to_string())
                } else if let Some(base) = f["base"].as_str() {
                    (json!({"base": base}), base.to_uppercase())
                } else {
                    let mut plane = json!({});
                    if let Some(face) = f["face"].as_str() {
                        plane["face"] = json!(face);
                    }
                    if let Some(support) = support {
                        plane["inputs"] = json!([support]);
                    }
                    let label = if plane["face"].is_string() { self.i18n.t("mirror-face", "face") } else { support.unwrap_or_default() };
                    (plane, label.to_string())
                };
                let turn: Option<datum_ops::TurnAxis> = serde_json::from_value(f["turn"].clone()).ok().flatten();
                let d = &mut self.docs[self.active];
                let target = feature_targets(&f);
                let prior_selection = elements.then(|| restore_edit_sources(d, &target.sources));
                d.mirror = Some(MirrorForm {
                    name: name.to_string(),
                    target,
                    elements,
                    plane,
                    plane_label,
                    turn: turn.is_some(),
                    axis: turn.unwrap_or(datum_ops::TurnAxis::Y),
                    editing: true,
                    picking_sources: false,
                    prior_selection,
                    sent: None,
                });
            }
            Some("pattern_cuts") => {
                let d = &mut self.docs[self.active];
                let target = feature_targets(&f);
                let prior_selection = Some(restore_edit_sources(d, &target.sources));
                d.cut_pattern = Some(CutPatternForm {
                    at: d.viewport.center(),
                    name: name.to_string(),
                    counts: if f["circular"].is_object() {
                        [definition(&f["circular"]["count"]), "1".into()]
                    } else {
                        ["count_x", "count_y"].map(|key| definition(&f[key]))
                    },
                    circular: f["circular"].is_object(),
                    angle: if f["circular"].is_object() { definition(&f["circular"]["angle"]) } else { "360".into() },
                    axis: f["support"].as_str().map(|feature| PatternAxis {
                        feature: feature.into(),
                        edge: f["circular"]["edge"].as_str().map(String::from),
                        face: f["circular"]["face"].as_str().map(String::from),
                    }),
                    picking_axis: false,
                    instances: PatternInstances::from_feature(&f),
                    steps: ["step_x", "step_y"].map(|key| definition(&f[key])),
                    growth: ["grow_x", "grow_y"].map(|key| f.get(key).map(definition).unwrap_or_default()),
                    input_body: Some(target.body.clone()),
                    target: Some(target),
                    picking: false,
                    prior_selection,
                    editing: true,
                    sent: None,
                });
            }
            Some("trim") => {
                self.docs[self.active].trim =
                    Some(TrimForm { name: name.to_string(), body: input(0), plane: input(1), flip: f["flip"] == true, editing: true, sent: None });
            }
            Some("rib") => {
                self.docs[self.active].rib =
                    Some(RibForm::editing(name.to_string(), input(0), input(1), f["tool"].as_str().map(String::from), f["flip"] == true));
            }
            Some("edge_finish") => self.docs[self.active].edge_finish = Some(EdgeFinishForm::editing(name.to_string(), &f)),
            Some("loft") => {
                self.clear_loft_selection();
                self.docs[self.active].part = Some(name.to_string());
                self.docs[self.active].loft = Some(LoftForm::editing(name.to_string(), &f));
            }
            Some("bend") => {
                let (body_name, sketch_name, line_name) = (input(0), input(1), f["line"].as_str().unwrap_or_default());
                let selection = (|| {
                    let m = self.docs[self.active].model.as_ref().ok_or("No model")?;
                    let body = m.feature_values.get(&body_name).and_then(|v| v.body()).ok_or("The selected body is gone")?;
                    let sketch = m.feature_values.get(&sketch_name).and_then(|v| v.sketch()).ok_or("The selected sketch is gone")?;
                    let ends = line_ends(sketch, line_name).ok_or("The selected sketch line is gone")?;
                    let line = PlaneLine { sketch: sketch_name, line: line_name.to_string(), ends };
                    bend_selection(body_name, body, sketch, line, None)
                })();
                self.docs[self.active].picking = None;
                self.docs[self.active].bend = Some(BendForm {
                    name: name.to_string(),
                    selection,
                    angle: if f["angle"].is_null() { "90".into() } else { definition(&f["angle"]) },
                    flip: f["flip"] == true,
                    editing: true,
                    sent: None,
                });
            }
            Some("flange") => {
                let path = (f["path"] == true).then(|| {
                    let group = input(1);
                    let path = self.docs[self.active].model.as_ref().ok_or_else(|| "No model".to_string()).and_then(|m| m.flange_path(&group));
                    (group, path)
                });
                let profile_sketch = if path.is_some() { input(2) } else { String::new() };
                let height = if path.is_some() && f["height"].is_null() { "20".into() } else { definition(&f["height"]) };
                self.docs[self.active].flange = Some(FlangeForm {
                    path,
                    profile_sketch,
                    picking_profile: false,
                    name: name.to_string(),
                    height,
                    angle: if f["angle"].is_null() { "90".into() } else { definition(&f["angle"]) },
                    flip: f["flip"] == true,
                    round: f["relief"] == "round",
                    flush: f["bend_position"] == "flush",
                    corner: CORNERS.into_iter().find(|c| f["corner"] == *c).unwrap_or("open"),
                    along: f["height_along"] == true,
                    level: f["level_walls"] == true,
                    extent: EXTENTS.into_iter().find(|e| f["extent"]["kind"] == *e).unwrap_or("edge"),
                    a: definition(match f["extent"]["kind"].as_str() {
                        Some("center") => &f["extent"]["width"],
                        Some("offset") => &f["extent"]["offset"],
                        _ => &f["extent"]["start"],
                    }),
                    b: definition(match f["extent"]["kind"].as_str() {
                        Some("offset") => &f["extent"]["width"],
                        _ => &f["extent"]["end"],
                    }),
                    from_end: f["extent"]["from_end"] == true,
                    bend: ["square", "round"].into_iter().find(|b| f["bend_relief"] == *b).unwrap_or("none"),
                    to: WALL_EDGES.map(|e| {
                        let to = &f["to"][e];
                        (
                            to["plane"].as_str().unwrap_or_default().to_string(),
                            if to["gap"].is_null() { String::new() } else { definition(&to["gap"]) },
                        )
                    }),
                    face: f["to_face"]["from"].as_str().zip(f["to_face"]["face"].as_str()).map(|(b, x)| (b.to_string(), x.to_string())),
                    reaches: !f["to_face"].is_null(),
                    gap: if f["to_face"]["gap"].is_null() { String::new() } else { definition(&f["to_face"]["gap"]) },
                    fresh: true,
                    sent: None,
                    editing: true,
                    edges: None,
                });
            }
            Some(op @ ("extrude" | "sheet" | "plate")) => {
                let features = self.docs[self.active].model.as_ref().and_then(|m| m.inspect["features"].as_array().cloned()).unwrap_or_default();
                let is_sketch = |n: &str| features.iter().any(|g| g["name"] == n && g["op"] == "sketch");
                let sketch = f["inputs"].as_array().into_iter().flatten().filter_map(Json::as_str).find(|n| is_sketch(n)).map(String::from);
                let (depth, symmetric) = match op {
                    "sheet" => {
                        let (w, s) = datum_model::sheet_width(&f["z0"], &f["z1"]);
                        (definition(&w), s)
                    }
                    _ => (if f["z1"].is_null() { "10".into() } else { definition(&f["z1"]) }, f["symmetric"] == true),
                };
                let kind = match op {
                    "sheet" => Kind::Sheet(f["path"].as_str().unwrap_or_default().to_string(), f["start"].as_str().map(String::from)),
                    "plate" => Kind::Face,
                    _ if f["wall"] == true => Kind::SheetCut,
                    _ => Kind::Extrusion,
                };
                // A body of its own is written without `mode`.
                let mode = EXTRUDE_MODES.into_iter().chain(["intersect"]).find(|m| f["mode"] == *m).or(Some("new"));
                self.docs[self.active].extrusion = Some(Extrusion {
                    sketch,
                    name: name.to_string(),
                    profiles: f["profiles"].as_array().into_iter().flatten().filter_map(Json::as_str).map(String::from).collect(),
                    depth,
                    symmetric,
                    through: f["through"] == true,
                    mode,
                    kind,
                    flip: f["flip"] == true,
                    side: serde_json::from_value(f["side"].clone()).unwrap_or(datum_ops::Side::Left),
                    at: self.docs[self.active].viewport.center(),
                    sent: None,
                    selected: false,
                    editing: true,
                    picked: None,
                    blank_only: f["blank_only"] == true,
                });
            }
            _ => {}
        }
    }

    /// The feature an open form changes.
    fn edited_feature(&self) -> Option<String> {
        let flange = self.docs[self.active].flange.as_ref().filter(|f| f.editing).map(|f| &f.name);
        let revolve = self.docs[self.active].revolve.as_ref().filter(|f| f.editing).map(|f| &f.name);
        let trim = self.docs[self.active]
            .trim
            .as_ref()
            .filter(|f| f.editing)
            .map(|f| &f.name)
            .or(self.docs[self.active].rib.as_ref().and_then(RibForm::edited));
        let mirror = self.docs[self.active].mirror.as_ref().filter(|f| f.editing).map(|f| &f.name);
        let extrusion = self.docs[self.active].extrusion.as_ref().filter(|f| f.editing).map(|f| &f.name);
        let bend = self.docs[self.active].bend.as_ref().filter(|f| f.editing).map(|f| &f.name);
        flange
            .or(bend)
            .or(revolve)
            .or(trim)
            .or(mirror)
            .or(self.docs[self.active].cut_pattern.as_ref().filter(|f| f.editing).map(|f| &f.name))
            .or(extrusion)
            .or(self.docs[self.active].loft.as_ref().and_then(LoftForm::edited))
            .or(self.docs[self.active].edge_finish.as_ref().and_then(EdgeFinishForm::edited))
            .cloned()
    }

    /// With a form changing a feature, Shift or Ctrl held: what is under the cursor of what the
    /// feature may stand on is lit, and a click takes it in or out (D234).
    fn toggle_uses(&mut self, ui: &egui::Ui, rect: egui::Rect, r: &egui::Response, offset: Option<(f64, f64)>, aspect: f64) {
        self.docs[self.active].toggling = None;
        let adding = crate::select::adding(&ui.input(|i| i.modifiers));
        let editing = self.edited_feature().is_some();
        let d = &mut self.docs[self.active];
        let (Some(m), Some((x, y)), true, true) = (&d.model, offset, adding, editing) else { return };
        if d.flange.as_ref().is_some_and(|f| f.path.is_some()) {
            return;
        }
        let Some(u) = &m.uses else { return };
        let (anchor, radius) = sphere(&m.scene);
        let (vp, _) = d.camera.matrices(anchor, aspect, radius);
        let cursor = rect.center() + egui::vec2(x as f32, y as f32);
        let distance = |[a, b]: [datum_math::Vec3; 2]| {
            let (a, b) = (on_screen(&vp, a - anchor, rect)?, on_screen(&vp, b - anchor, rect)?);
            let d = b - a;
            let t = ((cursor - a).dot(d) / d.length_sq().max(f32::MIN_POSITIVE)).clamp(0.0, 1.0);
            Some((a + d * t).distance(cursor))
        };
        d.toggling = u.nearest(distance, 6.0);
        if !r.clicked() {
            return;
        }
        // No edge there: the contour of the face clicked, if the flange may stand on it.
        if d.toggling.is_none()
            && let Some(f) = d.flange.as_mut()
        {
            let half = (f64::from(rect.width()) * 0.5, f64::from(rect.height()) * 0.5);
            let (origin, dir) = d.camera.ray(x / half.0, -y / half.1, aspect, anchor, radius);
            let Some(hit) = m.scene.pick(origin, dir) else { return };
            let Some(contour) = crate::uses::nearest_contour(u.contours.iter(), hit.face, origin + dir * hit.distance) else { return };
            let now = f.edges.clone().unwrap_or_else(|| u.used_edges.iter().map(|e| format!("{e:?}")).collect());
            if let Some(next) = crate::uses::toggled_contour(&now, contour) {
                f.edges = Some(next);
            }
            return;
        }
        match d.toggling {
            Some(crate::uses::Toggle::Edge(id)) => {
                let now = d.flange.as_ref().and_then(|f| f.edges.clone()).unwrap_or_else(|| u.used_edges.iter().map(|e| format!("{e:?}")).collect());
                if let (Some(next), Some(f)) = (crate::uses::toggled_edge(&now, id), &mut d.flange) {
                    f.edges = Some(next);
                }
            }
            Some(crate::uses::Toggle::Profile(k)) => {
                let next = u.toggled_profile(k);
                if let Some(x) = d.extrusion.as_mut().filter(|_| next.is_some()) {
                    x.picked.clone_from(&next);
                } else if let Some(f) = d.revolve.as_mut().filter(|_| next.is_some()) {
                    f.picked.clone_from(&next);
                }
            }
            None => {}
        }
    }

    /// What a form says of the feature it changes: what it is made of, how much of it, and how to
    /// change that if a click can.
    fn uses_note(&self) -> Option<(String, Option<String>)> {
        let u = self.docs[self.active].model.as_ref()?.uses.as_ref()?;
        let mut note = self.i18n.f("uses-inputs", "Uses: { $names }", &[("names", &u.inputs.join(", "))]);
        let edges = self.docs[self.active].flange.as_ref().and_then(|f| f.edges.as_ref()).map_or(u.used_edges.len(), Vec::len);
        if !u.edges.is_empty() {
            note += " · ";
            note += &self.i18n.f("uses-edges", "edges: { $count }", &[("count", &edges.to_string())]);
        }
        if !u.profiles.is_empty() {
            let used = u.profiles.iter().filter(|p| p.used).count().to_string();
            note += " · ";
            note += &self.i18n.f("uses-profiles", "profiles: { $used } of { $all }", &[("used", &used), ("all", &u.profiles.len().to_string())]);
        }
        let hint =
            (!u.edges.is_empty() || u.profiles.len() > 1).then(|| self.i18n.t("uses-hint", "Shift or Ctrl and a click: add or remove").to_string());
        Some((note, hint))
    }

    /// Drops the revolution form, and the preview it made.
    fn close_revolve(&mut self) {
        if let Some(r) = self.docs[self.active].revolve.take()
            && r.sent.is_some()
        {
            self.send(Request::Preview(None));
        }
    }

    /// The revolution form: the axis, the angle (a body) or the gap and side (rolled sheet), as
    /// numbers or formulas; previewed at every change like the flange's, Enter or OK makes it once
    /// the preview of what it says now is not refused, Esc or Cancel drops it.
    fn revolve_window(&mut self, ctx: &egui::Context) {
        let rule = self.sheet_rule();
        let note = self.uses_note();
        let d = &mut self.docs[self.active];
        let Some(f) = &mut d.revolve else { return };
        let shown = f.params(rule.as_deref());
        let preview = shown.as_ref().and_then(|(_, params)| d.model.as_ref()?.preview.as_ref().filter(|(p, _)| p == params).map(|(_, r)| r));
        let ok = preview.is_some_and(Result::is_ok);
        let (mut add, mut cancel) = (false, false);
        egui::Window::new(self.i18n.label(Act::Revolve))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 60.0))
            .show(ctx, |ui| {
                uses_note(ui, note.as_ref());
                let construction = self.i18n.t("revolve-construction", "construction");
                let show = |n: &str, c: bool| if c { format!("{n} ({construction})") } else { n.to_string() };
                ui.horizontal(|ui| {
                    ui.label(self.i18n.t("revolve-axis", "Axis"));
                    let current = f.lines.iter().find(|(n, _)| *n == f.axis).map_or_else(String::new, |(n, c)| show(n, *c));
                    egui::ComboBox::from_id_salt("datum_revolve_axis").selected_text(current).show_ui(ui, |ui| {
                        for (n, c) in &f.lines {
                            ui.selectable_value(&mut f.axis, n.clone(), show(n, *c));
                        }
                    });
                });
                let hint = self.i18n.t("plane-offset-hint", "number or formula");
                // The angle; rolled sheet a whole turn round also its gap, typed first.
                let rolled_whole = f.turned == Turned::Rolled && f.whole();
                ui.horizontal(|ui| {
                    ui.label(self.i18n.t("revolve-angle", "Angle"));
                    let r = ui.add(egui::TextEdit::singleline(&mut f.angle).desired_width(120.0).hint_text(hint));
                    if !rolled_whole && std::mem::take(&mut f.fresh) {
                        r.request_focus();
                    }
                });
                if rolled_whole {
                    ui.horizontal(|ui| {
                        ui.label(self.i18n.t("revolve-gap", "Gap, mm"));
                        let r = ui.add(egui::TextEdit::singleline(&mut f.gap).desired_width(120.0).hint_text(hint));
                        // Typed at once, as a sketch's dimension is.
                        if std::mem::take(&mut f.fresh) {
                            r.request_focus();
                        }
                    });
                }
                if f.turned == Turned::Rolled {
                    // The rule is the engineer's choice, on the toolbar, never guessed here; a
                    // rolled sheet changed keeps its part's.
                    match &rule {
                        _ if f.editing => {}
                        Some(name) => {
                            ui.horizontal(|ui| {
                                ui.label(self.i18n.t("revolve-rule", "Rule"));
                                ui.label(name);
                            });
                        }
                        None => {
                            ui.colored_label(
                                ui.visuals().warn_fg_color,
                                self.i18n.t(
                                    "revolve-no-rule",
                                    "First choose the material and the sheet rule on the toolbar: the thickness and K-factor come from the rule",
                                ),
                            );
                        }
                    }
                    let side = format!("{}: {}", self.i18n.t("revolve-side", "Side"), side_name(&self.i18n, f.side));
                    if ui.button(side).clicked() {
                        f.side = f.side.next();
                    }
                }
                if let Some(Err(why)) = preview {
                    ui.colored_label(ui.visuals().error_fg_color, why);
                }
                ui.horizontal(|ui| {
                    add = ui.add_enabled(ok, egui::Button::new(self.i18n.t("ok", "OK"))).clicked();
                    cancel = ui.button(self.i18n.t("cancel", "Cancel")).clicked();
                });
            });
        let (enter, esc) = ctx.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
        let Some((command, params)) = f.params(rule.as_deref()) else { return };
        if cancel || esc {
            self.close_revolve();
        } else if (add || enter) && ok && shown.as_ref().is_some_and(|(_, p)| *p == params) {
            self.close_revolve();
            self.send(Request::Command(command, params));
        } else if f.sent.as_ref() != Some(&params) {
            f.sent = Some(params.clone());
            self.send(Request::Preview(Some((command, params))));
        }
    }

    /// What E makes of closed contours of `sketch` (none yet: as if off a face): on a face of a
    /// body, an extrusion, or a cut through the wall of sheet metal; off a face, a plate when a
    /// sheet rule is chosen.
    fn plain_kind(&self, sketch: Option<&str>) -> Kind {
        let features = self.docs[self.active].model.as_ref().and_then(|m| m.inspect["features"].as_array()).map_or(&[][..], Vec::as_slice);
        match sketch {
            Some(s) if Self::on_face(self.docs[self.active].model.as_ref(), s) => {
                if on_sheet(features, s) {
                    Kind::SheetCut
                } else {
                    Kind::Extrusion
                }
            }
            _ if self.sheet_rule().is_some() => Kind::Face,
            _ => Kind::Extrusion,
        }
    }

    /// Whether the sketch feature `sketch` lies on a face of a body, or on its flat blank.
    fn on_face(model: Option<&Model>, sketch: &str) -> bool {
        model.is_some_and(|m| {
            m.inspect["features"].as_array().into_iter().flatten().any(|f| {
                let copy = f["inputs"][0].as_str().is_some_and(|b| is_turned_copy(&m.inspect, b));
                f["name"].as_str() == Some(sketch) && !(f["face"].is_null() && f["flat"].is_null()) && !copy
            })
        })
    }

    /// The first free name of `command` + a number: `extrude1`, `plate2`.
    fn feature_name(&self, command: &str) -> String {
        free_feature_name(self.docs[self.active].model.as_ref().map_or(&Json::Null, |m| &m.inspect), command)
    }

    /// A body clicked while a branch pipe is asked for: the first rolled one is the main pipe, the
    /// second another rolled one makes the branch command.
    fn branch_click(&mut self, clicked: usize) {
        let Some(m) = &self.docs[self.active].model else { return };
        if !rolled_part(m, clicked) {
            return;
        }
        let feature = m.bodies[clicked].clone();
        match self.docs[self.active].branch_main.clone() {
            None => self.docs[self.active].branch_main = Some(feature),
            Some(main) if main == feature => {}
            Some(main) => {
                let params =
                    json!({"main": main, "branch": feature, "hole": self.feature_name("branch_hole"), "saddle": self.feature_name("saddle")});
                self.send(Request::Command("branch", params));
                self.docs[self.active].picking = None;
                self.docs[self.active].under = None;
                self.docs[self.active].branch_main = None;
            }
        }
    }

    /// The feature of the rolled sheet a trim goes to: the only one, else the part clicked last.
    fn trim_body(&self) -> Option<String> {
        let m = self.docs[self.active].model.as_ref()?;
        let rolled =
            |b: &String| m.inspect["features"].as_array().is_some_and(|fs| fs.iter().any(|f| f["name"] == b.as_str() && f["op"] == "rolled"));
        let mut sheets = m.bodies.iter().zip(&m.begun).filter(|(_, b)| rolled(b));
        let first = sheets.next()?;
        match sheets.next() {
            None => Some(first.0.clone()),
            Some(second) => [first, second]
                .into_iter()
                .chain(sheets)
                .find(|(_, b)| self.docs[self.active].part.as_ref() == Some(*b))
                .map(|(body, _)| body.clone()),
        }
    }

    /// The feature a mirror goes from: the only part, else the part clicked last.
    fn mirror_body(&self) -> Option<String> {
        let document = &self.docs[self.active];
        if document.selection_mode != SelectionMode::Bodies {
            return None;
        }
        let m = document.model.as_ref()?;
        let mut parts = m.bodies.iter().zip(&m.begun).filter(|(_, b)| !is_turned_copy(&m.inspect, b));
        let first = parts.next()?;
        match parts.next() {
            None => Some(first.0.clone()),
            Some(second) => {
                [first, second].into_iter().chain(parts).find(|(_, b)| self.docs[self.active].part.as_ref() == Some(*b)).map(|(body, _)| body.clone())
            }
        }
    }

    /// Selected operations must come from one body and may include a single flange for the default plane.
    fn mirror_target(&self) -> Option<(PartTarget, bool)> {
        let d = &self.docs[self.active];
        if d.selection_mode == SelectionMode::Bodies {
            return Some((PartTarget { body: self.mirror_body()?, sources: Vec::new() }, false));
        }
        if d.selection_mode != SelectionMode::Elements {
            return None;
        }
        let target = self.target_on(is_mirror_source, is_grouped_mirror_source, None)?;
        let automatic = mirror_auto(&target, d.model.as_ref()?)?;
        Some((target, automatic))
    }

    fn cut_target(&self, eligible: fn(&Json) -> bool) -> Option<PartTarget> {
        self.target_on(eligible, is_grouped_sheet_source, None)
    }

    fn target_on(&self, eligible: fn(&Json) -> bool, grouped: fn(&Json) -> bool, input: Option<&str>) -> Option<PartTarget> {
        let d = &self.docs[self.active];
        if d.model_selection.is_empty() {
            return None;
        }
        let m = d.model.as_ref()?;
        let features = m.inspect["features"].as_array()?;
        let by_name = |name: &str| features.iter().find(|f| f["name"] == name);
        let sources: Vec<_> = d
            .model_selection
            .iter()
            .filter(|selected| !matches!(selected, ModelSelection::Axis(_) | ModelSelection::CylinderFace(..)))
            .map(|selected| {
                let ModelSelection::Element(name) = selected else { return None };
                let f = by_name(name)?;
                is_sheet_source(f, features, eligible, grouped).then(|| name.clone())
            })
            .collect::<Option<_>>()?;
        if sources.is_empty() {
            return None;
        }
        let current = m.bodies.iter().filter(|_| input.is_none()).map(|body| {
            // While choosing more cuts, the trial body is on screen. Use its committed input
            // so refreshing the selection does not make the pattern its own target.
            d.cut_pattern
                .as_ref()
                .filter(|f| !f.editing && f.name == body.as_str())
                .and_then(|_| m.preview.as_ref()?.0["body"].as_str())
                .unwrap_or(body)
        });
        let mut bodies = input.into_iter().chain(current).filter(|body| {
            let mut history = std::collections::BTreeSet::new();
            let mut current = Some(*body);
            while let Some(name) = current {
                if !history.insert(name) {
                    return false;
                }
                current = by_name(name)
                    .filter(|feature| feature["op"] != "mirror")
                    .and_then(|feature| feature["inputs"][0].as_str())
                    .filter(|input| by_name(input).is_some_and(|f| !matches!(f["op"].as_str(), Some("sketch" | "plane" | "unfold"))));
            }
            sources.iter().filter_map(|name| by_name(name)).flat_map(source_members).all(|name| history.contains(name))
        });
        let body = bodies.next()?;
        if bodies.next().is_some() {
            return None;
        }
        Some(PartTarget { body: body.into(), sources })
    }

    /// Opens the preview across the chosen plane and stops picking.
    fn open_mirror(&mut self, target: PartTarget, plane: Json, plane_label: String) {
        self.close_revolve();
        self.docs[self.active].flange = None;
        self.docs[self.active].flange_edges.clear();
        self.docs[self.active].picking = None;
        self.docs[self.active].under = None;
        if let Some(form) = &mut self.docs[self.active].mirror {
            form.plane = plane;
            form.plane_label = plane_label;
            form.sent = None;
            return;
        }
        let elements = !target.sources.is_empty();
        self.docs[self.active].mirror = Some(MirrorForm {
            name: self.feature_name("mirror"),
            target,
            elements,
            plane,
            plane_label,
            turn: false,
            axis: datum_ops::TurnAxis::Y,
            editing: false,
            picking_sources: false,
            prior_selection: None,
            sent: None,
        });
    }

    /// Drops the mirror form, and the preview it made.
    fn close_mirror(&mut self) {
        let d = &mut self.docs[self.active];
        d.mirror_target = None;
        if d.picking == Some(Purpose::Mirror) {
            d.picking = None;
            d.under = None;
        }
        if let Some(m) = d.mirror.take() {
            if let Some(selection) = m.prior_selection {
                d.model_selection = selection;
            }
            if m.sent.is_some() {
                self.send(Request::Preview(None));
            }
        }
    }

    fn selected_pattern_axis(&self) -> Option<PatternAxis> {
        let d = &self.docs[self.active];
        let model = d.model.as_ref()?;
        let mut axes = d.model_selection.iter().filter_map(|selected| match selected {
            ModelSelection::Axis(name) => Some((name, None)),
            ModelSelection::CylinderFace(body, face) => Some((body, Some(*face))),
            _ => None,
        });
        let (feature, face) = if let Some(axis) = axes.next() {
            axes.next().is_none().then_some(axis)?
        } else {
            let mut axes = d
                .tree
                .selected
                .iter()
                .chain(&d.tree.additional)
                .filter(|name| matches!(model.feature_values.get(*name).map(AsRef::as_ref), Some(datum_ops::Value::Axis(_))));
            let first = axes.next()?;
            (axes.next().is_none().then_some(first)?, None)
        };
        Some(PatternAxis { feature: feature.clone(), edge: None, face: face.map(|id| format!("{id:?}")) })
    }

    fn open_cut_pattern(&mut self, at: egui::Pos2) {
        let axis = self.selected_pattern_axis();
        let target = if self.docs[self.active].selection_mode == SelectionMode::Elements { self.cut_target(is_pattern_source) } else { None };
        self.leave();
        let name = self.feature_name("pattern");
        let d = &mut self.docs[self.active];
        d.picking = None;
        d.under = None;
        d.cut_pattern = Some(CutPatternForm {
            at,
            name,
            counts: ["2".into(), "1".into()],
            circular: axis.is_some(),
            angle: "360".into(),
            axis,
            picking_axis: false,
            instances: PatternInstances::default(),
            steps: ["10".into(), "10".into()],
            growth: Default::default(),
            target,
            picking: false,
            prior_selection: None,
            editing: false,
            input_body: None,
            sent: None,
        });
    }

    fn close_cut_pattern(&mut self) {
        let d = &mut self.docs[self.active];
        let Some(f) = d.cut_pattern.take() else { return };
        if let Some(selection) = f.prior_selection {
            d.model_selection = selection;
        }
        if f.instances.picking {
            self.send(Request::PatternInstances(None));
        }
        if f.sent.is_some() {
            self.send(Request::Preview(None));
        }
    }

    fn show_input_for_selection(&mut self) {
        let d = &mut self.docs[self.active];
        let pattern = d.cut_pattern.as_ref().filter(|f| f.editing && (f.picking || f.picking_axis)).map(|f| &f.name);
        let mirror = d.mirror.as_ref().filter(|f| f.editing && (f.picking_sources || d.picking == Some(Purpose::Mirror))).map(|f| &f.name);
        let wanted = pattern.or(mirror).cloned();
        if wanted != d.shown_input {
            d.shown_input.clone_from(&wanted);
            self.send(Request::ShowInput(wanted));
        }
    }

    fn work_axis_at(&self, rect: egui::Rect, cursor: egui::Pos2) -> Option<(&str, [datum_math::Vec3; 2])> {
        let d = &self.docs[self.active];
        let m = d.model.as_ref()?;
        let (anchor, radius) = sphere(&m.scene);
        let (vp, _) = d.camera.matrices(anchor, f64::from(rect.width() / rect.height().max(1.0)), radius);
        m.feature_values
            .iter()
            .filter_map(|(name, value)| {
                let datum_ops::Value::Axis(axis) = value.as_ref() else { return None };
                let ends = work_axis_segment(*axis, anchor, radius);
                let [Some(a), Some(b)] = ends.map(|p| on_screen(&vp, p - anchor, rect)) else { return None };
                let line = b - a;
                let t = ((cursor - a).dot(line) / line.length_sq().max(f32::MIN_POSITIVE)).clamp(0.0, 1.0);
                let distance = (a + line * t).distance(cursor);
                (distance < 6.0).then_some((name, ends, distance))
            })
            .min_by(|a, b| a.2.total_cmp(&b.2))
            .map(|(name, ends, _)| (name.as_str(), ends))
    }

    fn pattern_axis_picker(&mut self, rect: egui::Rect, response: &egui::Response) -> Option<Vec<[datum_math::Vec3; 2]>> {
        let cursor = response.hover_pos().or(response.interact_pointer_pos())?;
        let (axis, ends) = self.pattern_axis_at(rect, cursor)?;
        if response.clicked() {
            let f = self.docs[self.active].cut_pattern.as_mut()?;
            f.axis = Some(axis);
            f.picking_axis = false;
        }
        Some(vec![ends])
    }

    fn pattern_axis_at(&self, rect: egui::Rect, cursor: egui::Pos2) -> Option<(PatternAxis, [datum_math::Vec3; 2])> {
        if let Some((name, ends)) = self.work_axis_at(rect, cursor) {
            return Some((PatternAxis { feature: name.into(), edge: None, face: None }, ends));
        }

        let d = &self.docs[self.active];
        let m = d.model.as_ref()?;
        let (anchor, radius) = sphere(&m.scene);
        let at = cursor - rect.center();
        let (origin, direction) = d.camera.ray(
            f64::from(2.0 * at.x / rect.width().max(1.0)),
            f64::from(-2.0 * at.y / rect.height().max(1.0)),
            f64::from(rect.width() / rect.height().max(1.0)),
            anchor,
            radius,
        );
        // A thin cut wall can lie within the screen-space tolerance of a nearby edge.
        if let Some(hit) = m.scene.pick(origin, direction)
            && let Some(body) = m.bodies.get(hit.body)
            && let Some(axis) = m.cylinder_axis(body, hit.face)
        {
            return Some((
                PatternAxis { feature: body.clone(), edge: None, face: Some(format!("{:?}", hit.face)) },
                work_axis_segment(axis, anchor, radius),
            ));
        }

        let forms::EdgeHover::Edge { body, id, ends } = self.edge_target_at(rect, cursor, &m.scene.bodies, forms::EdgeTargets::Straight)? else {
            return None;
        };
        Some((PatternAxis { feature: m.bodies.get(body)?.clone(), edge: Some(format!("{id:?}")), face: None }, ends))
    }

    fn pattern_instance_picker(&mut self, ui: &egui::Ui, rect: egui::Rect, response: &egui::Response) -> Option<[u32; 2]> {
        let cursor = response.hover_pos().or(response.interact_pointer_pos())?;
        let d = &mut self.docs[self.active];
        let model = d.model.as_ref()?;
        let form = d.cut_pattern.as_mut()?;
        let counts = form.parsed_counts()?;
        let (anchor, radius) = sphere(&model.scene);
        let (vp, _) = d.camera.matrices(anchor, f64::from(rect.width() / rect.height().max(1.0)), radius);
        let cell = model
            .pattern_contours
            .iter()
            .filter(|c| c.cell[0] < counts[0] && c.cell[1] < counts[1])
            .filter_map(|c| {
                let distance = c
                    .segments
                    .iter()
                    .filter_map(|segment| {
                        let [Some(a), Some(b)] = segment.map(|p| on_screen(&vp, p - anchor, rect)) else { return None };
                        let dir = b - a;
                        let t = ((cursor - a).dot(dir) / dir.length_sq().max(f32::MIN_POSITIVE)).clamp(0.0, 1.0);
                        Some((a + dir * t).distance(cursor))
                    })
                    .min_by(f32::total_cmp)?;
                (distance <= 7.0).then_some((c.cell, distance))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(cell, _)| cell)?;
        if response.clicked() {
            form.instances.select(cell, crate::select::adding(&ui.input(|i| i.modifiers)));
        }
        Some(cell)
    }

    fn cut_pattern_window(&mut self, ctx: &egui::Context) {
        let Some(form) = self.docs[self.active].cut_pattern.as_ref() else { return };
        let picked = form.picking.then(|| self.target_on(is_pattern_source, is_grouped_sheet_source, form.input_body.as_deref()));
        let d = &mut self.docs[self.active];
        let Some(f) = d.cut_pattern.as_mut() else { return };
        if let Some(target) = picked {
            f.target = target;
        }
        let (enter, esc) = ctx.input_mut(|i| (i.key_pressed(egui::Key::Enter), i.consume_key(i.modifiers, egui::Key::Escape)));
        let (mut add, mut cancel) = (false, esc);
        let was_picking_instances = f.instances.picking;
        let at = if f.at.is_finite() { f.at } else { ctx.content_rect().center() };
        egui::Area::new(egui::Id::new("datum_cut_pattern")).fixed_pos(at).order(egui::Order::Foreground).show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut f.circular, false, self.i18n.t("pattern-grid", "Pattern on a grid"));
                    let allow_circular = !f.instances.had_overrides && f.instances.overrides.as_ref().is_none_or(BTreeMap::is_empty);
                    if ui
                        .add_enabled(allow_circular, egui::Button::selectable(f.circular, self.i18n.t("pattern-circular", "Circular pattern")))
                        .clicked()
                    {
                        f.circular = true;
                        f.picking = false;
                        f.instances.picking = false;
                    }
                });
                if f.circular {
                    ui.horizontal(|ui| {
                        ui.label(self.i18n.t("pattern-count", "Count"));
                        ui.add_sized([75.0, ui.spacing().interact_size.y], egui::TextEdit::singleline(&mut f.counts[0]));
                        ui.label(self.i18n.t("pattern-angle", "Angle, °"));
                        ui.add_sized([75.0, ui.spacing().interact_size.y], egui::TextEdit::singleline(&mut f.angle));
                    });
                    ui.horizontal(|ui| {
                        if ui.selectable_label(f.picking_axis, self.i18n.t("pattern-select-axis", "Select axis")).clicked() {
                            f.picking_axis = !f.picking_axis;
                            f.picking = false;
                        }
                        if let Some(axis) = &f.axis {
                            if axis.edge.is_some() {
                                ui.label(self.i18n.f("pattern-axis-edge", "Edge of { $body }", &[("body", &axis.feature)]));
                            } else if axis.face.is_some() {
                                ui.label(self.i18n.f("pattern-axis-face", "Cylindrical face of { $body }", &[("body", &axis.feature)]));
                            } else {
                                ui.label(&axis.feature);
                            }
                        }
                    });
                    if f.picking_axis {
                        ui.label(self.i18n.t("pattern-axis-hint", "Click a work axis, straight edge or cylindrical face"));
                    }
                } else {
                    f.picking_axis = false;
                    egui::Grid::new("datum_cut_pattern_grid").num_columns(4).show(ui, |ui| {
                        ui.label("");
                        ui.label(self.i18n.t("pattern-count", "Count"));
                        ui.label(self.i18n.t("pattern-step", "Step"));
                        ui.label(self.i18n.t("pattern-grows", "Grows by"));
                        ui.end_row();
                        for (axis, ((count, step), growth)) in ["X", "Y"].into_iter().zip(f.counts.iter_mut().zip(&mut f.steps).zip(&mut f.growth)) {
                            ui.label(axis);
                            ui.add_sized([75.0, ui.spacing().interact_size.y], egui::TextEdit::singleline(count));
                            ui.add_sized([75.0, ui.spacing().interact_size.y], egui::TextEdit::singleline(step));
                            ui.add_sized([75.0, ui.spacing().interact_size.y], egui::TextEdit::singleline(growth).hint_text("0"));
                            ui.end_row();
                        }
                    });
                }
                {
                    ui.horizontal(|ui| {
                        if ui.selectable_label(f.picking, self.i18n.t("pattern-select", "Select elements")).clicked() {
                            f.picking_axis = false;
                            f.instances.picking = false;
                            if !f.picking && f.prior_selection.is_none() {
                                f.prior_selection = Some(d.model_selection.clone());
                                if f.target.is_none() {
                                    d.model_selection.clear();
                                }
                            }
                            f.picking = !f.picking;
                        }
                        let count = f.target.as_ref().map_or(0, |t| t.sources.len()).to_string();
                        ui.weak(self.i18n.f("pattern-picked", "{ $n } picked", &[("n", &count)]));
                    });
                    if f.target.is_none() {
                        let why = if f.editing {
                            edit_sources_hint(&self.i18n, &d.model_selection)
                        } else if !d.model_selection.is_empty() {
                            self.i18n.t("pattern-sheet-source", "Select operations from the same sheet")
                        } else {
                            ""
                        };
                        if !why.is_empty() {
                            ui.colored_label(ui.visuals().error_fg_color, why);
                        }
                    }
                }
                if f.editing && !f.circular {
                    ui.separator();
                    if ui.selectable_label(f.instances.picking, self.i18n.t("pattern-select-instances", "Select instances")).clicked() {
                        f.instances.picking = !f.instances.picking;
                        f.picking = false;
                        f.picking_axis = false;
                    }
                    if f.instances.picking {
                        ui.weak(self.i18n.t("pattern-instance-hint", "Click a copy. Ctrl-click to change the selection."));
                        if let Some([nx, ny]) = f.parsed_counts() {
                            f.instances.selected.retain(|&[x, y]| x < nx && y < ny);
                        }
                        ui.label(self.i18n.f("pattern-instance-count", "{ $n } selected", &[("n", &f.instances.selected.len().to_string())]));
                        ui.add_enabled_ui(!f.instances.selected.is_empty(), |ui| {
                            ui.horizontal(|ui| {
                                if ui.button(self.i18n.t("pattern-instance-suppress", "Suppress")).clicked() {
                                    f.instances.change(|instance| instance.suppressed = true);
                                }
                                if ui.button(self.i18n.t("pattern-instance-restore", "Restore")).clicked() {
                                    f.instances.change(|instance| instance.suppressed = false);
                                }
                            });
                            ui.label(self.i18n.t("pattern-instance-offset", "Offset on flat pattern"));
                            ui.horizontal(|ui| {
                                for (axis, offset) in ["X", "Y"].into_iter().zip(&mut f.instances.offset) {
                                    ui.label(axis);
                                    ui.add_sized([65.0, ui.spacing().interact_size.y], egui::TextEdit::singleline(offset));
                                }
                                let offset = f.instances.parsed_offset();
                                if ui.add_enabled(offset.is_some(), egui::Button::new(self.i18n.t("pattern-instance-move", "Apply offset"))).clicked()
                                    && let Some(offset) = offset
                                {
                                    f.instances.change(|instance| instance.offset = offset);
                                }
                            });
                        });
                    }
                }
                let params = f.params();
                let preview = d.model.as_ref().and_then(|m| m.preview.as_ref()).filter(|(p, _)| params.as_ref().is_some_and(|(_, q)| p == q));
                if let Some((_, Err(why))) = preview {
                    ui.colored_label(ui.visuals().error_fg_color, why);
                } else if !ui.ctx().text_edit_focused() {
                    let error = if f.circular {
                        let minimum = if f.editing { 1 } else { 2 };
                        if f.counts[0].trim().parse::<u32>().is_ok_and(|n| n >= minimum) {
                            None
                        } else {
                            Some(self.i18n.t("pattern-circle-count", "Enter a whole count of at least 2 when creating a pattern"))
                        }
                    } else if f.parsed_counts().is_none() {
                        Some(self.i18n.t("pattern-sheet-positive", "Use positive whole numbers for the counts"))
                    } else if !f.editing && f.parsed_counts() == Some([1, 1]) {
                        Some(self.i18n.t("pattern-sheet-copy", "Set at least one count above 1"))
                    } else if f.steps.iter().any(|s| s.trim().is_empty()) {
                        Some(self.i18n.t("pattern-sheet-steps", "Enter the steps for both axes"))
                    } else {
                        None
                    };
                    if let Some(error) = error {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                }
                let ready = preview.is_some_and(|(_, result)| result.is_ok());
                ui.horizontal(|ui| {
                    add = ui.add_enabled(ready, egui::Button::new(self.i18n.t("done", "Done"))).clicked() || (enter && ready);
                    cancel |= ui.button(self.i18n.t("cancel", "Cancel")).clicked();
                });
            });
        });
        let params = f.params();
        if cancel {
            self.close_cut_pattern();
        } else if add && let Some((command, p)) = params {
            self.close_cut_pattern();
            self.send(Request::Command(command, p));
        } else {
            let toggle =
                (was_picking_instances != f.instances.picking).then(|| Request::PatternInstances(f.instances.picking.then(|| f.name.clone())));
            let preview = if let Some((command, p)) = params {
                (f.sent.as_ref() != Some(&p)).then(|| {
                    f.sent = Some(p.clone());
                    Request::Preview(Some((command, p)))
                })
            } else {
                f.sent.take().map(|_| Request::Preview(None))
            };
            for request in toggle.into_iter().chain(preview) {
                self.send(request);
            }
        }
    }

    /// The mirror form: the part, the plane, reflected or turned about which axis; the command
    /// previewed at every change, Enter or OK makes it once the preview of what it says now is not
    /// refused, Esc or Cancel drops it.
    fn mirror_window(&mut self, ctx: &egui::Context) {
        let note = self.uses_note();
        let doc = &self.docs[self.active];
        if doc.picking == Some(Purpose::Mirror) {
            return;
        }
        let Some(form) = &doc.mirror else { return };
        let picked = form.picking_sources.then(|| self.target_on(is_mirror_source, is_grouped_mirror_source, Some(&form.target.body)));
        let d = &mut self.docs[self.active];
        let Some(f) = &mut d.mirror else { return };
        if let Some(picked) = picked {
            f.target.sources = picked.map_or_else(Vec::new, |target| target.sources);
        }
        let automatic = d.model.as_ref().and_then(|m| mirror_auto(&f.target, m));
        let error = if !f.elements {
            None
        } else if f.target.sources.is_empty() {
            Some(edit_sources_hint(&self.i18n, &d.model_selection))
        } else if automatic.is_none() {
            Some(self.i18n.t("mirror-pick-elements", "Select through cuts from one sheet, or a flange with its cuts and patterns"))
        } else if f.plane["auto"] == true && automatic != Some(true) {
            Some(self.i18n.t("mirror-auto-needs-flange", "Select a flange for the midplane or choose a plane"))
        } else {
            None
        };
        let (command, params) = f.params();
        let preview = d.model.as_ref().and_then(|m| m.preview.as_ref()).filter(|(p, _)| *p == params).map(|(_, r)| r);
        let ok = error.is_none() && preview.is_some_and(Result::is_ok);
        let (mut add, mut cancel, mut pick_plane, mut restore_auto) = (false, false, false, false);
        egui::Window::new(self.i18n.label(Act::MirrorPart))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 60.0))
            .show(ctx, |ui| {
                uses_note(ui, note.as_ref());
                ui.label(format!("{}: {}", self.i18n.t("mirror-part", "Part"), f.target.body));
                ui.label(format!("{}: {}", self.i18n.t("trim-plane", "Plane"), f.plane_label));
                if !f.elements {
                    ui.checkbox(&mut f.turn, self.i18n.t("mirror-turn", "Turn"))
                        .on_hover_text(self.i18n.t("mirror-turn-about", "The same part half a turn round, not a new one reflected"));
                    ui.add_enabled_ui(f.turn, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(self.i18n.t("mirror-axis", "Axis"));
                            ui.radio_value(&mut f.axis, datum_ops::TurnAxis::X, "X");
                            ui.radio_value(&mut f.axis, datum_ops::TurnAxis::Y, "Y");
                            ui.radio_value(&mut f.axis, datum_ops::TurnAxis::Normal, self.i18n.t("mirror-axis-normal", "Normal"));
                        });
                    });
                } else {
                    ui.label(format!("{}: {}", self.i18n.t("mirror-elements", "Elements"), f.target.sources.join(", ")));
                    if f.editing && ui.selectable_label(f.picking_sources, self.i18n.t("pattern-select", "Select elements")).clicked() {
                        f.picking_sources = !f.picking_sources;
                    }
                }
                if f.editing || f.elements && f.plane["auto"] == true {
                    pick_plane = ui.button(self.i18n.t("mirror-choose-plane", "Choose plane")).clicked();
                }
                if f.editing && f.elements && f.plane["auto"] != true && automatic == Some(true) {
                    restore_auto = ui.button(self.i18n.t("mirror-auto-use", "Use automatic midplane")).clicked();
                }
                if let Some(why) = error.or_else(|| preview.and_then(|r| r.as_ref().err().map(String::as_str))) {
                    ui.colored_label(ui.visuals().error_fg_color, why);
                }
                ui.horizontal(|ui| {
                    add = ui.add_enabled(ok, egui::Button::new(self.i18n.t("ok", "OK"))).clicked();
                    cancel = ui.button(self.i18n.t("cancel", "Cancel")).clicked();
                });
            });
        let (enter, esc) = ctx.input_mut(|i| (i.key_pressed(egui::Key::Enter), i.consume_key(i.modifiers, egui::Key::Escape)));
        if cancel || esc {
            self.close_mirror();
        } else if pick_plane {
            d.mirror_target = Some(f.target.clone());
            f.picking_sources = false;
            f.sent = None;
            self.pick(Purpose::Mirror);
            self.send(Request::Preview(None));
        } else if restore_auto {
            f.plane = json!({"auto": true});
            f.plane_label = self.i18n.t("mirror-auto-plane", "Midplane between the edges").to_string();
            ctx.request_repaint();
        } else if (add || enter) && ok {
            self.close_mirror();
            self.send(Request::Command(command, params));
        } else if error.is_none() {
            let (command, params) = f.params();
            if f.sent.as_ref() != Some(&params) {
                f.sent = Some(params.clone());
                self.send(Request::Preview(Some((command, params))));
            }
        } else if f.sent.take().is_some() {
            self.send(Request::Preview(None));
        }
    }

    /// Opens the form of a trim of the sheet by the work plane `plane`, and stops picking.
    fn open_trim(&mut self, plane: String) {
        let Some(body) = self.trim_body() else { return };
        self.close_revolve();
        self.docs[self.active].flange = None;
        self.docs[self.active].flange_edges.clear();
        self.docs[self.active].picking = None;
        self.docs[self.active].under = None;
        self.docs[self.active].trim = Some(TrimForm { name: self.feature_name("trim"), body, plane, flip: false, editing: false, sent: None });
    }

    /// Drops the trim form, and the preview it made.
    fn close_trim(&mut self) {
        if let Some(t) = self.docs[self.active].trim.take()
            && t.sent.is_some()
        {
            self.send(Request::Preview(None));
        }
    }

    /// The trim form: the plane, the sheet and the side; the command previewed at every change,
    /// Enter or OK makes it once the preview of what it says now is not refused, Esc or Cancel
    /// drops it.
    fn trim_window(&mut self, ctx: &egui::Context) {
        let note = self.uses_note();
        let d = &mut self.docs[self.active];
        let Some(f) = &mut d.trim else { return };
        let (command, params) = f.params();
        let preview = d.model.as_ref().and_then(|m| m.preview.as_ref()).filter(|(p, _)| *p == params).map(|(_, r)| r);
        let ok = preview.is_some_and(Result::is_ok);
        let (mut add, mut cancel) = (false, false);
        egui::Window::new(self.i18n.label(Act::Trim))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 60.0))
            .show(ctx, |ui| {
                uses_note(ui, note.as_ref());
                ui.label(format!("{}: {}", self.i18n.t("trim-plane", "Plane"), f.plane));
                ui.label(format!("{}: {}", self.i18n.t("trim-sheet", "Sheet"), f.body));
                if flip_tile(ui, self.i18n.t("trim-flip", "Other side"), f.flip).clicked() {
                    f.flip = !f.flip;
                }
                if let Some(Err(why)) = preview {
                    ui.colored_label(ui.visuals().error_fg_color, why);
                }
                ui.horizontal(|ui| {
                    add = ui.add_enabled(ok, egui::Button::new(self.i18n.t("ok", "OK"))).clicked();
                    cancel = ui.button(self.i18n.t("cancel", "Cancel")).clicked();
                });
            });
        let (enter, esc) = ctx.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
        if cancel || esc {
            self.docs[self.active].trim = None;
            self.send(Request::Preview(None));
        } else if (add || enter) && ok {
            self.docs[self.active].trim = None;
            self.send(Request::Preview(None));
            self.send(Request::Command(command, params));
        } else {
            let (command, params) = f.params();
            if f.sent.as_ref() != Some(&params) {
                f.sent = Some(params.clone());
                self.send(Request::Preview(Some((command, params))));
            }
        }
    }

    /// Opens the form of a flange on the edges picked, and stops picking.
    fn open_bend(&mut self, k: usize, ray: Option<(datum_math::Vec3, datum_math::Vec3)>) {
        let selection = (|| {
            let model = self.docs[self.active].model.as_ref().ok_or("No model")?;
            let line = model.lines.get(k).ok_or("The selected sketch line is gone")?;
            let sketch = model.feature_values.get(&line.sketch).and_then(|v| v.sketch()).ok_or("The selected sketch is gone")?;
            let face = sketch.face.ok_or_else(|| self.i18n.t("bend-needs-face", "A bend needs a sketch on a sheet face").to_string())?;
            let matching = |name: &str| {
                let b = model.feature_values.get(name)?.body()?;
                b.faces().binary_search_by_key(&face, |f| f.id).ok()?;
                Some(b)
            };
            let name = ray
                .and_then(|(o, d)| model.scene.pick(o, d))
                .and_then(|hit| model.bodies.get(hit.body))
                .filter(|n| matching(n).is_some())
                .or_else(|| model.bodies.iter().find(|n| matching(n).is_some()))
                .ok_or_else(|| self.i18n.t("bend-face-gone", "The sketch face is absent from the visible bodies").to_string())?;
            let body = matching(name).ok_or("The selected body is gone")?;
            bend_selection(name.clone(), body, sketch, line.clone(), ray)
        })();
        self.close_extrusion();
        let name = self.feature_name("bend");
        let d = &mut self.docs[self.active];
        d.picking = None;
        d.under = None;
        d.flange_edges.clear();
        let had_flange = d.flange.take().is_some();
        d.bend = Some(BendForm { name, selection, angle: "90".into(), flip: false, editing: false, sent: None });
        if had_flange {
            self.send(Request::Preview(None));
        }
    }

    fn close_bend(&mut self) {
        if self.docs[self.active].bend.take().is_some_and(|f| f.sent.is_some()) {
            self.send(Request::Preview(None));
        }
    }

    fn bend_window(&mut self, ctx: &egui::Context) {
        let d = &mut self.docs[self.active];
        let Some(f) = &mut d.bend else { return };
        let command = f.command();
        let params = f.params();
        let preview = d.model.as_ref().and_then(|m| m.preview.as_ref()).filter(|(p, _)| Some(p) == params.as_ref()).map(|(_, r)| r);
        let ok = preview.is_some_and(Result::is_ok);
        let (mut add, mut cancel) = (false, false);
        egui::Window::new(self.i18n.t("bend-title", "Bend"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 60.0))
            .show(ctx, |ui| {
                if let Err(why) = &f.selection {
                    ui.colored_label(ui.visuals().error_fg_color, why);
                } else {
                    ui.horizontal(|ui| {
                        ui.label(self.i18n.t("flange-angle", "Angle"));
                        ui.add(egui::TextEdit::singleline(&mut f.angle).desired_width(70.0));
                        if flip_tile(ui, self.i18n.t("flange-flip", "Other side"), f.flip).clicked() {
                            f.flip = !f.flip;
                        }
                    });
                }
                if let Some(Err(why)) = preview {
                    ui.colored_label(ui.visuals().error_fg_color, why);
                }
                ui.horizontal(|ui| {
                    add = ui.add_enabled(ok, egui::Button::new(self.i18n.t("ok", "OK"))).clicked();
                    cancel = ui.button(self.i18n.t("cancel", "Cancel")).clicked();
                });
            });
        let (enter, escape) = ctx.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
        if cancel || escape {
            self.close_bend();
        } else if (add || enter) && ok && f.params() == params {
            self.close_bend();
            if let Some(params) = params {
                self.send(Request::Command(command, params));
            }
        } else if let Some(params) = f.params()
            && f.sent.as_ref() != Some(&params)
        {
            f.sent = Some(params.clone());
            self.send(Request::Preview(Some((command, params))));
        }
    }

    fn open_flange(&mut self) {
        self.close_bend();
        self.close_revolve();
        self.docs[self.active].picking = None;
        self.docs[self.active].under = None;
        self.docs[self.active].flange = Some(FlangeForm {
            path: None,
            profile_sketch: String::new(),
            picking_profile: false,
            name: self.feature_name("flange"),
            height: "20".into(),
            angle: "90".into(),
            flip: false,
            round: false,
            flush: false,
            corner: "open",
            along: false,
            level: false,
            extent: "edge",
            a: String::new(),
            b: String::new(),
            from_end: false,
            bend: "none",
            to: Default::default(),
            face: None,
            reaches: false,
            gap: String::new(),
            fresh: true,
            sent: None,
            editing: false,
            edges: None,
        });
    }

    fn path_flange_window(&mut self, ctx: &egui::Context) {
        let d = &mut self.docs[self.active];
        let (Some(f), Some(model)) = (&mut d.flange, &d.model) else { return };
        let Some((group, path)) = &f.path else { return };
        let profile = path.as_ref().ok().filter(|_| !f.profile_sketch.is_empty()).map(|path| model.flange_profile(group, path, &f.profile_sketch));
        let body = model.edge_group(group).map(|(body, _)| body);
        let ready = path.is_ok() && profile.as_ref().is_none_or(Result::is_ok);
        let params = body.filter(|_| ready && !f.picking_profile).map(|body| f.path_params(body, group));
        let preview = model.preview.as_ref().filter(|(p, _)| params.as_ref() == Some(p)).map(|(_, r)| r);
        let ok = preview.is_some_and(Result::is_ok);
        let (mut add, mut cancel) = (false, false);
        egui::Window::new(self.i18n.label(Act::Flange))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 60.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(self.i18n.t("feature-group-edges", "Edge group"));
                    ui.label(group);
                });
                match path {
                    Ok(path) => {
                        ui.label(self.i18n.f("flange-path-count", "Edges in path: { $count }", &[("count", &path.half_edges.len().to_string())]));
                        ui.horizontal(|ui| {
                            ui.label(self.i18n.t("flange-profile-sketch", "Profile sketch"));
                            if !f.profile_sketch.is_empty() {
                                ui.label(&f.profile_sketch);
                            }
                            let label = if f.profile_sketch.is_empty() {
                                self.i18n.t("flange-profile-pick", "Pick sketch")
                            } else {
                                self.i18n.t("flange-profile-repick", "Pick another sketch")
                            };
                            if ui.add_enabled(!f.picking_profile, egui::Button::new(label)).clicked() {
                                f.picking_profile = true;
                            }
                        });
                        if f.picking_profile {
                            ui.label(self.i18n.t("flange-profile-pick-hint", "Click a sketch in the 3D view or tree"));
                        }
                        match &profile {
                            Some(Ok(points)) => {
                                ui.label(self.i18n.f(
                                    "flange-profile-count",
                                    "Segments in profile: { $count }",
                                    &[("count", &(points.len() - 1).to_string())],
                                ));
                            }
                            Some(Err(why)) => {
                                ui.colored_label(ui.visuals().error_fg_color, why);
                            }
                            None => {
                                ui.horizontal(|ui| {
                                    ui.label(self.i18n.t("flange-path-length", "Straight length"));
                                    ui.add(
                                        egui::TextEdit::singleline(&mut f.height)
                                            .desired_width(120.0)
                                            .hint_text(self.i18n.t("plane-offset-hint", "number or formula")),
                                    );
                                });
                            }
                        }
                        if flip_tile(ui, self.i18n.t("flange-flip", "Other side"), f.flip).clicked() {
                            f.flip = !f.flip;
                        }
                    }
                    Err(why) => {
                        ui.colored_label(ui.visuals().error_fg_color, why);
                    }
                }
                if let Some(Err(why)) = preview {
                    ui.colored_label(ui.visuals().error_fg_color, why);
                }
                ui.horizontal(|ui| {
                    add = ui.add_enabled(ok && !f.picking_profile, egui::Button::new(self.i18n.t("ok", "OK"))).clicked();
                    cancel = ui.button(self.i18n.t("cancel", "Cancel")).clicked();
                });
            });
        let (enter, escape) = ctx.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
        if cancel || (escape && !f.picking_profile) {
            d.flange = None;
            self.send(Request::Preview(None));
            return;
        }
        if escape {
            f.picking_profile = false;
        }
        let command = if f.editing { "edit" } else { "add" };
        let current = body.filter(|_| ready && !f.picking_profile).map(|body| f.path_params(body, group));
        if let Some(current) = current {
            if (add || enter) && ok && params.as_ref() == Some(&current) {
                d.flange = None;
                self.send(Request::Preview(None));
                self.send(Request::Command(command, current));
            } else if f.sent.as_ref() != Some(&current) {
                f.sent = Some(current.clone());
                self.send(Request::Preview(Some((command, current))));
            }
        } else if f.sent.take().is_some() {
            self.send(Request::Preview(None));
        }
    }

    /// The flange form: height and angle (numbers or formulas), the side; the command previewed at
    /// every change, Enter or OK makes it once the preview of what it says now is not refused,
    /// Esc or Cancel drops it.
    fn flange_window(&mut self, ctx: &egui::Context) {
        if self.docs[self.active].flange.as_ref().is_some_and(|f| f.path.is_some()) {
            self.path_flange_window(ctx);
            return;
        }
        // The work planes made before the flange: what its wall may go to.
        let planes: Vec<String> = {
            let features = self.docs[self.active].model.as_ref().and_then(|m| m.inspect["features"].as_array());
            let before = features
                .into_iter()
                .flatten()
                .take_while(|g| self.docs[self.active].flange.as_ref().is_none_or(|f| !f.editing || g["name"] != f.name.as_str()));
            before.filter(|g| g["op"] == "plane").filter_map(|g| g["name"].as_str().map(String::from)).collect()
        };
        let note = self.uses_note();
        let d = &mut self.docs[self.active];
        let Some(f) = &mut d.flange else { return };
        let picking = d.picking == Some(Purpose::FlangeFace);
        // Reaching a face needs the face picked before anything is previewed (D305).
        let ready = !f.reaches || f.face.is_some();
        let edges: Vec<String> = d.flange_edges.iter().map(|(_, id)| format!("{id:?}")).collect();
        let (command, params) = match d.flange_edges.first() {
            _ if f.editing => {
                let mut fields = f.fields();
                if let Some(edges) = &f.edges {
                    fields["edges"] = json!(edges);
                }
                ("edit", fields)
            }
            Some((body, _)) => ("add", f.params(body, &edges)),
            None => {
                d.flange = None;
                return;
            }
        };
        // The preview of what the form says now; until it comes, none.
        let preview = if ready { d.model.as_ref().and_then(|m| m.preview.as_ref()).filter(|(p, _)| *p == params).map(|(_, r)| r) } else { None };
        let ok = preview.is_some_and(Result::is_ok);
        let (mut add, mut cancel) = (false, false);
        let mut pick = false;
        egui::Window::new(self.i18n.label(Act::Flange))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 60.0))
            .show(ctx, |ui| {
                uses_note(ui, note.as_ref());
                ui.horizontal(|ui| {
                    let half_turn = !f.reaches && f.angle.trim().parse::<f64>() == Ok(180.0);
                    ui.label(if half_turn { self.i18n.t("flange-return-length", "Return length") } else { self.i18n.t("flange-height", "Height") })
                        .on_hover_text(self.i18n.t("flange-return-hint", "At 180°, measured along the straight return from the end of the bend"));
                    // The free edge at a plane, that is the height.
                    let r = ui.add_enabled(
                        f.to[2].0.is_empty(),
                        egui::TextEdit::singleline(&mut f.height)
                            .desired_width(120.0)
                            .hint_text(self.i18n.t("plane-offset-hint", "number or formula")),
                    );
                    // Typed at once, as a sketch's dimension is.
                    if std::mem::take(&mut f.fresh) {
                        r.request_focus();
                    }
                });
                // The face of another body the flange reaches (D305): its angle and cross place
                // come from it; the nearest one is taken, the picture or the button picks another.
                ui.horizontal(|ui| {
                    let changed = ui.checkbox(&mut f.reaches, self.i18n.t("flange-to-face", "Reach a face of another body")).changed();
                    if changed {
                        // Off, no face; on, the wall's free edge is the face's, not a plane's.
                        f.face = None;
                        f.to[2].0.clear();
                        if f.reaches {
                            f.extent = "edge";
                            f.corner = "open";
                            // The nearest face of another body the flange can reach: shown at
                            // once; the picture or the button picks another (D305).
                            f.face = nearest_face(&d.flange_edges, d.model.as_ref(), &f.name);
                        }
                    }
                    if f.reaches {
                        let shown = f.face.as_ref().map_or_else(
                            || self.i18n.t("flange-face-none", "no face picked").to_string(),
                            |(body, _)| format!("{}: {body}", self.i18n.t("flange-face-body", "body")),
                        );
                        ui.label(shown);
                        pick = ui.button(self.i18n.t("flange-face-pick", "Pick a face")).clicked();
                    }
                });
                if f.reaches {
                    let hint = self.i18n.t("plane-offset-hint", "number or formula");
                    ui.horizontal(|ui| {
                        ui.label(self.i18n.t("flange-to-gap", "Gap"));
                        ui.add(egui::TextEdit::singleline(&mut f.gap).desired_width(60.0).hint_text(hint));
                    });
                } else {
                    ui.checkbox(&mut f.along, self.i18n.t("flange-height-along", "Height along the flange"));
                    ui.horizontal(|ui| {
                        ui.label(self.i18n.t("flange-angle", "Angle"));
                        ui.add(
                            egui::TextEdit::singleline(&mut f.angle)
                                .desired_width(120.0)
                                .hint_text(self.i18n.t("plane-offset-hint", "number or formula")),
                        );
                    });
                }
                if flip_tile(ui, self.i18n.t("flange-flip", "Other side"), f.flip).clicked() {
                    // The side of the sheet the bend stands on (D205).
                    f.flip = !f.flip;
                }
                // Where the bend lies against the edge (D229): beyond it, or flush with it.
                ui.horizontal(|ui| {
                    ui.label(self.i18n.t("flange-position", "Bend position"));
                    ui.radio_value(&mut f.flush, false, self.i18n.t("flange-position-outside", "Outside"));
                    ui.radio_value(&mut f.flush, true, self.i18n.t("flange-position-flush", "Flush"));
                });
                // Where flanges meet at a corner (D229): the square the bends leave, or a circle of
                // the rule's diameter too.
                ui.horizontal(|ui| {
                    ui.label(self.i18n.t("flange-relief", "Corner relief"));
                    ui.radio_value(&mut f.round, false, self.i18n.t("flange-relief-square", "Square"));
                    ui.radio_value(&mut f.round, true, self.i18n.t("flange-relief-round", "Round"));
                });
                // How much of the edge: as Inventor's width extents. A face to reach takes all of
                // one edge (D305).
                ui.add_enabled_ui(!f.reaches, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(self.i18n.t("flange-extent", "Width"));
                        egui::ComboBox::from_id_salt("flange-extent").selected_text(extent_label(&self.i18n, f.extent)).show_ui(ui, |ui| {
                            for e in EXTENTS {
                                ui.selectable_value(&mut f.extent, e, extent_label(&self.i18n, e));
                            }
                        });
                    });
                    let hint = self.i18n.t("plane-offset-hint", "number or formula");
                    let field = |ui: &mut egui::Ui, label: &str, text: &mut String| {
                        ui.horizontal(|ui| {
                            ui.label(label);
                            ui.add(egui::TextEdit::singleline(text).desired_width(120.0).hint_text(hint));
                        });
                    };
                    match f.extent {
                        "center" => field(ui, self.i18n.t("flange-width", "Width of the flange"), &mut f.a),
                        "offset" => {
                            field(ui, self.i18n.t("flange-offset", "Offset"), &mut f.a);
                            field(ui, self.i18n.t("flange-width", "Width of the flange"), &mut f.b);
                            ui.checkbox(&mut f.from_end, self.i18n.t("flange-from-end", "From the other end"));
                        }
                        "between" => {
                            field(ui, self.i18n.t("flange-offset-1", "Offset 1"), &mut f.a);
                            field(ui, self.i18n.t("flange-offset-2", "Offset 2"), &mut f.b);
                        }
                        _ => {}
                    }
                    // Narrower than its edge: the slot beside its bend, the rule's width and depth.
                    if f.extent != "edge" {
                        ui.horizontal(|ui| {
                            ui.label(self.i18n.t("flange-bend-relief", "Bend relief"));
                            ui.radio_value(&mut f.bend, "none", self.i18n.t("flange-bend-relief-none", "None"));
                            ui.radio_value(&mut f.bend, "square", self.i18n.t("flange-bend-relief-square", "Square"));
                            ui.radio_value(&mut f.bend, "round", self.i18n.t("flange-bend-relief-round", "Round"));
                        });
                    }
                });
                // Each edge of the wall: where it is, or at a work plane, a gap short of it (D229).
                // The face the wall reaches sets its free edge, so that one goes (D305).
                for (edge, (plane, gap)) in WALL_EDGES.into_iter().zip(&mut f.to) {
                    if f.reaches && edge == "top" {
                        continue;
                    }
                    let by_edge = self.i18n.t("flange-to-edge", "By the edge");
                    ui.horizontal(|ui| {
                        ui.label(wall_edge_label(&self.i18n, edge));
                        let shown = if plane.is_empty() { by_edge } else { plane.as_str() };
                        egui::ComboBox::from_id_salt(("flange-to", edge)).selected_text(shown).show_ui(ui, |ui| {
                            ui.selectable_value(plane, String::new(), by_edge);
                            for p in &planes {
                                ui.selectable_value(plane, p.clone(), p);
                            }
                        });
                        if !plane.is_empty() {
                            ui.label(self.i18n.t("flange-to-gap", "Gap"));
                            ui.add(egui::TextEdit::singleline(gap).desired_width(60.0).hint_text("0"));
                        }
                    });
                }
                // How the walls close a corner where flanges meet: 1 is along the first edge picked.
                // One edge to a face leaves no corner (D305).
                ui.add_enabled_ui(!f.reaches, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(self.i18n.t("flange-corner", "Corner joint"));
                        egui::ComboBox::from_id_salt("flange-corner").selected_text(corner_label(&self.i18n, f.corner)).show_ui(ui, |ui| {
                            for c in CORNERS {
                                ui.selectable_value(&mut f.corner, c, corner_label(&self.i18n, c));
                            }
                        });
                    });
                    if f.corner == "miter" {
                        ui.checkbox(&mut f.level, self.i18n.t("flange-level", "Level the heights")).on_hover_text(
                            self.i18n
                                .t("flange-level-hint", "A wall of another angle meeting in a mitre: the lower goes up to the top of the higher"),
                        );
                    }
                });
                if let Some(Err(why)) = preview {
                    ui.colored_label(ui.visuals().error_fg_color, why);
                }
                ui.horizontal(|ui| {
                    add = ui.add_enabled(ok, egui::Button::new(self.i18n.t("ok", "OK"))).clicked();
                    cancel = ui.button(self.i18n.t("cancel", "Cancel")).clicked();
                });
            });
        let (enter, esc) = ctx.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
        // A face to pick in the picture, the form staying open (D305).
        if pick && !cancel && !esc {
            d.picking = Some(Purpose::FlangeFace);
        }
        // Esc first gives up a face being picked, the form staying; then it drops the form.
        if cancel || (esc && !picking) {
            self.docs[self.active].flange = None;
            self.docs[self.active].flange_edges.clear();
            self.send(Request::Preview(None));
        } else if (add || enter) && ok {
            self.docs[self.active].flange = None;
            self.docs[self.active].flange_edges.clear();
            self.send(Request::Preview(None));
            self.send(Request::Command(command, params));
        } else if !ready {
            // Nothing to preview until the face is picked; what was shown goes (D305).
            if f.sent.take().is_some() {
                self.send(Request::Preview(None));
            }
        } else if f.sent.as_ref() != Some(&params) {
            f.sent = Some(params.clone());
            self.send(Request::Preview(Some((command, params))));
        }
    }

    /// Drops the extrusion form, and the preview it made.
    fn close_extrusion(&mut self) {
        if let Some(x) = self.docs[self.active].extrusion.take()
            && x.sent.is_some()
        {
            self.send(Request::Preview(None));
        }
    }

    /// The extrusion's form by the cursor: depth, symmetry and mode, the command previewed at
    /// every change; Enter makes it once the preview of what it says now is not refused, Esc drops
    /// it. Without a sketch yet it only says to click one.
    fn extrusion_form(&mut self, ctx: &egui::Context) {
        if let Some((at, since, act)) = self.docs[self.active].contour_hint {
            const SECONDS: u64 = 4;
            if since.elapsed().as_secs() >= SECONDS || ctx.input(|i| i.pointer.any_pressed()) {
                self.docs[self.active].contour_hint = None;
            } else {
                let at = ctx.input(|i| i.pointer.latest_pos()).unwrap_or(at) + egui::vec2(14.0, 14.0);
                egui::Area::new(egui::Id::new("datum_contour_hint")).fixed_pos(at).order(egui::Order::Tooltip).interactable(false).show(ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        let text = match act {
                            Act::Revolve => self.i18n.t("revolve-pick", "Open a sketch with a profile and an axis line, then R"),
                            Act::Trim => self.i18n.t("trim-pick", "Click the sheet first"),
                            Act::Rib => self.i18n.t("rib-pick", "Draw the rib's path in a sketch on a flat wall of the sheet first"),
                            Act::Loft => self.i18n.t("loft-require-rule", "Choose a sheet-metal rule"),
                            Act::MirrorPart if self.docs[self.active].selection_mode == SelectionMode::Elements => {
                                self.i18n.t("mirror-pick-elements", "Select through cuts from one sheet, or a flange with its cuts and patterns")
                            }
                            Act::MirrorPart => self.i18n.t("mirror-pick", "Click the part first"),
                            _ => self.i18n.t("extrude-contour-hint", "Select a contour or a chain, then E"),
                        };
                        if act == Act::Loft { ui.colored_label(ui.visuals().error_fg_color, text) } else { ui.label(text) }
                    });
                });
                ctx.request_repaint_after(std::time::Duration::from_millis(500));
            }
        }
        let Some(x) = &self.docs[self.active].extrusion else { return };
        let (sheet, face, cut) = (matches!(x.kind, Kind::Sheet(..)), matches!(x.kind, Kind::Face), matches!(x.kind, Kind::SheetCut));
        let next_rule = if sheet || face { self.sheet_rule() } else { self.part_rule() };
        // Sheet metal is made by a sheet rule: without one the form only says so. A change keeps
        // the part's rule.
        let refused = (sheet || face) && next_rule.is_none() && !x.editing;
        let note = self.uses_note();
        let d = &mut self.docs[self.active];
        let Some(x) = &mut d.extrusion else { return };
        let (enter, esc) = ctx.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
        let Some(sketch) = x.sketch.clone() else {
            if esc {
                d.extrusion = None;
                return;
            }
            let at = ctx.input(|i| i.pointer.latest_pos()).unwrap_or(x.at) + egui::vec2(14.0, 14.0);
            egui::Area::new(egui::Id::new("datum_extrusion_hint")).fixed_pos(at).order(egui::Order::Tooltip).interactable(false).show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .show(ui, |ui| ui.label(self.i18n.t("extrude-pick", "Click a sketch in the tree, or an edge of the sheet for a flange")));
            });
            return;
        };
        let on_face = Self::on_face(d.model.as_ref(), &sketch);
        // The preview of what the form says now; until it comes, none (a reply to an earlier
        // depth must not let Enter make this one).
        let (shown, params) = x.params(&sketch, on_face, next_rule.as_deref());
        let preview = d.model.as_ref().and_then(|m| m.preview.as_ref()).filter(|(p, _)| *p == params).map(|(_, r)| r);
        let (mut add, mut cancel) = (false, false);
        egui::Area::new(egui::Id::new("datum_extrusion")).fixed_pos(x.at).order(egui::Order::Foreground).show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                uses_note(ui, note.as_ref());
                let through = x.through && shown == "cut";
                if cut {
                    let adds = shown == "join";
                    ui.label(if adds {
                        self.i18n.t("sheet-add", "Sheet metal added — a tab from the edge")
                    } else {
                        self.i18n.t("sheet-cut", "Cut through the sheet's thickness")
                    });
                    ui.horizontal(|ui| {
                        let hint = self.i18n.t(
                            "sheet-cut-mode-hint",
                            "Cut through the sheet, or add metal: a profile off the blank meeting its edge, the wall going on in its plane",
                        );
                        if ui.selectable_label(!adds, self.i18n.t("sheet-cut-mode-cut", "Cut")).on_hover_text(hint).clicked() {
                            x.mode = Some("cut");
                        }
                        if ui.selectable_label(adds, self.i18n.t("sheet-cut-mode-add", "Add")).on_hover_text(hint).clicked() {
                            x.mode = Some("join");
                        }
                    });
                    if !adds {
                        let hint = self
                            .i18n
                            .t("sheet-blank-only-hint", "In the blank and its DXF alone, not in the part: a mark at a bend line for the press brake");
                        ui.checkbox(&mut x.blank_only, self.i18n.t("sheet-blank-only", "On the blank only")).on_hover_text(hint);
                    }
                } else {
                    ui.horizontal(|ui| {
                        if face {
                            ui.label(self.i18n.f(
                                "plate-thickness",
                                "Thickness from the rule: { $rule }",
                                &[("rule", next_rule.as_deref().unwrap_or_default())],
                            ));
                            return;
                        }
                        ui.label(if sheet { self.i18n.t("sheet-width", "Width") } else { self.i18n.t("extrude-depth", "Depth") });
                        let id = egui::Id::new("datum_extrusion_depth");
                        let mut out = egui::TextEdit::singleline(&mut x.depth).id(id).desired_width(90.0).interactive(!through).show(ui);
                        // Typed over at once.
                        if !x.selected {
                            x.selected = true;
                            out.state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                                egui::text::CCursor::new(0),
                                egui::text::CCursor::new(x.depth.chars().count()),
                            )));
                            out.state.store(ui.ctx(), id);
                        }
                        out.response.request_focus();
                    });
                    ui.horizontal(|ui| {
                        let symmetric = ui.add_enabled_ui(!through, |ui| {
                            ui.selectable_label(x.symmetric && !through, self.i18n.t("extrude-symmetric", "Symmetric"))
                        });
                        if symmetric.inner.clicked() {
                            x.symmetric = !x.symmetric;
                        }
                        ui.separator();
                        if face {
                            if ui.add_enabled_ui(!x.symmetric, |ui| flip_tile(ui, self.i18n.t("plate-flip", "Other side"), x.flip)).inner.clicked() {
                                x.flip = !x.flip;
                            }
                            return;
                        }
                        if sheet {
                            let label = self.i18n.f("side", "Side: { $side }", &[("side", side_name(&self.i18n, x.side))]);
                            if ui.button(label).on_hover_text(self.i18n.t("side-hint", "Thickness side of the path: left, right, middle")).clicked() {
                                x.side = x.side.next();
                            }
                            return;
                        }
                        // Every mode at once, the one in force lit: a click chooses that one. In
                        // a change, a body of its own stays one; a change of a body, of it.
                        let modes = EXTRUDE_MODES.into_iter().filter(|m| !x.editing || (*m == "new") == (shown == "new"));
                        for mode in modes.filter(|m| !x.editing || *m != "new") {
                            if ui.selectable_label(shown == mode, mode_name(&self.i18n, mode)).clicked() {
                                x.mode = Some(mode);
                            }
                        }
                        // Through: a cut's only (D187).
                        if shown == "cut" && ui.selectable_label(x.through, self.i18n.t("extrude-through", "Through")).clicked() {
                            x.through = !x.through;
                        }
                    });
                }
                if !x.profiles.is_empty() {
                    ui.weak(self.i18n.f("extrude-contour", "Contour: { $names }", &[("names", &x.profiles.join(", "))]));
                }
                match preview {
                    _ if refused => {
                        ui.colored_label(ui.visuals().error_fg_color, self.i18n.t("sheet-rule-needed", "Choose a sheet rule in the toolbar (Rule)"));
                    }
                    None => {
                        ui.weak("…");
                    }
                    Some(Ok(_)) if x.editing => {
                        ui.weak(self.i18n.t("edit-ready", "Enter: change it"));
                    }
                    Some(Ok(reply)) if face => {
                        let (body, rule) = (reply["body"].as_str().unwrap_or_default(), next_rule.as_deref().unwrap_or_default());
                        ui.label(self.i18n.f("plate-preview", "Face · { $body } · { $rule }", &[("body", body), ("rule", rule)]));
                    }
                    Some(Ok(reply)) if sheet => {
                        let (body, rule) = (reply["body"].as_str().unwrap_or_default(), next_rule.as_deref().unwrap_or_default());
                        ui.label(self.i18n.f("sheet-preview", "Sheet · { $body } · { $rule }", &[("body", body), ("rule", rule)]));
                    }
                    Some(Ok(reply)) => {
                        let (mode, body) = (reply["mode"].as_str().unwrap_or_default(), reply["body"].as_str().unwrap_or_default());
                        ui.label(self.i18n.f("extrude-preview", "{ $mode } · { $body }", &[("mode", mode_name(&self.i18n, mode)), ("body", body)]));
                        for w in reply["warnings"].as_array().into_iter().flatten().filter(|w| w["feature"] == params["name"]) {
                            crate::icons::marked(ui, Icon::Warning, ui.visuals().warn_fg_color, &warning_text(&self.i18n, w));
                        }
                    }
                    Some(Err(why)) => {
                        ui.colored_label(ui.visuals().error_fg_color, why);
                    }
                }
                ui.horizontal(|ui| {
                    let ok = !refused && preview.is_some_and(Result::is_ok) && x.sent.as_ref() == Some(&params);
                    let r = ui.add_enabled(ok, egui::Button::new(self.i18n.t("ok", "OK")));
                    self.spots.insert("form.ok", r.rect);
                    add = r.clicked();
                    cancel = ui.button(self.i18n.t("cancel", "Cancel")).clicked();
                });
            });
        });
        let params = x.params(&sketch, on_face, next_rule.as_deref()).1;
        let command = x.command();
        if esc || cancel {
            self.close_extrusion();
        } else if !refused {
            if (enter || add) && preview.is_some_and(Result::is_ok) && x.sent.as_ref() == Some(&params) {
                self.close_extrusion();
                self.send(Request::Command(command, params));
            } else if x.sent.as_ref() != Some(&params) {
                x.sent = Some(params.clone());
                self.send(Request::Preview(Some((command, params))));
            }
        }
    }

    /// The offset of a new work plane, asked once its base is picked: a number or a formula;
    /// Enter or OK adds the plane, Esc or Cancel drops it.
    fn plane_window(&mut self, ctx: &egui::Context) {
        let Some((from, offset)) = &mut self.docs[self.active].plane_draft else { return };
        let (mut add, mut cancel) = (false, false);
        egui::Window::new(self.i18n.label(Act::WorkPlane))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 60.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(self.i18n.t("plane-offset", "Offset"));
                    let r = ui.add(
                        egui::TextEdit::singleline(offset).desired_width(120.0).hint_text(self.i18n.t("plane-offset-hint", "number or formula")),
                    );
                    add = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    // Typed at once, as a sketch's dimension is.
                    if !add && !r.has_focus() {
                        r.request_focus();
                    }
                });
                ui.horizontal(|ui| {
                    let r = ui.button(self.i18n.t("ok", "OK"));
                    self.spots.insert("form.ok", r.rect);
                    add |= r.clicked();
                    cancel = ui.button(self.i18n.t("cancel", "Cancel")).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape));
                });
            });
        if cancel {
            self.docs[self.active].plane_draft = None;
        } else if add {
            let mut fields = from.clone();
            fields["offset"] = value_of(offset);
            fields["op"] = json!("plane");
            let taken: Vec<String> = self.work_planes().into_iter().map(|(n, _)| n).collect();
            let features: Vec<&str> = self.docs[self.active]
                .model
                .as_ref()
                .map(|m| m.inspect["features"].as_array().into_iter().flatten().filter_map(|f| f["name"].as_str()).collect())
                .unwrap_or_default();
            fields["name"] =
                json!((1..).map(|k| format!("plane{k}")).find(|n| !features.contains(&n.as_str()) && !taken.contains(n)).unwrap_or_default());
            self.docs[self.active].plane_draft = None;
            self.send(Request::Command("add", fields));
        }
    }

    /// The mouse in the model's view: a turn to a view under way, orbit, pan, zoom.
    fn view_input(&mut self, ui: &egui::Ui, rect: egui::Rect, r: &egui::Response) {
        if let Some(turn) = self.docs[self.active].turn {
            let ([right, up], done) = turn.at(ui.input(|i| i.time));
            self.docs[self.active].camera.set(right, up);
            if done {
                self.docs[self.active].turn = None;
                self.docs[self.active].fitted &= !turn.fit;
            } else {
                ui.ctx().request_repaint();
            }
        }
        let nav = navigation(ui, r, self.touchpad);
        if r.dragged_by(egui::PointerButton::Primary) && !nav.space {
            let d = r.drag_delta();
            self.docs[self.active].turn = None;
            self.docs[self.active].camera.orbit(f64::from(d.x), f64::from(d.y));
        }
        if nav.pan != egui::Vec2::ZERO {
            self.docs[self.active].camera.pan(f64::from(nav.pan.x), f64::from(nav.pan.y), f64::from(rect.height()));
        }
        if nav.zoom != 1.0 {
            self.docs[self.active].camera.zoom(nav.zoom);
        }
    }

    /// The navigation cube over the model's view; not while a sketch is edited, whose view
    /// looks straight at it.
    fn view_cube(&mut self, ui: &mut egui::Ui, rect: egui::Rect) {
        if self.sketch_in_3d().is_some() {
            return;
        }
        let now = ui.input(|i| i.time);
        match crate::cube::show(ui, rect, &self.docs[self.active].camera, &self.i18n) {
            Some(crate::cube::Ask::Look(d)) => {
                let d = datum_math::Vec3::new(d[0].into(), d[1].into(), d[2].into());
                self.docs[self.active].turn = Some(crate::cube::Turn::toward(&self.docs[self.active].camera, d, now, false));
                // The turn goes on in the frames to come: a click asks for none by itself.
                ui.ctx().request_repaint();
            }
            Some(crate::cube::Ask::Roll(quarter)) => {
                self.docs[self.active].turn =
                    Some(crate::cube::Turn::to(&self.docs[self.active].camera, self.docs[self.active].camera.rolled(quarter), now, false));
                ui.ctx().request_repaint();
            }
            Some(crate::cube::Ask::Home) => self.home(ui),
            Some(crate::cube::Ask::Orbit(dx, dy)) => {
                self.docs[self.active].turn = None;
                self.docs[self.active].camera.orbit(dx, dy);
            }
            None => {}
        }
    }

    /// Turns to the home view, the default direction, and fits the model there.
    fn home(&mut self, ui: &egui::Ui) {
        let c = Camera::default();
        self.docs[self.active].turn = Some(crate::cube::Turn::to(&self.docs[self.active].camera, [c.right, c.up], ui.input(|i| i.time), true));
        ui.ctx().request_repaint();
    }
}

/// Where clip coordinates `c` of a point in front of the eye show in `rect`.
fn in_rect(c: [f32; 4], rect: egui::Rect) -> egui::Pos2 {
    rect.center() + egui::vec2(c[0] / c[3] * rect.width() * 0.5, -c[1] / c[3] * rect.height() * 0.5)
}

/// Where point `q` (relative to the anchor) shows in `rect` through view-projection `m`, if in
/// front of the eye.
fn on_screen(m: &[f32; 16], q: datum_math::Vec3, rect: egui::Rect) -> Option<egui::Pos2> {
    let c = crate::camera::clip(m, q);
    (c[3] > 0.0).then(|| in_rect(c, rect))
}

impl Viewer {
    /// The mouse and keys while a sketch is edited: hover, select, drag points, pan, zoom,
    /// delete, Esc.
    /// The menu a held right click opened (D155): a pattern's numbers and the elements it
    /// copies, or what to do with the copies selected; previewed as it changes, sent on Done.
    fn sketch_menu(&mut self, ctx: &egui::Context) {
        let d = &mut self.docs[self.active];
        let (Some(sk), Some(menu)) = (&mut d.sketch, &mut d.menu) else { return };
        let at = match menu {
            Menu::Pattern { at, .. } | Menu::Copies { at, .. } | Menu::Polygon { at, .. } | Menu::Note { at, .. } => *at,
        };
        // What the menu ends in: sent, and what follows it.
        enum End {
            Stay,
            Cancel,
            Send(serde_json::Map<String, Json>),
            Edit(String),
        }
        let mut end = End::Stay;
        let (esc, enter) = ctx.input(|i| (i.key_pressed(egui::Key::Escape), i.key_pressed(egui::Key::Enter)));
        egui::Area::new(egui::Id::new("datum_sketch_menu")).fixed_pos(at).order(egui::Order::Foreground).show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| match menu {
                Menu::Note { why, .. } => {
                    ui.label(why.as_str());
                    if ui.button(self.i18n.t("ok", "OK")).clicked() || esc || enter {
                        end = End::Cancel;
                    }
                }
                Menu::Pattern { form, error, .. } => {
                    ui.strong(form.title(&self.i18n));
                    if matches!(form.base, crate::pattern::Base::Along { closed: true, .. }) {
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut form.fill, true, self.i18n.t("pattern-fill", "Fill it"));
                            ui.radio_value(&mut form.fill, false, self.i18n.t("pattern-outline", "Along its outline"));
                        });
                    }
                    if matches!(form.base, crate::pattern::Base::Along { closed: false, .. }) {
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut form.offset, false, self.i18n.t("pattern-row-along", "Along"));
                            ui.radio_value(&mut form.offset, true, self.i18n.t("pattern-parallel", "Parallel copies"));
                        });
                    }
                    for (row, keys, flip) in form.rows(&self.i18n) {
                        ui.horizontal(|ui| {
                            ui.label(row);
                            if let Some(i) = flip
                                && crate::icons::tile(
                                    ui,
                                    self.i18n.t("pattern-flip", "The other way"),
                                    self.i18n.t("pattern-flip", "The other way"),
                                    form.flip[i],
                                    true,
                                    |p, c, colour| crate::icons::paint(p, c, crate::icons::Icon::Flip, colour),
                                )
                                .clicked()
                            {
                                form.flip[i] = !form.flip[i];
                            }
                        });
                        egui::Grid::new(("datum_pattern_row", row)).num_columns(2).show(ui, |ui| {
                            for k in keys {
                                ui.label(crate::pattern::PatternForm::label(&self.i18n, k));
                                if let Some(t) = form.fields.get_mut(k) {
                                    let r = ui.add_sized([90.0, ui.spacing().interact_size.y], egui::TextEdit::singleline(t).hint_text("—"));
                                    if matches!(k, "n1" | "n") {
                                        self.spots.insert("pattern.count", r.rect);
                                    }
                                }
                                ui.end_row();
                            }
                        });
                    }
                    if matches!(form.base, crate::pattern::Base::Along { .. }) && !form.fill && !form.offset {
                        ui.checkbox(&mut form.rotate, self.i18n.t("pattern-rotate", "Turn with the path"));
                    }
                    if form.offset {
                        let names = [self.i18n.t("pattern-bound-start", "Start stops at"), self.i18n.t("pattern-bound-end", "End stops at")];
                        for (i, name) in names.into_iter().enumerate() {
                            ui.horizontal(|ui| {
                                let hint =
                                    self.i18n.t("pattern-bound-hint", "Select a group or the curves that stop this end; construction ones too");
                                if ui.selectable_label(form.bounding == Some(i), name).on_hover_text(hint).clicked() {
                                    form.bounding = if form.bounding == Some(i) { None } else { Some(i) };
                                    sk.selected.clear();
                                }
                                match &form.bound[i] {
                                    None => ui.weak(self.i18n.t("pattern-bound-none", "stays where it is")),
                                    Some(crate::pattern::Bound::Named(g)) => ui.weak(format!("`{g}`")),
                                    Some(crate::pattern::Bound::New(c)) => {
                                        ui.weak(self.i18n.f("pattern-picked", "{ $n } picked", &[("n", &c.len().to_string())]))
                                    }
                                };
                                if form.bound[i].is_some() && ui.small_button("×").clicked() {
                                    form.bound[i] = None;
                                }
                            });
                        }
                    }
                    if !form.offset {
                        ui.horizontal(|ui| {
                            let hint = self
                                .i18n
                                .t("pattern-select-hint", "Click or frame what to copy (holes and the like); Shift or Ctrl adds or takes away");
                            let select = ui.selectable_label(form.picking, self.i18n.t("pattern-select", "Select elements"));
                            self.spots.insert("pattern.select", select.rect);
                            if select.on_hover_text(hint).clicked() && !form.picking {
                                form.picking = true;
                                sk.selected.clear();
                            }
                            match (form.cell.len(), &form.of) {
                                (0, Some(of)) => ui.weak(self.i18n.f("pattern-copies-of", "copies `{ $of }`", &[("of", of)])),
                                (n, _) => ui.weak(self.i18n.f("pattern-picked", "{ $n } picked", &[("n", &n.to_string())])),
                            };
                        });
                    }
                    if !form.picking || !form.cell.is_empty() || form.of.is_some() {
                        *error = form.preview(sk).err().or_else(|| sk.placed.as_ref().err().cloned());
                    }
                    // Not while a number is being typed: `0` on its way to `0.5` is no mistake yet.
                    if let Some(e) = error.as_ref().filter(|_| !ui.ctx().text_edit_focused()) {
                        ui.colored_label(ui.visuals().error_fg_color, e.as_str());
                    }
                    let ready = error.is_none() && (!form.cell.is_empty() || form.of.is_some() || form.offset);
                    ui.horizontal(|ui| {
                        let r = ui.add_enabled(ready, egui::Button::new(self.i18n.t("done", "Done")));
                        self.spots.insert("pattern.done", r.rect);
                        if (r.clicked() || (enter && ready))
                            && let Ok(Some(p)) = form.patch()
                        {
                            end = End::Send(p);
                        }
                        if ui.button(self.i18n.t("cancel", "Cancel")).clicked() || esc {
                            end = End::Cancel;
                        }
                    });
                }
                Menu::Copies { form, .. } => {
                    let n = form.copies.len();
                    let count = n.to_string();
                    match form.pattern() {
                        Some(p) if n == 1 => ui.strong(self.i18n.f("pattern-copy-of", "{ $n } copy of `{ $name }`", &[("n", &count), ("name", p)])),
                        Some(p) => ui.strong(self.i18n.f("pattern-copies-of-name", "{ $n } copies of `{ $name }`", &[("n", &count), ("name", p)])),
                        None => ui.strong(self.i18n.f("pattern-copies", "{ $n } copies", &[("n", &count)])),
                    };
                    let axes = form.axes(sk, &self.i18n);
                    egui::Grid::new("datum_copies_shift").num_columns(2).show(ui, |ui| {
                        for (axis, shift) in axes.iter().zip(&mut form.shift) {
                            ui.label(*axis);
                            ui.add_sized([90.0, ui.spacing().interact_size.y], egui::TextEdit::singleline(shift).hint_text("0"));
                            ui.end_row();
                        }
                    });
                    let shifted = form.shifted(sk);
                    form.preview(sk, &shifted);
                    ui.horizontal(|ui| {
                        let shift = ui.button(self.i18n.t("pattern-shift", "Shift"));
                        let hint = self.i18n.t("pattern-shift-hint", "Move them by these numbers; both empty: back where the pattern puts them");
                        if shift.on_hover_text(hint).clicked() || enter {
                            end = End::Send(shifted);
                        }
                        let leave = ui.button(self.i18n.t("pattern-leave", "Leave out"));
                        if leave.on_hover_text(self.i18n.t("pattern-leave-hint", "No copy there (Del does it too)")).clicked() {
                            end = End::Send(form.removed(sk));
                        }
                    });
                    ui.horizontal(|ui| {
                        if let Some(p) = form.pattern().map(String::from) {
                            if ui.button(self.i18n.t("pattern-edit", "Edit pattern…")).clicked() {
                                end = End::Edit(p.clone());
                            }
                            let delete = ui.button(self.i18n.t("pattern-delete", "Delete pattern"));
                            if delete.on_hover_text(self.i18n.t("pattern-delete-hint", "The copies go; the elements copied stay")).clicked() {
                                let mut m = serde_json::Map::new();
                                m.insert("patterns".into(), json!({ p: null }));
                                end = End::Send(m);
                            }
                        }
                        if ui.button(self.i18n.t("cancel", "Cancel")).clicked() || esc {
                            end = End::Cancel;
                        }
                    });
                }
                Menu::Polygon { group, sides, error, .. } => {
                    ui.strong(self.i18n.t("polygon-form", "Polygon"));
                    ui.horizontal(|ui| {
                        ui.label(self.i18n.t("polygon-form-sides", "Sides"));
                        ui.add_sized([90.0, ui.spacing().interact_size.y], egui::TextEdit::singleline(sides).hint_text("—"));
                    });
                    let count = crate::polygon::least_of(sk, group).and_then(|least| crate::polygon::typed(sides, least));
                    if let Some(e) = error.as_ref().filter(|_| !ui.ctx().text_edit_focused()) {
                        ui.colored_label(ui.visuals().error_fg_color, e.as_str());
                    }
                    ui.horizontal(|ui| {
                        let ready = count.is_some();
                        if ui.add_enabled(ready, egui::Button::new(self.i18n.t("done", "Done"))).clicked() || (enter && ready) {
                            match count.and_then(|n| crate::polygon::reedit(sk, group, n)) {
                                Some(p) => end = End::Send(p),
                                None => *error = Some(self.i18n.t("polygon-form-failed", "The polygon cannot be rebuilt").into()),
                            }
                        }
                        if ui.button(self.i18n.t("cancel", "Cancel")).clicked() || esc {
                            end = End::Cancel;
                        }
                    });
                }
            });
        });
        match end {
            End::Stay => {}
            End::Cancel => {
                menu.cancel(sk);
                d.menu = None;
            }
            End::Send(p) => {
                menu.cancel(sk);
                sk.selected.clear();
                let params = sk.apply(p);
                d.menu = None;
                self.send(Request::Command("edit_sketch", params));
            }
            End::Edit(name) => {
                menu.cancel(sk);
                sk.selected.clear();
                d.menu = Some(match crate::pattern::PatternForm::edit(sk, &name) {
                    Ok(form) => Menu::Pattern { at, form, error: None },
                    Err(why) => Menu::Note { at, why },
                });
            }
        }
    }

    fn sketch_input(&mut self, ui: &egui::Ui, rect: egui::Rect, r: &egui::Response, offset: Option<(f64, f64)>) {
        let d = &mut self.docs[self.active];
        let Some(sk) = &mut d.sketch else { return };
        let h = f64::from(rect.height());
        let nav = navigation(ui, r, self.touchpad);
        // The tool over: the view is the sketch's again (D248).
        if sk.turned.is_some() && sk.draft.tool != Tool::Project {
            sk.set_turned(None);
        }
        // Projecting, a left drag turns the view to the model: parts lying over one another hide
        // what is under them from the sketch's plane.
        if sk.draft.tool == Tool::Project
            && d.forming_owner.is_none()
            && !sk.on_blank()
            && r.dragged_by(egui::PointerButton::Primary)
            && !nav.space
            && let Some(m) = &d.model
        {
            if sk.turned.is_none() {
                let (anchor, radius) = sphere(&m.scene);
                sk.set_turned(Some(crate::turned::Turned::new(&sk.camera, &d.camera, anchor, radius)));
            }
            if let Some(t) = &mut sk.turned {
                t.camera.orbit(f64::from(r.drag_delta().x), f64::from(r.drag_delta().y));
            }
        }
        if let Some(t) = &mut sk.turned {
            if nav.pan != egui::Vec2::ZERO {
                t.camera.pan(f64::from(nav.pan.x), f64::from(nav.pan.y), h);
            }
            if nav.zoom != 1.0 {
                t.camera.zoom(nav.zoom);
            }
            if let (Some(m), Some((x, y))) = (&d.model, offset) {
                t.look_at(&m.scene, &m.bodies, [f64::from(rect.width()), h], x, y);
            }
        } else {
            if nav.pan != egui::Vec2::ZERO {
                sk.camera.pan(f64::from(nav.pan.x), f64::from(nav.pan.y), h);
            }
            if nav.zoom != 1.0 {
                let (x, y) = offset.unwrap_or((0.0, 0.0));
                sk.camera.zoom_at(nav.zoom, x, y, h);
            }
        }
        // Space held: the left button moves the view, and draws, selects or drags nothing.
        if nav.space {
            return;
        }
        // Tab turns the fillet tool into chamfers and back, the size kept.
        if sk.draft.tool == Tool::Fillet && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab)) {
            sk.draft.chamfer = !sk.draft.chamfer;
        }
        // Tab: the offset or the middle line between two walls.
        if sk.draft.tool == Tool::Offset && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab)) {
            sk.draft.midline = !sk.draft.midline;
            sk.draft.wall = None;
        }
        // Tab: the mirror keeps the original, or leaves only the copy.
        if sk.draft.tool == Tool::Mirror && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab)) {
            sk.draft.mirror_moves = !sk.draft.mirror_moves;
        }
        let mut sent = Vec::new();
        let mut leave = false;
        // An element dragged from the palette and let go here: it hangs at the cursor there, its
        // base point waits for a click (the pointer belongs to the palette while it is dragged).
        if let (Some(t), Some(pos)) = (r.dnd_release_payload::<Json>(), ui.input(|i| i.pointer.latest_pos())) {
            sk.draft.choose((*t).clone());
            sk.field = None;
            let mut draft = std::mem::take(&mut sk.draft);
            draft.track(sk, f64::from(pos.x - rect.center().x), f64::from(pos.y - rect.center().y), h, false);
            sk.draft = draft;
        }
        let typing = ui.ctx().text_edit_focused();
        // H, V in the dimension tool, its sub-mode: horizontal or vertical, for what is picked
        // next, or for the dimension open while its value is not typed yet (then letters go to
        // the field: a formula).
        if sk.draft.tool == Tool::Dimension {
            let untouched = match (&sk.field, &sk.draft.asked) {
                (None, _) => !typing,
                (Some(f), Some(t)) => f.text == *t,
                (Some(_), None) => false,
            };
            for (key, axis) in [(egui::Key::H, Axis::Horizontal), (egui::Key::V, Axis::Vertical)] {
                if untouched && ui.input_mut(|i| crate::actions::pressed(i, &egui::KeyboardShortcut::new(egui::Modifiers::NONE, key))) {
                    let letter = format!("{key:?}");
                    ui.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Text(t) if t.eq_ignore_ascii_case(&letter))));
                    sk.toggle_axis(axis);
                }
            }
        }
        if !typing {
            // Copy: the selection as an element, on the clipboard as JSON. Paste: an element
            // from the clipboard (a copy, or one written by hand or by an agent), placed by clicks.
            let (copy, paste) = ui.input(|i| {
                let copy = i.events.iter().any(|e| matches!(e, egui::Event::Copy));
                let paste = i.events.iter().find_map(|e| if let egui::Event::Paste(t) = e { Some(t.clone()) } else { None });
                (copy, paste)
            });
            // Measuring, the values are copied instead (D177).
            if copy && sk.draft.tool == Tool::Measure {
                ui.ctx().copy_text(crate::measure::lines(&sk.draft.measured, &self.i18n).join("\n"));
            } else if copy && let Some(t) = sk.copy() {
                ui.ctx().copy_text(serde_json::to_string_pretty(&t).unwrap_or_default());
            }
            if let Some(t) = paste.and_then(|p| serde_json::from_str::<Json>(&p).ok()).filter(|t| datum_model::library::check("sketch", t).is_ok()) {
                sk.draft.choose(t);
                sk.field = None;
            }
        }
        // Placing a library element (D184). By presets (F4, D176) one of them is always chosen:
        // the one in the preview.
        let stage = sk.draft.stage(&sk.modes);
        let sizes = stage == Some(crate::draw::Stage::Sizes);
        let base = sk.draft.clicks.first().map(|c| c.at);
        let presets: Vec<String> = sk
            .draft
            .template
            .as_ref()
            .filter(|_| sk.draft.by_presets(&sk.modes))
            .and_then(|t| t["presets"].as_object())
            .map(|p| p.keys().cloned().collect())
            .unwrap_or_default();
        if !presets.is_empty() && !sk.draft.preset.as_ref().is_some_and(|p| presets.contains(p)) {
            sk.draft.preset = Some(presets[0].clone());
            sk.draft.answers.clear();
        }
        // Its sizes by presets: the list by the base point, filtered by the text typed (the
        // field has the keyboard), ↑ ↓ move the chosen one, which the preview shows.
        let filter_id = egui::Id::new("datum_sketch_preset_filter");
        let (mut picking, mut nothing_picked, mut picker_esc) = (false, false, false);
        if let (true, Some(base)) = (sizes && !presets.is_empty(), base) {
            let stored = ui.data(|d| d.get_temp::<String>(filter_id));
            let fresh = stored.is_none();
            let mut text = stored.unwrap_or_default();
            let (up, down) = ui.input_mut(|i| {
                (i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp), i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown))
            });
            let (x, y) = sk.camera.offset(base, h);
            let pos = rect.center() + egui::vec2(x as f32 + 14.0, y as f32 + 14.0);
            let draft = &mut sk.draft;
            egui::Area::new(egui::Id::new("datum_sketch_presets")).fixed_pos(pos).order(egui::Order::Foreground).show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    let o = egui::TextEdit::singleline(&mut text).id(egui::Id::new("datum_sketch_preset_text")).desired_width(160.0).show(ui);
                    o.response.request_focus();
                    let lower = text.to_lowercase();
                    let shown: Vec<&String> = presets.iter().filter(|n| n.to_lowercase().contains(&lower)).collect();
                    let at = draft.preset.as_ref().and_then(|p| shown.iter().position(|n| *n == p));
                    let k = match at {
                        Some(k) if up => (k + shown.len() - 1) % shown.len(),
                        Some(k) if down => (k + 1) % shown.len(),
                        Some(k) => k,
                        None => 0,
                    };
                    if let Some(name) = shown.get(k).filter(|n| draft.preset.as_ref() != Some(**n)) {
                        draft.preset = Some((*name).clone());
                        draft.answers.clear();
                    }
                    nothing_picked = shown.is_empty();
                    let moved = up || down || fresh || o.response.changed();
                    egui::ScrollArea::vertical().max_height(ui.spacing().interact_size.y * 12.0).show(ui, |ui| {
                        for (i, name) in shown.iter().enumerate() {
                            let row = ui.selectable_label(i == k, name.as_str());
                            if row.clicked() {
                                draft.preset = Some((*name).clone());
                                draft.answers.clear();
                            }
                            if i == k && moved {
                                row.scroll_to_me(None);
                            }
                        }
                    });
                    place_mirror(ui, &self.keys, &self.i18n, &mut draft.mirror);
                });
            });
            ui.data_mut(|d| d.insert_temp(filter_id, text));
            picking = true;
            picker_esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
        } else {
            ui.data_mut(|d| d.remove::<String>(filter_id));
        }
        // Its parameters in the sizes stage: the field by the base point asks them, one by one,
        // Tab to the next; a preset fills them all (D98).
        let names = sk
            .draft
            .template
            .as_ref()
            .filter(|_| sizes && presets.is_empty())
            .and_then(|t| datum_model::library::parameter_names(t).ok())
            .unwrap_or_default();
        // Its sockets before them, one by one: what the one asked takes, by the cursor (D116).
        if stage == Some(crate::draw::Stage::Sockets)
            && let (Some(t), Some(spot)) = (&sk.draft.template, &sk.draft.cursor)
        {
            let all = datum_model::library::sockets(t);
            if let Some((label, kind)) = all.get(sk.draft.sockets.len()) {
                let (x, y) = sk.camera.offset(spot.at, h);
                let pos = rect.center() + egui::vec2(x as f32 + 14.0, y as f32 + 14.0);
                let kind = match kind.as_str() {
                    "line" => self.i18n.t("socket-line", "line"),
                    "point" => self.i18n.t("socket-point", "point"),
                    "curve" => self.i18n.t("socket-curve", "curve"),
                    "circle" => self.i18n.t("socket-circle", "circle"),
                    other => other,
                };
                let left = (all.len() - sk.draft.sockets.len()).to_string();
                let text = self.i18n.f(
                    "socket-ask",
                    "{ $label } — click a { $kind } · Enter skips ({ $left } left)",
                    &[("label", label), ("kind", kind), ("left", &left)],
                );
                // The element may be placed mirrored instead (D258): the same switch as its
                // parameter field below, and the M key, while the element is being placed.
                egui::Area::new(egui::Id::new("datum_sketch_link")).fixed_pos(pos).order(egui::Order::Foreground).show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.label(text);
                        place_mirror(ui, &self.keys, &self.i18n, &mut sk.draft.mirror);
                    });
                });
            }
        }
        if names.is_empty() {
            if sk.field.as_ref().is_some_and(|f| matches!(f.entry, Entry::Parameter(_))) {
                sk.field = None;
            }
        } else if let Some(at) = base {
            let k = sk.draft.asking % names.len();
            match &mut sk.field {
                Some(f) if f.entry == Entry::Parameter(k) => f.at = at,
                _ => {
                    if let Some(element) = &sk.draft.template {
                        let text = crate::templates::asked(element, sk.draft.preset.as_deref(), &sk.draft.answers, &names[k]);
                        sk.field = Some(Field { entry: Entry::Parameter(k), text, at });
                    }
                }
            }
        }
        // The field by the cursor (a parameter's, by the base point): a value typed while drawing,
        // a parameter of an element placed, or a dimension's. Enter applies it, Esc drops it.
        let mut field_done = (false, false);
        let mut parameter_done = None;
        if let Some(f) = &mut sk.field {
            let (x, y) = sk.camera.offset(f.at, h);
            let pos = rect.center() + egui::vec2(x as f32 + 14.0, y as f32 + 14.0);
            let draft = &mut sk.draft;
            egui::Area::new(egui::Id::new("datum_sketch_field")).fixed_pos(pos).order(egui::Order::Foreground).show(ui.ctx(), |ui| {
                let asking = if let Entry::Parameter(k) = f.entry { Some(k) } else { None };
                let id = egui::Id::new("datum_sketch_field_text").with(asking);
                if let Some((k, element)) = asking.zip(draft.template.as_ref()) {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        parameter_done = PlacementParameters { element, names: &names, preset: &mut draft.preset, answers: &mut draft.answers }.show(
                            ui,
                            id,
                            k,
                            &mut f.text,
                            &self.i18n,
                        );
                        place_mirror(ui, &self.keys, &self.i18n, &mut draft.mirror);
                    });
                    field_done = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
                    return;
                }
                let fresh = !ui.memory(|m| m.has_focus(id));
                let mut out = egui::TextEdit::singleline(&mut f.text).id(id).desired_width(110.0).show(ui);
                // A click anywhere but the field leaves a dimension's or a circle's size field
                // (D286): the size stands as it was, the command as it ran. A field of drawing
                // or an element's parameters waits for Enter or Esc.
                // A dimension's or a parameter's value comes selected, to be typed over; a value
                // typed while drawing goes on from its first digit.
                if fresh && f.entry != Entry::Draw {
                    out.state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(f.text.chars().count()),
                    )));
                    out.state.store(ui.ctx(), id);
                }
                out.response.request_focus();
                field_done = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
                // A click anywhere but the field leaves a dimension's or a circle's size field
                // (D286): the size stands as it was, the command as it ran. A field of drawing
                // or an element's parameters waits for Enter or Esc.
                if !f.entry.drawing() && out.response.clicked_elsewhere() {
                    field_done.1 = true;
                }
            });
            // While drawing, the value sizes what is drawn as it is typed.
            if f.entry == Entry::Draw {
                let v = value_of(&f.text);
                let lookup = |n: &str| sk.params.get(n).copied().ok_or_else(|| datum_math::expr::ExprError::Unknown(n.to_string()));
                let size = serde_json::from_value::<datum_math::expr::Num>(v.clone()).ok().and_then(|n| n.resolve(&lookup).ok());
                sk.draft.typed = size.filter(|s| *s > 0.0).map(|s| (v, s));
            }
        }
        // Another parameter asked (Tab, or a preset chosen): the field opens again on it.
        if let Some(k) = parameter_done {
            sk.draft.asking = k;
            sk.field = None;
        }
        // Esc on a parameter ends placing the element, as Esc ends any command.
        if field_done.1 && sk.field.as_ref().is_some_and(|f| matches!(f.entry, Entry::Parameter(_))) {
            sk.draft.escape();
        }
        let typing_field = sk.field.is_some();
        if field_done.1 {
            sk.field = None;
            sk.draft.typed = None;
            // A circle placed for its diameter's field (D286): Esc takes the size back, the
            // circle stays as drawn, and the command ends, as Esc always does.
            if sk.draft.sized.take().is_some() {
                sk.draft.escape();
            }
        }
        // The fillet tool's presets by the arrows (D283): up the next larger, down the next
        // smaller, around; the chamfers' presets while Tab has turned it to chamfers.
        if sk.draft.tool == Tool::Fillet && !typing_field && !typing {
            let mut step = None;
            for (key, up) in [(egui::Key::ArrowUp, true), (egui::Key::ArrowDown, false)] {
                if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key)) {
                    step = Some(up);
                }
            }
            if let Some(up) = step {
                // D284: a chamfer's pair steps by its first size, the one the geometry uses.
                let presets: Vec<f64> =
                    if sk.draft.chamfer { sk.draft.chamfer_presets.iter().map(|(a, _)| *a).collect() } else { sk.draft.fillet_presets.clone() };
                if let Some(v) = crate::draw::preset_step(&presets, sk.draft.fillet.as_ref().map_or(f64::NAN, |(_, v)| *v), up) {
                    sk.draft.fillet = Some((json!(v), v));
                }
            }
        }
        // A digit typed while drawing opens the field with it.
        if !typing_field && !typing && sk.draft.takes_value() {
            let first = ui.input(|i| i.events.iter().find_map(|e| if let egui::Event::Text(t) = e { Some(t.clone()) } else { None }));
            if let (Some(t), Some(spot)) = (first.filter(|t| t.starts_with(|c: char| c.is_ascii_digit() || c == '.' || c == '-')), &sk.draft.cursor) {
                sk.field = Some(Field { entry: Entry::Draw, text: t, at: spot.at });
            }
        }
        if sk.draft.tool != Tool::Select {
            let free = ui.input(|i| i.modifiers.shift);
            let mut draft = std::mem::take(&mut sk.draft);
            let before = draft.chain.as_ref().map(|c| c.at);
            // As in Inventor: a drag from the chain's end draws a tangent arc.
            if r.drag_started_by(egui::PointerButton::Primary)
                && let (Some(c), Some(o)) = (&draft.chain, ui.input(|i| i.pointer.press_origin()))
                && c.last.is_some()
            {
                let (x, y) = sk.camera.offset(c.at, h);
                let at = rect.center() + egui::vec2(x as f32, y as f32);
                draft.tangent |= o.distance(at) <= 10.0;
            }
            if let Some((x, y)) = offset {
                draft.track(sk, x, y, h, free);
            }
            let placing =
                r.clicked() || (draft.tangent && r.drag_stopped_by(egui::PointerButton::Primary)) || (field_done.0 && draft.typed.is_some());
            if draft.tool == Tool::Measure {
                if r.clicked()
                    && let Some((x, y)) = offset
                {
                    crate::measure::take(&mut draft.measured, sk.measure_at(x, y, h), free);
                    draft.measured_at = sk.camera.at(x, y, h);
                }
            } else if draft.tool == Tool::Dimension {
                // A frame from an empty place, either way, picks what it touches to dimension: two
                // lines, their angle.
                if r.drag_started_by(egui::PointerButton::Primary)
                    && let Some(o) = ui.input(|i| i.pointer.press_origin())
                {
                    let (x, y) = (f64::from(o.x - rect.center().x), f64::from(o.y - rect.center().y));
                    if sk.point_at(x, y, h).is_none() && sk.curve_at(x, y, h).is_none() {
                        sk.frame = Some(SelectFrame { ends: [(x, y); 2], touching: true });
                    }
                }
                if let Some(framed) = sk.frame_to(offset, r.drag_stopped(), h, |t| crate::sketch::label_size(ui.painter(), t)) {
                    draft.picks = sk.dimension_framed(&framed, draft.axis);
                }
                if r.clicked()
                    && let Some((x, y)) = offset
                {
                    // An element picked, or the place where the dimension goes.
                    let pick = sk.point_at(x, y, h).map(Pick2::Point).or_else(|| sk.curve_at(x, y, h).map(Pick2::Curve));
                    let at = sk.camera.at(x, y, h);
                    // An arc again: its angle, after its radius.
                    let again = |p: &Pick2| matches!((p, &draft.picks[..]), (Pick2::Curve(n), [q]) if q == p && sk.placed.as_ref().is_ok_and(|s| s.arcs.contains_key(n)));
                    match pick {
                        Some(p) if !draft.picks.contains(&p) || again(&p) => {
                            // A third pick starts a dimension anew; a second changes the one
                            // open (a line's length into its distance to a point or a parallel).
                            if draft.picks.len() == 2 {
                                draft.picks.clear();
                            }
                            draft.picks.push(p);
                            // A curve, a point and a line, an arc's ends: dimensioned at once.
                            draft.asked =
                                if sk.dimension_now(&draft.picks, at, draft.axis) { sk.field.as_ref().map(|f| f.text.clone()) } else { None };
                        }
                        Some(_) => {}
                        // Where the dimension between two points goes.
                        None => {
                            if draft.asked.is_none()
                                && let Some((c, key, now)) = sk.dimension(&draft.picks, at, draft.axis)
                            {
                                sk.ask(c, key, now, at);
                            }
                            draft.picks.clear();
                            draft.axis = None;
                            draft.asked = None;
                        }
                    }
                }
            } else if let Tool::Constrain(kind) = draft.tool {
                if r.clicked()
                    && let (Some((x, y)), Ok(placed)) = (offset, &sk.placed)
                {
                    use crate::constrain::{Step, Want, step, wants};
                    let point = || sk.point_at(x, y, h).map(Pick2::Point);
                    let curve = || sk.curve_at(x, y, h).map(Pick2::Curve);
                    let pick = match wants(kind, &draft.picks) {
                        Want::Point => point(),
                        Want::Curve => curve(),
                        Want::Either => point().or_else(curve),
                    };
                    if let Some(p) = pick {
                        draft.picks.push(p);
                        let outcome = step(kind, &draft.picks, placed);
                        if outcome != Step::More {
                            draft.picks.clear();
                        }
                        let tried = match outcome {
                            Step::More => Ok(None),
                            Step::Done(c) => {
                                // Two circles made equal fix a diameter, not a point: the kernel
                                // refuses a repeat itself.
                                let circles = &sk.json["sketch"]["circles"];
                                let points = !(c["type"] == "equal_radius"
                                    && c["curves"].as_array().into_iter().flatten().all(|n| n.as_str().is_some_and(|n| circles.get(n).is_some())));
                                let mut patch = serde_json::Map::new();
                                patch.insert("add_constraints".into(), json!([c]));
                                sk.try_apply(patch, points).map(Some)
                            }
                            Step::Wrong(kind) => {
                                let (name, what) = crate::constrain::text(&self.i18n, kind);
                                Err(format!("{name}: {what}"))
                            }
                        };
                        match tried {
                            Ok(Some(p)) => {
                                sk.conflict = None;
                                sent.push(Request::Command("edit_sketch", p));
                            }
                            Ok(None) => {}
                            Err(why) => sk.conflict = Some(crate::dims::Conflict { constraint: Json::Null, why }),
                        }
                    }
                }
            } else if placing && let Some(patch) = draft.click(sk) {
                sent.push(Request::Command("edit_sketch", sk.apply(patch)));
                // A circle placed untyped: its diameter's field opens at the click, the value
                // selected (D286); Esc keeps the circle unsized, digits give the real size. The
                // draft is taken out of `sk` while the click runs, so it comes from the local one.
                if let Some((n, at)) = &draft.sized {
                    sk.edit_label(&crate::sketch::Pick::Curve(n.clone()), *at);
                }
                if field_done.0 || typing_field {
                    sk.field = None;
                }
            }
            // Enter while placing an element, in its field or out of any: the anchor goes where the
            // cursor is, a socket is skipped, the sizes are taken (once, whichever handles it).
            let in_field = picking || sk.field.as_ref().is_some_and(|f| matches!(f.entry, Entry::Parameter(_)));
            let enter = draft.tool == Tool::Template && !nothing_picked && (in_field || !typing) && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if enter && let Some(patch) = draft.enter(sk) {
                sent.push(Request::Command("edit_sketch", sk.apply(patch)));
            }
            // Enter on a dimension's value (the dimension tool opened it).
            if field_done.0
                && sk.field.as_ref().is_some_and(|f| !f.entry.drawing())
                && let Some(p) = sk.commit_field()
            {
                sent.push(Request::Command("edit_sketch", p));
                draft.sized = None;
            }
            // The dimension the picks made is in (or its field gone): the next pick starts anew.
            if draft.asked.is_some() && sk.field.is_none() {
                draft.picks.clear();
                draft.axis = None;
                draft.asked = None;
            }
            // Esc, or a right click (a right drag pans): the mouse alone ends the command too.
            if (!typing && !typing_field && ui.input(|i| i.key_pressed(egui::Key::Escape))) || picker_esc || r.secondary_clicked() {
                draft.escape();
            }
            // A point put out of sight (a length typed): the view follows it, the command goes on.
            if let Some(at) = draft.chain.as_ref().map(|c| c.at).filter(|at| Some(*at) != before) {
                sk.camera.follow(at, f64::from(rect.width()), h);
            }
            sk.draft = draft;
            for r in sent {
                self.send(r);
            }
            return;
        }
        if sk.drag.is_none() {
            let painter = ui.painter();
            sk.hover = offset.and_then(|(x, y)| sk.hit(x, y, h, |t| crate::sketch::label_size(painter, t)));
        }
        // A drag starts a few pixels from where the button went down: what is there is dragged;
        // from an empty place, a selection frame.
        if r.drag_started_by(egui::PointerButton::Primary)
            && let Some(o) = ui.input(|i| i.pointer.press_origin())
        {
            let (x, y) = (f64::from(o.x - rect.center().x), f64::from(o.y - rect.center().y));
            sk.hover = sk.hit(x, y, h, |t| crate::sketch::label_size(ui.painter(), t));
            if !sk.start_drag(sk.camera.at(x, y, h)) && sk.hover.is_none() {
                sk.frame = Some(SelectFrame { ends: [(x, y); 2], touching: false });
            }
        }
        if let Some(framed) = sk.frame_to(offset, r.drag_stopped(), h, |t| crate::sketch::label_size(ui.painter(), t)) {
            crate::select::frame(&mut sk.selected, framed, ui.input(|i| crate::select::adding(&i.modifiers)));
        }
        if sk.drag.is_some() {
            if let Some((x, y)) = offset {
                sk.drag_to(sk.camera.at(x, y, h), crate::draw::SNAP_POINT * sk.camera.per_pixel(h));
            }
            if r.drag_stopped()
                && let Some(p) = sk.end_drag()
            {
                sent.push(Request::Command("edit_sketch", p));
            }
        }
        // A dimension changes on a double click.
        if r.double_clicked()
            && let (Some(p @ (Pick::Constraint(_) | Pick::Curve(_) | Pick::Copy(..))), Some((x, y))) = (sk.hover.clone(), offset)
        {
            sk.edit_label(&p, sk.camera.at(x, y, h));
        }
        if field_done.0
            && let Some(p) = sk.commit_field()
        {
            sent.push(Request::Command("edit_sketch", p));
        }
        // Keeping a selection in the library: a click picks its insertion point instead.
        if let Some(k) = self.keeping.as_mut().filter(|k| k.picking.is_some()) {
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                k.picking = None;
            } else if r.clicked()
                && let (Some(i), Some((x, y))) = (k.picking, offset)
            {
                match sk.point_at(x, y, h).filter(|p| k.element["sketch"]["points"].get(p).is_some()) {
                    Some(p) => {
                        k.anchor(i, Some(p));
                        k.picking = None;
                        k.error = None;
                    }
                    None => k.error = Some(self.i18n.t("keep-not-own", "Not a point of the selection: pick one of its own").into()),
                }
            }
        } else if r.clicked() {
            // A polygon's group badge: a form of its sides count, the polygon rebuilt on Done.
            let polygon = match &sk.hover {
                Some(Pick::Group(g)) => crate::polygon::sides_of(sk, g).map(|n| (g.clone(), n)),
                _ => None,
            };
            if let Some((group, sides)) = polygon {
                if let Some(m) = d.menu.take() {
                    m.cancel(sk);
                }
                let at = ui.input(|i| i.pointer.latest_pos()).unwrap_or_else(|| ui.max_rect().center());
                d.menu = Some(Menu::Polygon { at, group, sides: sides.to_string(), error: None });
            } else {
                // A group's badge stands for what the group holds; inside a contour, off its
                // curves, the click takes the contour (D191: then E extrudes it).
                let picks = match sk.hover.clone() {
                    Some(Pick::Group(g)) => sk.group_picks(&g),
                    Some(Pick::Pattern(n)) => sk.pattern_copies(&n),
                    None => offset.map_or_else(Vec::new, |(x, y)| sk.contour_picks(x, y, h)),
                    p => p.into_iter().collect(),
                };
                crate::select::click(&mut sk.selected, picks, ui.input(|i| crate::select::adding(&i.modifiers)));
            }
        }
        // A right click held still for half a second: the menu of what is selected (D155); a
        // short one (a right drag pans): the last command again, as Enter, by the mouse alone.
        let (now, pos, down, pressed) = ui.input(|i| (i.time, i.pointer.latest_pos(), i.pointer.secondary_down(), i.pointer.secondary_pressed()));
        if pressed && r.hovered() {
            d.hold = pos.map(|p| (now, p, false));
        }
        let mut held = false;
        if let (Some((since, at, opened)), Some(p)) = (&mut d.hold, pos) {
            if !down || p.distance(*at) > 6.0 {
                // Let go, or moved: a drag pans. A hold that opened the menu repeats nothing.
                held = *opened;
                d.hold = None;
            } else if !*opened && now - *since >= HOLD {
                *opened = true;
                if let Some(m) = d.menu.take() {
                    m.cancel(sk);
                }
                d.menu = Some(Menu::open(sk, *at));
            } else if !*opened {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
            }
        }
        if r.secondary_clicked() && !held && d.menu.is_none() {
            sk.draft.again();
        }
        // The menu's pattern takes the selection as what stops its copies, previewed at once.
        if let Some(Menu::Pattern { form, error, .. }) = &mut d.menu
            && let Some(i) = form.bounding
        {
            form.take_bound(sk, i);
            *error = form.preview(sk).err();
        }
        // The menu's pattern takes the selection as the elements to copy, previewed at once.
        if let Some(Menu::Pattern { form, error, .. }) = &mut d.menu
            && form.picking
        {
            let before = form.cell.len();
            form.take_cell(sk);
            if before == 0 && !form.cell.is_empty() {
                form.suggest_steps(sk);
            }
            *error = form.preview(sk).err();
        }
        if d.menu.is_none() && !ui.ctx().text_edit_focused() && !typing_field && !field_done.1 {
            // Enter: the last command again (an Enter that put a value in is not one).
            if !field_done.0 && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                sk.draft.again();
            }
            if ui.input(|i| i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace))
                && let Some(p) = sk.delete()
            {
                sent.push(Request::Command("edit_sketch", p));
                sk.selected.clear();
            }
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                if sk.selected.is_empty() {
                    leave = true;
                } else {
                    sk.selected.clear();
                }
            }
        }
        for r in sent {
            self.send(r);
        }
        if leave {
            self.leave();
        }
    }
}

/// What the level worked in does to its parent, by `inspect`: the parent's features it changes,
/// its own features, the parent's parameters it sets otherwise, its own parameters.
pub(crate) fn marks(inspect: &Json) -> (Vec<String>, Vec<String>, Vec<String>, Vec<String>) {
    let level = inspect["level"].as_str();
    let this = inspect["levels"].as_array().into_iter().flatten().find(|l| Some(l["name"].as_str().unwrap_or_default()) == level);
    let names = |key: &str| -> Vec<String> {
        this.and_then(|l| l[key].as_array()).into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect()
    };
    (names("changed"), names("own"), names("parameters_set"), names("own_parameters"))
}

/// What parts and variants are, for the hint over them (D152).
const LEVELS: &str = "A part is a body of the base; a variant takes its part and changes only what differs (a length, a few \
                      holes): a change to the base reaches every variant. A dot: changed here, \
                      the undo arrow takes it back as the parent has it, + its own";

/// `prefix k`, the first not a level's name yet.
/// A variant as the panel lists it: name, parent, depth, part, error.
type LevelRow = (String, Option<String>, usize, Option<String>, Option<String>);

fn fresh(levels: &[LevelRow], prefix: &str) -> String {
    (1..).map(|k| format!("{prefix} {k}")).find(|n| !levels.iter().any(|l| &l.0 == n)).unwrap_or_default()
}

/// How long a right click is held still to open the menu, in seconds.
const HOLD: f64 = 0.5;

/// The menu a held right click opens on the sketch: by what is selected, a pattern (its kind
/// by the selection), or what to do with copies selected (D155).
#[derive(Clone)]
enum Menu {
    Pattern {
        at: egui::Pos2,
        form: crate::pattern::PatternForm,
        error: Option<String>,
    },
    Copies {
        at: egui::Pos2,
        form: crate::pattern::CopiesForm,
    },
    /// A polygon's group badge clicked: its sides count, rebuilt on Done in the same group.
    Polygon {
        at: egui::Pos2,
        group: String,
        sides: String,
        error: Option<String>,
    },
    /// Nothing to do with this selection, and why.
    Note {
        at: egui::Pos2,
        why: String,
    },
}

impl Menu {
    fn open(sk: &SketchEdit, at: egui::Pos2) -> Self {
        // On a pattern's badge: that pattern, as it was given.
        if let Some(Pick::Pattern(n)) = &sk.hover {
            return match crate::pattern::PatternForm::edit(sk, n) {
                Ok(form) => Menu::Pattern { at, form, error: None },
                Err(why) => Menu::Note { at, why },
            };
        }
        if let Some(form) = crate::pattern::CopiesForm::new(sk) {
            return Menu::Copies { at, form };
        }
        match crate::pattern::base_of(sk) {
            Ok(base) => Menu::Pattern { at, form: crate::pattern::PatternForm::new(sk, base), error: None },
            Err(why) => Menu::Note { at, why },
        }
    }

    /// Back to the sketch as it was before the menu's preview.
    fn cancel(&self, sk: &mut SketchEdit) {
        match self {
            Menu::Pattern { form, .. } => form.cancel(sk),
            Menu::Copies { form, .. } => form.preview(sk, &serde_json::Map::new()),
            Menu::Polygon { .. } | Menu::Note { .. } => {}
        }
    }
}

/// A running average of frame times, steady enough to read.
fn smooth(average: f64, sample: f64) -> f64 {
    if average == 0.0 { sample } else { average * 0.9 + sample * 0.1 }
}

/// An element's outline fitted into `rect`, the sketch's Y up.
fn paint_outline(painter: &egui::Painter, rect: egui::Rect, outline: &[Vec<[f64; 2]>], color: egui::Color32) {
    let points = || outline.iter().flatten();
    let (Some(x0), Some(x1)) = (points().map(|q| q[0]).min_by(f64::total_cmp), points().map(|q| q[0]).max_by(f64::total_cmp)) else { return };
    let (Some(y0), Some(y1)) = (points().map(|q| q[1]).min_by(f64::total_cmp), points().map(|q| q[1]).max_by(f64::total_cmp)) else { return };
    let span = (x1 - x0).max(y1 - y0);
    if span <= 0.0 {
        return;
    }
    let k = f64::from(rect.width().min(rect.height())) / span;
    let c = rect.center();
    let at = |q: &[f64; 2]| egui::pos2(c.x + ((q[0] - 0.5 * (x0 + x1)) * k) as f32, c.y - ((q[1] - 0.5 * (y0 + y1)) * k) as f32);
    for line in outline {
        painter.add(egui::Shape::line(line.iter().map(at).collect(), egui::Stroke::new(1.2, color)));
    }
}

/// `dialog` opened in the folder of the model's file, if it has one: what is made from a part
/// goes beside it.
/// Whether `path`, chosen from `list` (named `what` in the message), is still `there`: one that
/// is not leaves the list, saying so.
fn still_there(i18n: &crate::i18n::I18n, list: &mut Vec<PathBuf>, path: &std::path::Path, there: bool, what: &str) -> bool {
    if !there {
        list.retain(|p| p != path);
        let said =
            i18n.f("gone", "{ $path } is no longer there: it leaves the list “{ $what }”.", &[("path", &path.display().to_string()), ("what", what)]);
        rfd::MessageDialog::new().set_title("Datum").set_description(said).show();
    }
    there
}

/// The folder for files of `kind` in `project`, or without one beside the program, made if it
/// is not there yet (D141).
fn kept_in(project: Option<&std::path::Path>, kind: &str) -> Option<PathBuf> {
    let root = project.map(std::path::Path::to_path_buf).or_else(|| datum_model::workspace::root(None));
    made(root.ok_or_else(|| "no folder to work in".to_string()).and_then(|r| datum_model::workspace::folder_in(&r, kind)))
}

/// `folder`, made if it is not there yet; why not, to the log.
fn made(folder: Result<PathBuf, String>) -> Option<PathBuf> {
    match folder.and_then(|f| std::fs::create_dir_all(&f).map(|()| f).map_err(|e| e.to_string())) {
        Ok(f) => Some(f),
        Err(why) => {
            crate::log::write(&why);
            None
        }
    }
}

/// How parameters are used, on hover over their heading and Add.
const FORMULAS: &str = "A parameter is a number or a formula of other parameters: w / 2 - gap, sqrt(a*a + b*b), max(t, 2). \
                        Operators + - * / and parentheses, pi, sqrt abs min max sin cos tan (degrees). A sketch dimension \
                        or a feature's number (a depth, an angle) takes a parameter's name or a formula too: type it in the field";

/// The offsets of `inspect`'s work planes as their rows show them, by feature.
fn offsets(inspect: &Json) -> BTreeMap<String, String> {
    inspect["features"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["op"] == "plane")
        .filter_map(|f| Some((f["name"].as_str()?.to_string(), definition(&f["offset"]))))
        .collect()
}

/// How a parameter's definition shows in its field: a number (whole ones without `.0`), an
/// expression as is.
pub(crate) fn definition(v: &Json) -> String {
    match (v.as_str(), v.as_f64()) {
        (Some(e), _) => e.to_string(),
        (None, Some(x)) if x.fract() == 0.0 && x.abs() < 1e15 => format!("{}", x as i64),
        _ => v.to_string(),
    }
}

/// The sketch tools, as the side panel lists them.
const TOOLS: [Act; 11] = [
    Act::Select,
    Act::Line,
    Act::Arc,
    Act::Circle,
    Act::Point,
    Act::Project,
    Act::TrimExtend,
    Act::Fillet,
    Act::Mirror,
    Act::Polygon,
    Act::Dimension,
];

/// The sketch's modes, as the menu lists them (D167).
const MODES: [Act; 5] = [Act::Infer, Act::Presets, Act::Badges, Act::Names, Act::Dimensions];

/// The sketch's mode action `act` turns on and off (D167).
fn mode(m: &mut crate::sketch::Modes, act: Act) -> &mut bool {
    match act {
        Act::Infer => &mut m.infer,
        Act::Badges => &mut m.badges,
        Act::Names => &mut m.names,
        Act::Presets => &mut m.presets,
        _ => &mut m.dimensions,
    }
}

/// The sketch tool action `act` takes up.
fn tool(act: Act) -> Tool {
    match act {
        Act::Line => Tool::Line,
        Act::Arc => Tool::Arc,
        Act::Circle => Tool::Circle,
        Act::Point => Tool::Point,
        Act::Project => Tool::Project,
        Act::TrimExtend => Tool::Trim,
        Act::Fillet => Tool::Fillet,
        Act::Mirror => Tool::Mirror,
        Act::Offset => Tool::Offset,
        Act::Polygon => Tool::Polygon,
        Act::Dimension => Tool::Dimension,
        _ => Tool::Select,
    }
}

/// The field and preset menu shared by library occurrences.
struct PlacementParameters<'a> {
    element: &'a Json,
    names: &'a [String],
    preset: &'a mut Option<String>,
    answers: &'a mut serde_json::Map<String, Json>,
}

impl PlacementParameters<'_> {
    fn show(&mut self, ui: &mut egui::Ui, id: egui::Id, index: usize, text: &mut String, i18n: &crate::i18n::I18n) -> Option<usize> {
        let (next, back) =
            ui.input_mut(|i| (i.consume_key(egui::Modifiers::NONE, egui::Key::Tab), i.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab)));
        let count = self.names.len();
        let name = &self.names[index];
        let mut changed_preset = false;
        ui.horizontal(|ui| {
            ui.label(format!("{name} ({}/{count})", index + 1));
            let fresh = !ui.memory(|m| m.has_focus(id));
            let mut out = egui::TextEdit::singleline(text).id(id).desired_width(110.0).show(ui);
            if out.response.changed() {
                match text.trim() {
                    "" => self.answers.remove(name),
                    value => self.answers.insert(name.clone(), value_of(value)),
                };
            }
            if fresh {
                out.state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(text.chars().count()))));
                out.state.store(ui.ctx(), id);
            }
            if let Some(presets) = self.element["presets"].as_object().filter(|p| !p.is_empty()) {
                let own = i18n.t("place-own-values", "Element's values");
                let options: Vec<_> = std::iter::once(None).chain(presets.keys().map(Some)).collect();
                let (up, down) = ui.input_mut(|i| {
                    (i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp), i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown))
                });
                let before = options.iter().position(|name| *name == self.preset.as_ref()).unwrap_or_default();
                let selected = (before + options.len() + usize::from(down) - usize::from(up)) % options.len();
                let mut picked = (selected != before).then_some(options[selected]);
                egui::ComboBox::from_id_salt(id.with("preset")).selected_text(self.preset.as_deref().unwrap_or(own)).show_ui(ui, |ui| {
                    for name in options {
                        if ui.selectable_label(self.preset.as_ref() == name, name.map_or(own, String::as_str)).clicked() {
                            picked = Some(name);
                        }
                    }
                });
                if let Some(name) = picked {
                    *self.preset = name.cloned();
                    self.answers.clear();
                    changed_preset = true;
                }
            }
            if !changed_preset {
                out.response.request_focus();
            }
        });
        if next || back { Some((index + if next { 1 } else { count - 1 }) % count) } else { changed_preset.then_some(0) }
    }
}

/// The switch that places a library element mirrored left-right about its insertion point (D258):
/// the mirror tool's label and key, and the hint that only the mirrored copy goes in. Shown in the
/// placing popups, where the element is asked, and by the M key while it is being placed.
fn place_mirror(ui: &mut egui::Ui, keys: &crate::actions::Keys, i18n: &crate::i18n::I18n, mirrored: &mut bool) {
    let label = keys.labelled(ui.ctx(), i18n, Act::Mirror);
    ui.checkbox(mirrored, label.as_str()).on_hover_text(
        i18n.t(
            "place-mirror-hint",
            "Place the element mirrored left-right about its insertion point: only the mirrored copy, the original is not kept",
        ),
    );
}

impl Viewer {
    /// The actions' keys, unless a text field takes them. A button focused (by Tab) does not:
    /// the keys would stop working until a click elsewhere.
    fn shortcuts(&mut self, ui: &egui::Ui) {
        if self.stamp_keys(ui) || ui.ctx().text_edit_focused() {
            return;
        }
        // Placing a library element: the mirror tool's key flips the element instead of taking
        // the tool up (D258). In its parameter field the key is text, as it should be; the
        // checkbox there flips the element.
        let placing = self.docs[self.active].sketch.as_ref().is_some_and(|sk| sk.draft.tool == Tool::Template);
        if placing
            && let Some(key) = self.keys.get(Act::Mirror).copied()
            && ui.input_mut(|i| crate::actions::pressed(i, &key))
            && let Some(sk) = &mut self.docs[self.active].sketch
        {
            sk.draft.mirror = !sk.draft.mirror;
            return;
        }
        for a in &ACTIONS {
            if let Some(key) = self.keys.get(a.act).copied()
                && self.available(a)
                && ui.input_mut(|i| crate::actions::pressed(i, &key))
            {
                let d = &self.docs[self.active];
                let sheet_pick = a.act == Act::Extrude
                    && d.sketch.is_none()
                    && d.model.as_ref().is_some_and(|m| {
                        m.inspect["features"].as_array().into_iter().flatten().any(|f| {
                            matches!(f["op"].as_str(), Some("plate" | "sheet" | "rolled" | "loft"))
                                && f["name"].as_str().is_some_and(|name| m.begun.iter().any(|b| b == name))
                        })
                    });
                if sheet_pick && d.flange_edges.is_empty() && self.selected_flange_path().is_none() {
                    self.leave();
                    self.pick(Purpose::Flange);
                } else {
                    self.run(ui, a.act);
                }
            }
        }
    }

    /// Whether `a` can run now: where the window is, and what it needs.
    fn available(&self, a: &Action) -> bool {
        use crate::actions::Context;
        if self.docs[self.active].forming_owner.is_some() && matches!(a.act, Act::Extrude | Act::Revolve | Act::WorkPlane) {
            return false;
        }
        let here = match a.context {
            Context::Anywhere => true,
            Context::Model => self.docs[self.active].sketch.is_none(),
            Context::Sketch => self.docs[self.active].sketch.is_some(),
        };
        here && match a.act {
            Act::Save
            | Act::SaveAs
            | Act::NewSketch
            | Act::ExportStep
            | Act::Home
            | Act::LookAt
            | Act::WorkPlane
            | Act::WorkAxis
            | Act::ParameterTable
            | Act::MaterialTable
            | Act::RuleTable
            | Act::ToolTable
            | Act::Rib
            | Act::Loft => self.docs[self.active].model.is_some(),
            Act::EdgeFinish => {
                self.docs[self.active].edge_finish.is_some()
                    || self.docs[self.active].model.as_ref().is_some_and(|m| m.scene.bodies.iter().any(|b| !b.finish_edges.is_empty()))
            }
            Act::CloseProject => self.project.is_some(),
            Act::Extrude | Act::Revolve => self.docs[self.active].model.as_ref().is_some_and(|m| {
                (a.act == Act::Extrude && (!m.ends.is_empty() || !m.contours.is_empty()))
                    || m.inspect["features"].as_array().into_iter().flatten().any(|f| f["op"] == "sketch")
            }),
            // Something to lay flat, or the pane open to close.
            Act::Trim => self.docs[self.active].model.as_ref().is_some_and(|m| {
                m.inspect["features"].as_array().into_iter().flatten().any(|f| f["op"] == "plane")
                    && m.begun
                        .iter()
                        .any(|b| m.inspect["features"].as_array().into_iter().flatten().any(|f| f["name"] == b.as_str() && f["op"] == "rolled"))
            }),
            Act::MirrorPart => {
                let d = &self.docs[self.active];
                d.model.as_ref().is_some_and(|m| match d.selection_mode {
                    SelectionMode::Bodies => m.begun.iter().any(|b| !is_turned_copy(&m.inspect, b)),
                    SelectionMode::Elements => m.inspect["features"].as_array().into_iter().flatten().any(is_mirror_source),
                    SelectionMode::Edges | SelectionMode::Auxiliary => false,
                })
            }
            Act::Branch => self.docs[self.active].model.as_ref().is_some_and(|m| (0..m.bodies.len()).filter(|&k| rolled_part(m, k)).count() >= 2),
            Act::FlatPane => {
                self.docs[self.active].model.as_ref().is_some_and(|m| !m.flats.is_empty())
                    || crate::dock::is_open(&self.dock, crate::dock::Pane::Flat)
            }
            Act::Rename => self.docs[self.active].tree.selected.is_some() && self.docs[self.active].tree.additional.is_empty(),
            Act::CreateStamp => {
                let d = &self.docs[self.active];
                let tree = &d.tree;
                self.keeping.is_none()
                    && !d.busy
                    && matches!((tree.selected.as_ref(), tree.additional.as_slice()), (Some(section), [boundary])
                        if d.model.as_ref().is_some_and(|m| [section, boundary].iter().all(|name|
                            m.inspect["features"].as_array().into_iter().flatten().any(|f| f["name"] == name.as_str() && f["op"] == "sketch"))))
            }
            Act::Metadata => self.can_open_metadata(),
            // A command of the whole window; for now it measures in a sketch only (D177).
            Act::Measure => self.docs[self.active].sketch.is_some(),
            Act::Rectangle => !self.library.is_empty(),
            Act::Group => self.docs[self.active]
                .sketch
                .as_ref()
                .map_or_else(|| self.feature_group_params(false).is_some(), |sk| !sk.selected.is_empty() && sk.selected_group().is_none()),
            Act::Mirror => self.docs[self.active].sketch.as_ref().is_some_and(|sk| !sk.selected.is_empty()),
            Act::Polygon => self.docs[self.active].sketch.as_ref().is_some_and(|sk| crate::polygon::curve(sk).is_some()),
            Act::Tangent => self.docs[self.active].sketch.as_ref().is_some_and(|sk| sk.draft.chain.as_ref().is_some_and(|c| c.last.is_some())),
            _ => true,
        }
    }

    /// Whether `act` is on, for those that are turned on and off or chosen.
    fn checked(&self, act: Act) -> bool {
        let draft = self.docs[self.active].sketch.as_ref().map(|sk| &sk.draft);
        match act {
            Act::SmoothEdges => self.smooth,
            Act::Touchpad => self.touchpad,
            Act::Perspective => self.docs[self.active].camera.perspective,
            Act::NewSketch => self.docs[self.active].picking == Some(Purpose::Sketch),
            Act::WorkPlane => self.docs[self.active].picking == Some(Purpose::Plane),
            Act::WorkAxis => self.docs[self.active].picking == Some(Purpose::Axis),
            Act::Extrude => self.docs[self.active].extrusion.is_some(),
            Act::Revolve => self.docs[self.active].revolve.is_some(),
            Act::LookAt => self.docs[self.active].picking == Some(Purpose::Look),
            Act::Flange => self.docs[self.active].picking == Some(Purpose::Flange),
            Act::Trim => self.docs[self.active].picking == Some(Purpose::Trim) || self.docs[self.active].trim.is_some(),
            Act::MirrorPart => self.docs[self.active].picking == Some(Purpose::Mirror) || self.docs[self.active].mirror.is_some(),
            Act::Pattern => self.docs[self.active].cut_pattern.is_some(),
            Act::Branch => self.docs[self.active].picking == Some(Purpose::Branch),
            Act::Tangent => draft.is_some_and(|d| d.tangent),
            Act::Construction => draft.is_some_and(|d| d.construction),
            Act::Measure => draft.is_some_and(|d| d.tool == Tool::Measure),
            Act::Infer | Act::Presets | Act::Badges | Act::Names | Act::Dimensions => {
                let mut m = self.docs[self.active].sketch.as_ref().map_or(self.modes, |sk| sk.modes);
                *mode(&mut m, act)
            }
            Act::SideBar => self.side_bar.visible,
            Act::SideBarRight => self.side_bar.right,
            Act::FlatPane => crate::dock::is_open(&self.dock, crate::dock::Pane::Flat),
            Act::LibraryPane => crate::dock::is_open(&self.dock, crate::dock::Pane::Library),
            Act::ParameterTable => self.docs[self.active].table.as_ref().is_some_and(|t| t.0 == crate::table::Source::Parameters),
            Act::Rib => self.docs[self.active].rib.is_some(),
            Act::Loft => self.docs[self.active].loft.is_some(),
            Act::EdgeFinish => self.docs[self.active].edge_finish.is_some(),
            Act::ToolTable => self.docs[self.active].table.as_ref().is_some_and(|t| t.0 == crate::table::Source::Tools),
            Act::Settings => self.settings_editor.is_some(),
            Act::MaterialTable => self.docs[self.active].table.as_ref().is_some_and(|t| t.0 == crate::table::Source::Materials),
            Act::RuleTable => self.docs[self.active].table.as_ref().is_some_and(|t| t.0 == crate::table::Source::Rules),
            _ if TOOLS.contains(&act) => draft.is_some_and(|d| d.tool == tool(act)),
            _ => false,
        }
    }

    fn run(&mut self, ui: &egui::Ui, act: Act) {
        match act {
            Act::New => self.new_model(ui.ctx()),
            Act::Open => self.open_by_dialog(ui.ctx()),
            Act::Save => {
                self.save(false);
            }
            Act::SaveAs => {
                self.save(true);
            }
            Act::Close => self.close_tab(self.active),
            Act::NextTab => self.cycle_tab(1),
            Act::PreviousTab => self.cycle_tab(-1),
            Act::ExportStep => self.export_step(),
            Act::Exit => ui.send_viewport_cmd(egui::ViewportCommand::Close),
            Act::NewProject => self.project_by_dialog(true),
            Act::OpenProject => self.project_by_dialog(false),
            Act::CloseProject => self.set_project(None),
            Act::Undo => self.send(Request::Command("undo", json!({}))),
            Act::Redo => self.send(Request::Command("redo", json!({}))),
            Act::SmoothEdges => self.smooth = !self.smooth,
            Act::Touchpad => self.touchpad = !self.touchpad,
            Act::Perspective => self.docs[self.active].camera.perspective = !self.docs[self.active].camera.perspective,
            Act::Home => self.home(ui),
            Act::ParameterTable => self.toggle_table(crate::table::Source::Parameters),
            Act::ToolTable => self.toggle_table(crate::table::Source::Tools),
            Act::FilletPresets => {
                self.fillet_presets_editor = Some(crate::presets::Editor::of(&self.fillet_presets, &self.chamfer_presets));
            }
            Act::Settings => {
                self.settings_editor = if self.settings_editor.is_some() { None } else { Some(Default::default()) };
            }
            Act::MaterialTable => self.toggle_table(crate::table::Source::Materials),
            Act::RuleTable => self.toggle_table(crate::table::Source::Rules),
            Act::Rename => self.start_rename(),
            Act::CreateStamp => {
                let tree = &self.docs[self.active].tree;
                if let (Some(section), [boundary]) = (&tree.selected, tree.additional.as_slice()) {
                    self.send(Request::Command("create_stamp", json!({"section": section, "boundary": boundary})));
                }
            }
            Act::NewSketch => {
                self.leave();
                self.start_sketch();
            }
            Act::LookAt => self.pick(Purpose::Look),
            Act::Extrude => {
                let at = ui.input(|i| i.pointer.latest_pos()).unwrap_or_else(|| ui.max_rect().center());
                self.extrude(at);
            }
            Act::Revolve => {
                let at = ui.input(|i| i.pointer.latest_pos()).unwrap_or_else(|| ui.max_rect().center());
                self.revolve(at);
            }
            Act::WorkPlane => {
                // One line selected in the open sketch: the plane goes through it, nothing to pick.
                let line = self.selected_line();
                self.leave();
                match line {
                    Some(l) => {
                        self.docs[self.active].picking = None;
                        self.docs[self.active].plane_draft = Some(l.plane_draft());
                    }
                    None => self.pick(Purpose::Plane),
                }
            }
            Act::WorkAxis => self.pick(Purpose::Axis),
            Act::Flange => {
                self.leave();
                self.pick(Purpose::Flange);
            }
            Act::Loft => {
                self.leave();
                let at = ui.input(|i| i.pointer.latest_pos()).unwrap_or_else(|| ui.max_rect().center());
                self.open_loft(at);
            }
            Act::Rib => {
                self.leave();
                let at = ui.input(|i| i.pointer.latest_pos()).unwrap_or_else(|| ui.max_rect().center());
                self.open_rib(at);
            }
            Act::EdgeFinish => self.open_edge_finish(),
            Act::Trim => {
                self.leave();
                if self.trim_body().is_some() {
                    self.pick(Purpose::Trim);
                } else {
                    let at = ui.input(|i| i.pointer.latest_pos()).unwrap_or_else(|| ui.max_rect().center());
                    self.docs[self.active].contour_hint = Some((at, std::time::Instant::now(), Act::Trim));
                }
            }
            Act::MirrorPart => {
                let cancel = self.docs[self.active].picking == Some(Purpose::Mirror);
                self.leave();
                if cancel {
                    return;
                }
                match self.mirror_target() {
                    Some((target, true)) => {
                        let label = self.i18n.t("mirror-auto-plane", "Midplane between the edges").to_string();
                        self.open_mirror(target, json!({"auto": true}), label);
                    }
                    Some((target, false)) => {
                        self.pick(Purpose::Mirror);
                        self.docs[self.active].mirror_target = Some(target);
                    }
                    None => {
                        let at = ui.input(|i| i.pointer.latest_pos()).unwrap_or_else(|| ui.max_rect().center());
                        self.docs[self.active].contour_hint = Some((at, std::time::Instant::now(), Act::MirrorPart));
                    }
                }
            }
            Act::Branch => {
                self.leave();
                self.pick(Purpose::Branch);
                self.docs[self.active].branch_main = None;
            }
            Act::Rectangle => {
                if let (Some(sk), Some(t)) = (&mut self.docs[self.active].sketch, self.library.first()) {
                    sk.draft.choose(t.entry.element.clone());
                    sk.field = None;
                }
            }
            Act::Tangent => {
                if let Some(sk) = &mut self.docs[self.active].sketch {
                    sk.draft.tangent = !sk.draft.tangent;
                }
            }
            Act::Select
            | Act::Line
            | Act::Arc
            | Act::Circle
            | Act::Point
            | Act::Project
            | Act::TrimExtend
            | Act::Fillet
            | Act::Offset
            | Act::Dimension => {
                if let Some(sk) = &mut self.docs[self.active].sketch {
                    sk.draft.take_up(tool(act));
                }
            }
            // F3 again ends measuring, as Esc does (D177).
            Act::Measure => {
                if let Some(sk) = &mut self.docs[self.active].sketch {
                    sk.draft.press(Tool::Measure);
                }
            }
            Act::Infer | Act::Presets | Act::Badges | Act::Names | Act::Dimensions => {
                if let Some(sk) = &mut self.docs[self.active].sketch {
                    let on = mode(&mut sk.modes, act);
                    *on = !*on;
                }
            }
            Act::Mirror => {
                if let Some(sk) = &mut self.docs[self.active].sketch {
                    sk.start_mirror();
                }
            }
            Act::Polygon => {
                if let Some(sk) = &mut self.docs[self.active].sketch {
                    sk.draft.press(Tool::Polygon);
                }
            }
            Act::Group => {
                if let Some(sketch) = &mut self.docs[self.active].sketch {
                    if let Some(p) = sketch.group_selection() {
                        self.send(Request::Command("edit_sketch", p));
                    }
                } else if let Some(p) = self.feature_group_params(false) {
                    self.send(Request::Command("feature_group", p));
                }
            }
            Act::ProjectSection => {
                if let Some(sk) = &mut self.docs[self.active].sketch {
                    match sk.project_sections() {
                        Ok(Some(p)) => self.send(Request::Command("edit_sketch", p)),
                        Ok(None) => sk.notice = Some(self.i18n.t("no-section", "The sketch plane crosses no body before the sketch").to_string()),
                        Err(e) => sk.notice = Some(e),
                    }
                }
            }
            // The curves selected change kind; with none, the next ones drawn do.
            Act::Construction => {
                if let Some(sk) = &mut self.docs[self.active].sketch {
                    match sk.toggle_construction() {
                        Some(p) => self.send(Request::Command("edit_sketch", p)),
                        None => sk.draft.construction = !sk.draft.construction,
                    }
                }
            }
            // Properties of the selected lines and arcs, or of the sketch's marked curves (D276).
            Act::Metadata => self.open_metadata(ui.ctx().pointer_latest_pos().unwrap_or_else(|| ui.ctx().content_rect().center())),
            // The menu a held right click opens, at once, by the cursor.
            Act::Pattern => {
                let at = ui.input(|i| i.pointer.latest_pos()).unwrap_or_else(|| ui.ctx().content_rect().center());
                let d = &mut self.docs[self.active];
                if let Some(sk) = &mut d.sketch {
                    if let Some(m) = d.menu.take() {
                        m.cancel(sk);
                    }
                    d.menu = Some(Menu::open(sk, at));
                } else if d.cut_pattern.is_some() {
                    self.close_cut_pattern();
                } else {
                    self.open_cut_pattern(at);
                }
            }
            Act::SideBar => self.side_bar.visible = !self.side_bar.visible,
            Act::SideBarRight => self.side_bar.right = !self.side_bar.right,
            Act::FlatPane | Act::LibraryPane => {
                let pane = if act == Act::FlatPane { crate::dock::Pane::Flat } else { crate::dock::Pane::Library };
                if crate::dock::is_open(&self.dock, pane) {
                    crate::dock::close(&mut self.dock, pane);
                } else {
                    crate::dock::open(&mut self.dock, pane);
                }
            }
            Act::ResetLayout => {
                self.dock = crate::dock::default_layout();
                self.side_bar = crate::sidebar::SideBar::default();
                // What egui keeps apart from ours: the side bar's width, floating panes' places.
                // The window as a first run has it: 1280 × 800 restored, then maximized.
                ui.ctx().memory_mut(|m| {
                    m.data.remove_by_type::<egui::containers::panel::PanelState>();
                    m.reset_areas();
                });
                ui.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
                ui.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(1280.0, 800.0)));
                ui.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
            }
        }
    }

    /// `act` as a button: in the menu with its key beside it, on the toolbar with it in the hint.
    fn item(&mut self, ui: &mut egui::Ui, act: Act, menu: bool) {
        let a = act.action();
        let mut button = egui::Button::new(self.i18n.label(act)).selected(self.checked(act));
        if menu && let Some(k) = self.keys.get(act) {
            button = button.shortcut_text(ui.ctx().format_shortcut(k));
        }
        let r = ui.add_enabled(self.available(a), button);
        self.spots.insert(a.name, r.rect);
        if r.on_hover_text(self.keys.hint(ui.ctx(), &self.i18n, act)).clicked() {
            self.run(ui, act);
        }
    }

    /// The language chosen is `code`, if it is one the window has; at once, no restart.
    fn set_language(&mut self, code: &str) {
        if crate::i18n::known(code) {
            self.language = code.to_string();
            self.language_chosen = true;
            self.i18n = crate::i18n::I18n::chosen(Some(code));
            self.reload_lessons();
        }
    }

    /// The theme chosen is `pref`; at once.
    fn set_theme(&mut self, ctx: &egui::Context, pref: egui::ThemePreference) {
        self.theme = pref;
        self.theme_chosen = true;
        ctx.set_theme(pref);
    }

    /// The menu (D131): every action, grouped as in other programs.
    fn menu(&mut self, ui: &mut egui::Ui) {
        let r = ui.menu_button(self.i18n.t("menu-file", "File").to_string(), |ui| {
            self.item(ui, Act::New, true);
            self.item(ui, Act::Open, true);
            ui.add_enabled_ui(!self.recent.is_empty(), |ui| {
                ui.menu_button(self.i18n.t("menu-open-recent", "Open recent").to_string(), |ui| {
                    if let Some(p) = recent_menu(ui, &self.recent, std::path::Path::exists) {
                        self.open_recent(ui.ctx(), p);
                    }
                });
            });
            ui.separator();
            self.item(ui, Act::NewProject, true);
            self.item(ui, Act::OpenProject, true);
            ui.add_enabled_ui(!self.recent_projects.is_empty(), |ui| {
                ui.menu_button(self.i18n.t("menu-recent-projects", "Recent projects").to_string(), |ui| {
                    if let Some(p) = recent_menu(ui, &self.recent_projects, is_project) {
                        self.open_recent_project(p);
                    }
                });
            });
            self.item(ui, Act::CloseProject, true);
            ui.separator();
            for act in [Act::Save, Act::SaveAs, Act::Close] {
                self.item(ui, act, true);
            }
            ui.separator();
            self.item(ui, Act::ExportStep, true);
            ui.separator();
            self.item(ui, Act::Exit, true);
        });
        self.spots.insert("menu.file", r.response.rect);
        let r = ui.menu_button(self.i18n.t("menu-edit", "Edit").to_string(), |ui| {
            self.item(ui, Act::Undo, true);
            self.item(ui, Act::Redo, true);
            self.item(ui, Act::Rename, true);
            self.item(ui, Act::CreateStamp, true);
        });
        self.spots.insert("menu.edit", r.response.rect);
        let r = ui.menu_button(self.i18n.t("menu-view", "View").to_string(), |ui| {
            self.item(ui, Act::Home, true);
            self.item(ui, Act::LookAt, true);
            self.item(ui, Act::Measure, true);
            self.item(ui, Act::ParameterTable, true);
            self.item(ui, Act::MaterialTable, true);
            self.item(ui, Act::RuleTable, true);
            self.item(ui, Act::ToolTable, true);
            self.item(ui, Act::Settings, true);
            self.item(ui, Act::FilletPresets, true);
            self.item(ui, Act::SmoothEdges, true);
            self.item(ui, Act::Touchpad, true);
            self.item(ui, Act::Perspective, true);
            ui.separator();
            for act in [Act::SideBar, Act::SideBarRight, Act::FlatPane, Act::LibraryPane] {
                self.item(ui, act, true);
            }
            self.item(ui, Act::ResetLayout, true);
            ui.separator();
            self.item(ui, Act::NextTab, true);
            self.item(ui, Act::PreviousTab, true);
            ui.menu_button(self.i18n.t("menu-language", "Language").to_string(), |ui| {
                for (code, name) in crate::i18n::languages() {
                    let name = name.unwrap_or_else(|| self.i18n.t("language-system", "System"));
                    if ui.radio(self.language == code, name).clicked() {
                        self.set_language(code);
                    }
                }
            });
            ui.menu_button(self.i18n.t("menu-theme", "Theme").to_string(), |ui| {
                for (word, pref) in crate::settings::THEMES {
                    let name = match word {
                        "light" => self.i18n.t("theme-light", "Light"),
                        "dark" => self.i18n.t("theme-dark", "Dark"),
                        _ => self.i18n.t("language-system", "System"),
                    };
                    if ui.radio(self.theme == pref, name).clicked() {
                        self.set_theme(ui.ctx(), pref);
                    }
                }
            });
        });
        self.spots.insert("menu.view", r.response.rect);
        let r = ui.menu_button(self.i18n.t("menu-sketch", "Sketch").to_string(), |ui| {
            self.item(ui, Act::NewSketch, true);
            self.item(ui, Act::WorkPlane, true);
            self.item(ui, Act::WorkAxis, true);
            self.item(ui, Act::Extrude, true);
            self.item(ui, Act::Revolve, true);
            self.item(ui, Act::Flange, true);
            self.item(ui, Act::Loft, true);
            self.item(ui, Act::EdgeFinish, true);
            self.item(ui, Act::Trim, true);
            self.item(ui, Act::Rib, true);
            self.item(ui, Act::MirrorPart, true);
            self.item(ui, Act::Branch, true);
            ui.separator();
            for act in TOOLS.into_iter().chain([
                Act::ProjectSection,
                Act::Rectangle,
                Act::Tangent,
                Act::Pattern,
                Act::Group,
                Act::Mirror,
                Act::Construction,
                Act::Metadata,
            ]) {
                self.item(ui, act, true);
            }
            ui.separator();
            for act in MODES {
                self.item(ui, act, true);
            }
        });
        self.spots.insert("menu.sketch", r.response.rect);
        let r = ui.menu_button(self.i18n.t("menu-help", "Help").to_string(), |ui| {
            ui.menu_button(self.i18n.t("menu-lessons", "Lessons").to_string(), |ui| {
                self.lesson_list(ui, true);
                ui.separator();
                if ui.button(self.i18n.t("menu-lesson-editor", "Lesson Editor…")).clicked() {
                    self.lesson_editor.open = true;
                    ui.close();
                }
            });
            ui.hyperlink_to(format!("Datum {}", env!("CARGO_PKG_VERSION")), env!("CARGO_PKG_REPOSITORY"));
            ui.weak(self.i18n.f("help-log", "Problems are logged to { $path }", &[("path", &crate::log::path().display().to_string())]));
            if let Some(p) = &self.settings {
                ui.weak(self.i18n.f("help-settings", "Keys and other settings: { $path }", &[("path", &p.display().to_string())]));
            }
        });
        self.spots.insert("menu.help", r.response.rect);
    }

    /// What in the settings file could not be applied, until dismissed.
    fn settings_said(&mut self, ctx: &egui::Context) {
        if self.settings_problems.is_empty() {
            return;
        }
        let mut open = true;
        // Under the menu, in the middle: the menu stays in reach, the lines do not wrap narrow.
        let window = egui::Window::new("settings.json").open(&mut open).collapsible(false).resizable(false);
        window.anchor(egui::Align2::CENTER_TOP, [0.0, 36.0]).min_width(460.0).show(ctx, |ui| {
            if let Some(p) = &self.settings {
                ui.weak(p.display().to_string());
            }
            for p in &self.settings_problems {
                ui.label(p);
            }
        });
        if !open {
            self.settings_problems.clear();
        }
    }
}

/// A list of recent files or folders by name, the whole path on hover; one no longer `there`
/// shows grey. Returns the one clicked.
fn recent_menu(ui: &mut egui::Ui, list: &[PathBuf], there: impl Fn(&std::path::Path) -> bool) -> Option<PathBuf> {
    let mut chosen = None;
    for p in list {
        let name = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().to_string());
        let text = if there(p) { egui::RichText::new(name) } else { egui::RichText::new(name).weak() };
        if ui.button(text).on_hover_text(p.display().to_string()).clicked() {
            chosen = Some(p.clone());
        }
    }
    chosen
}

/// The sphere the view keeps between its near and far planes: about the scene's anchor, half
/// the diagonal of what is held in view (the origin planes with no body yet).
fn sphere(scene: &Scene) -> (datum_math::Vec3, f64) {
    let (lo, hi) = crate::origin::held(scene.bounds);
    (scene.anchor(), (hi - lo).dot(hi - lo).sqrt() * 0.5)
}

/// The panes' contents (D161).
struct Tabs<'a> {
    v: &'a mut Viewer,
    rs: Option<&'a egui_wgpu::RenderState>,
}

impl egui_dock::TabViewer for Tabs<'_> {
    type Tab = crate::dock::Pane;

    fn id(&mut self, tab: &mut Self::Tab) -> egui::Id {
        egui::Id::new(("datum_pane", *tab))
    }

    fn title(&mut self, tab: &mut Self::Tab) -> egui::WidgetText {
        tab.title(&self.v.i18n).into()
    }

    fn ui(&mut self, ui: &mut egui::Ui, tab: &mut Self::Tab) {
        use crate::dock::Pane;
        match tab {
            Pane::Model => {
                let [r, g, b] = BACKGROUND.map(|c| (c * 255.0).round() as u8);
                ui.painter().rect_filled(ui.max_rect(), 0.0, egui::Color32::from_rgb(r, g, b));
                self.v.viewport(ui, self.rs);
            }
            Pane::Flat => self.v.flat_pane(ui),
            Pane::Library if self.v.docs[self.v.active].sketch.is_some() => {
                egui::ScrollArea::vertical().show(ui, |ui| self.v.palette(ui));
            }
            Pane::Library => self.v.part_library(ui),
        }
    }

    fn is_closeable(&self, tab: &Self::Tab) -> bool {
        *tab != crate::dock::Pane::Model
    }

    fn scroll_bars(&self, tab: &Self::Tab) -> [bool; 2] {
        use crate::dock::Pane;
        match tab {
            Pane::Model | Pane::Flat | Pane::Library => [false, false],
        }
    }
}

impl Viewer {
    /// A new sketch on the blank of body feature `body`, seen from its back or front: the K-factor
    /// the model reports for it (the sheet rule's overrides it there), its outline and bend lines
    /// projected.
    fn sketch_on_blank(&mut self, body: &str, back: bool) {
        // The K the blank shown is laid at: saved, from its rule or as its features were made.
        let flat = self.docs[self.active].model.as_ref().and_then(|m| m.flats.iter().find(|(n, _)| n == body));
        let Some((_, Ok(flat))) = flat else { return };
        let k = flat.k_factor;
        self.new_sketch(json!({
            "inputs": [body],
            "flat": if back { "back" } else { "front" },
            "k_factor": k,
            "project": {"blank": {"blank": "outline"}, "bends": {"blank": "bends"}},
        }));
    }

    /// The sketch on the blank, edited in the pane's place of the picture: the paper, the blank
    /// faint under it, then the sketch as the 3D view has it.
    fn blank_sketch(&mut self, ui: &mut egui::Ui) {
        let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
        self.docs[self.active].sketch_rect = rect;
        let d = &mut self.docs[self.active];
        let Some(sk) = &d.sketch else { return };
        let blank = d.model.as_ref().and_then(|m| {
            m.sketch_flat.clone().or_else(|| {
                let input = sk.json["inputs"][0].as_str()?;
                m.flats.iter().find(|(n, _)| n == input).and_then(|(_, f)| f.as_ref().ok().cloned())
            })
        });
        let offset = r.hover_pos().or(r.interact_pointer_pos()).map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
        if let (Some(sk), Some(flat)) = (&mut d.sketch, &blank)
            && (!d.blank_fitted || (r.double_clicked() && sk.hover.is_none()))
        {
            sk.fit_blank([flat.size.x, flat.size.y], f64::from(rect.width() / rect.height().max(1.0)));
            d.blank_fitted = true;
        }
        let painter = ui.painter_at(rect);
        match (&blank, &d.sketch) {
            (Some(flat), Some(sk)) => crate::flat::paint_under(&painter, rect, flat, &sk.camera),
            _ => {
                painter.rect_filled(rect, 0.0, ui.visuals().extreme_bg_color);
            }
        }
        self.sketch_input(ui, rect, &r, offset);
        self.sketch_menu(ui.ctx());
        self.paint_sketch(&painter, rect);
    }

    /// The flat pattern pane (D161, D164): the blank of a body of what the level worked in makes
    /// (of the several, the one chosen here or by a click on the body in 3D), its side, its bend
    /// lines as guides.
    fn flat_pane(&mut self, ui: &mut egui::Ui) {
        let (mut set_back, mut export, mut sketch) = (None, false, false);
        let (chosen, back) = {
            let d = &mut self.docs[self.active];
            let Some(m) = &d.model else {
                ui.weak(self.i18n.t("no-model", "No model open."));
                return;
            };
            if m.flats.is_empty() {
                ui.weak(
                    self.i18n.t("flat-none", "No flat pattern here: work in a part that makes a sheet or a plate (a body's blank comes by itself)."),
                );
                return;
            }
            let chosen = d.flat.chosen.clone().filter(|c| m.flats.iter().any(|(n, _)| n == c)).unwrap_or_else(|| m.flats[0].0.clone());
            let by_hand = m.inspect["features"].as_array().into_iter().flatten().any(|f| f["name"] == chosen.as_str() && f["op"] == "unfold");
            let back = m.inspect["flats"][&chosen]["back"].as_bool().unwrap_or(false);
            let flat = m.flats.iter().find(|(n, _)| *n == chosen).and_then(|(_, flat)| flat.as_ref().ok());
            let sketching = d.sketch.is_some();
            ui.horizontal(|ui| {
                if m.flats.len() > 1 {
                    egui::ComboBox::from_id_salt("datum_flat_chosen").selected_text(chosen.as_str()).show_ui(ui, |ui| {
                        for (n, _) in &m.flats {
                            if ui.selectable_label(*n == chosen, n.as_str()).clicked() {
                                d.flat.chosen = Some(n.clone());
                            }
                        }
                    });
                } else {
                    ui.label(chosen.as_str());
                }
                // A body's two sides; an unfold feature names its face itself.
                if !by_hand {
                    let mut on = back;
                    let side = ui.checkbox(&mut on, self.i18n.t("flat-back", "Back side"));
                    if side.on_hover_text(self.i18n.t("flat-back-hint", "Seen from the other side of the sheet: the mirror image")).changed() {
                        set_back = Some(on);
                    }
                }
                if let Some(flat) = flat {
                    let hint = if flat.bend_curves.is_empty() {
                        self.i18n.t("flat-dxf-hint", "The blank for the turret press: DXF R2000, lines, arcs and circles, no bend lines")
                    } else {
                        self.i18n.t("flat-dxf-bend-layer", "DXF R2000: cutting outline on layer 0, bend guides on layer BEND")
                    };
                    export = ui.button("DXF…").on_hover_text(hint).clicked();
                }
                if flat.is_some() && !by_hand {
                    let hint = self.i18n.t(
                        "flat-sketch-hint",
                        "A sketch on the blank: its outline and bend lines to dimension from; E cuts a closed profile through the sheet",
                    );
                    sketch = ui.add_enabled(!sketching, egui::Button::new(self.i18n.t("flat-sketch", "Sketch"))).on_hover_text(hint).clicked();
                }
            });
            (chosen, back)
        };
        if sketch {
            self.sketch_on_blank(&chosen, back);
        }
        if export
            && let Some(approximate) = self.dxf_approved(&chosen)
            && let Some(p) = self.exported("dxf", &chosen).save_file()
        {
            self.send(Request::Command("export_dxf", json!({"name": chosen, "path": p.display().to_string(), "approximate": approximate})));
        }
        if self.docs[self.active].sketch.as_ref().is_some_and(SketchEdit::on_blank) {
            self.blank_sketch(ui);
            return;
        }
        let d = &mut self.docs[self.active];
        let Some(m) = &d.model else { return };
        match m.flats.iter().find(|(n, _)| *n == chosen).map(|(_, v)| v) {
            Some(Ok(f)) => {
                if !f.overlaps.is_empty() {
                    let places = f.overlaps.len().to_string();
                    let text = self.i18n.f(
                        "flat-overlap",
                        "The blank lies on itself in { $places } place(s), marked in red: metal on metal, it can't be cut in one piece until those corners are cut (a corner joint or a relief).",
                        &[("places", &places)],
                    );
                    ui.colored_label(ui.visuals().warn_fg_color, text);
                }
                d.flat.show(ui, f);
            }
            Some(Err(e)) => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    self.i18n.f("flat-error", "No blank for { $name }: { $why }", &[("name", &chosen), ("why", e)]),
                );
            }
            None => {}
        }
        if let Some(on) = set_back {
            self.send(Request::Command("set_flat", json!({"feature": chosen, "back": on})));
        }
    }
}

impl eframe::App for Viewer {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.window(ui, Some(frame));
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if self.lesson_test.is_some() {
            self.test_hand_input(ctx, raw);
        } else if self.lesson_pick_place {
            self.pick_place_input(ctx, raw);
        } else {
            self.hand_input(ctx, raw);
            self.record_input(ctx, raw);
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.set_string(MAXIMIZED, self.maximized.to_string());
        self.native_windows.save(storage);
        storage.set_string(LAYOUT, crate::dock::to_text(&self.dock));
        storage.set_string(SIDE_BAR, self.side_bar.to_text());
        storage.set_string(TOUCHPAD, self.touchpad.to_string());
        storage.set_string(PERSPECTIVE, self.docs[self.active].camera.perspective.to_string());
        if self.language_chosen {
            storage.set_string(LANGUAGE, self.language.clone());
        }
        if self.theme_chosen
            && let Some((word, _)) = crate::settings::THEMES.iter().find(|(_, pref)| *pref == self.theme)
        {
            storage.set_string(THEME, word.to_string());
        }
        storage.set_string(RECENT, json!(self.recent).to_string());
        storage.set_string(RECENT_PROJECTS, json!(self.recent_projects).to_string());
        storage.set_string(PROJECT, json!(self.project).to_string());
    }
}

impl Viewer {
    /// One frame of the whole window; no render state: all but the 3D picture.
    fn window(&mut self, ui: &mut egui::Ui, frame: Option<&eframe::Frame>) {
        let start = std::time::Instant::now();
        if self.shown < 2 {
            self.shown += 1;
            if self.shown == 2 && self.maximized {
                ui.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
            }
            ui.ctx().request_repaint();
        }
        if self.shown == 2 {
            self.maximized = ui.input(|i| i.viewport().maximized.unwrap_or(self.maximized));
        }
        self.receive();
        self.spots.clear();
        // eframe delivers Close as a new close request, which must pass once exit is confirmed.
        let ready_to_quit =
            self.quitting == Some(false) || (self.quitting == Some(true) && (0..self.docs.len()).all(|i| !self.docs[i].busy && !self.dirty(i)));
        if ui.input(|i| i.viewport().close_requested()) {
            let changed = (0..self.docs.len()).any(|i| self.dirty(i));
            if !ready_to_quit && (changed || self.quitting_dialog || self.quitting.is_some()) {
                ui.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                if changed && self.quitting.is_none() {
                    self.quitting_dialog = true;
                }
            }
        } else if ready_to_quit {
            ui.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        self.shortcuts(ui);
        egui::Panel::top("datum_toolbar").show(ui, |ui| self.top_row(ui));
        egui::Panel::top("datum_tabs").frame(egui::Frame::NONE.fill(ui.visuals().panel_fill)).exact_size(30.0).show(ui, |ui| self.tab_bar(ui));
        // The title follows the active tab, once a click on the strip has chosen it.
        let t = title(self.project.as_deref(), self.docs[self.active].path.as_deref());
        if t != self.titled {
            ui.send_viewport_cmd(egui::ViewportCommand::Title(t.clone()));
            self.titled = t;
        }
        self.unsaved_tabs(ui.ctx());
        // The activity bar at the edge, the side bar beside it (D162).
        let (activity, side) = if self.side_bar.right {
            (egui::Panel::right("datum_activity"), egui::Panel::right("datum_side"))
        } else {
            (egui::Panel::left("datum_activity"), egui::Panel::left("datum_side"))
        };
        activity.exact_size(44.0).resizable(false).show(ui, |ui| self.activity(ui));
        if self.side_bar.visible {
            side.default_size(360.0).min_size(240.0).show(ui, |ui| self.side(ui));
        }
        self.keep(ui.ctx());
        self.plane_window(ui.ctx());
        let using = self.edited_feature();
        if using != self.docs[self.active].using {
            self.docs[self.active].using.clone_from(&using);
            self.send(Request::Using(using));
        }
        self.flange_window(ui.ctx());
        self.bend_window(ui.ctx());
        self.revolve_window(ui.ctx());
        self.trim_window(ui.ctx());
        self.rib_window(ui.ctx());
        self.metadata_window(ui.ctx());
        self.loft_pick_hint(ui.ctx());
        self.loft_window(ui.ctx());
        self.mirror_window(ui.ctx());
        self.cut_pattern_window(ui.ctx());
        self.show_input_for_selection();
        self.extrusion_form(ui.ctx());
        self.table_window(ui.ctx(), frame);
        self.presets_window(ui.ctx(), frame);
        self.settings_window(ui.ctx(), frame);
        self.native_windows.finish_frame();
        self.settings_said(ui.ctx());
        self.docs[self.active].edge_hover = None;
        // The panes, docked where the engineer put them (D161).
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
            let mut dock = std::mem::replace(&mut self.dock, egui_dock::DockState::new(Vec::new()));
            let style = egui_dock::Style::from_egui(ui.style());
            let rs = frame.and_then(eframe::Frame::wgpu_render_state);
            egui_dock::DockArea::new(&mut dock).style(style).show_add_buttons(false).show_inside(ui, &mut Tabs { v: self, rs });
            self.stamp_after_dock(ui);
            self.dock = dock;
        });
        self.edge_finish_ui(ui.ctx());
        // The flat pattern pane closed on a sketch on the blank finishes the sketch, as Done does.
        if self.docs[self.active].sketch.as_ref().is_some_and(SketchEdit::on_blank) && !crate::dock::is_open(&self.dock, crate::dock::Pane::Flat) {
            self.leave();
        }
        self.lesson_card(ui.ctx());
        self.show_lesson_editor(ui.ctx());
        self.ui_ms = smooth(self.ui_ms, start.elapsed().as_secs_f64() * 1e3);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use egui_kittest::kittest::Queryable;

    use super::*;

    /// A viewer showing reference model `model`, and the requests it sends.
    pub(super) fn document(model: &str) -> (Document, std::sync::mpsc::Receiver<Request>) {
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models").join(model);
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        let inspect = session.execute("inspect", &json!({})).unwrap();
        let (requests, inbox) = channel();
        let (_outbox, models) = channel();
        let edits = inspect["parameters"].as_object().unwrap().iter().map(|(n, v)| (n.clone(), definition(&v["definition"]))).collect();
        let planes = offsets(&inspect);
        let doc = Document {
            id: next_document_id(),
            requests,
            models,
            model: Some(Model {
                inspect,
                scene: Scene::default(),
                geometry: Arc::new(Geometry::new(&Scene::default(), datum_math::Vec3::ZERO)),
                error: None,
                notes: Vec::new(),
                opened: false,
                closed: false,
                wrote: None,
                records: false,
                stamp: None,
                rebuild_ms: 0.0,
                scene_ms: 0.0,
                bodies: Vec::new(),
                begun: Vec::new(),
                solids: Vec::new(),
                flats: Vec::new(),
                sketch_flat: None,
                editing: None,
                forming_edit: None,
                preview: None,
                edge_base: Arc::default(),
                edge_applied: None,
                spots: Vec::new(),
                lines: Vec::new(),
                loft_profiles: Vec::new(),
                feature_values: BTreeMap::new(),
                shown_sketches: Vec::new(),
                feature_outline: None,
                face_elements: Default::default(),
                cut_rims: Default::default(),
                ends: Vec::new(),
                uses: None,
                contours: Vec::new(),
                pattern_contours: Vec::new(),
            }),
            busy: false,
            camera: Camera::default(),
            fitted: true,
            turn: None,
            geometry: Arc::new(Geometry::new(&Scene::default(), datum_math::Vec3::ZERO)),
            edits,
            new_parameter: Default::default(),
            offsets: planes,
            tree: TreeRows::default(),
            selection_mode: SelectionMode::default(),
            model_selection: Vec::new(),
            local_error: None,
            table: None,
            path: None,
            file_state: None,
            sketch: None,
            entering: None,
            forming_owner: None,
            menu: None,
            flat: crate::flat::FlatView::default(),
            new_level: None,
            new_set: None,
            hold: None,
            picking: None,
            under: None,
            plane_draft: None,
            plane_points: Vec::new(),
            flange_edges: Vec::new(),
            using: None,
            shown_input: None,
            contour: Vec::new(),
            toggling: None,
            flange: None,
            bend: None,
            revolve: None,
            trim: None,
            rib: None,
            edge_hover: None,
            edge_finish: None,
            metadata: None,
            loft: None,
            mirror_target: None,
            mirror: None,
            cut_pattern: None,
            branch_main: None,
            extrusion: None,
            contour_hint: None,
            part: None,
            next_rule: None,
            material: None,
            viewport: egui::Rect::ZERO,
            sketch_rect: egui::Rect::ZERO,
            blank_fitted: false,
        };
        (doc, inbox)
    }

    /// The bodies of reference model `model` by feature, as the picture hands them to a form (D305).
    fn solids_of(model: &str, names: &[&str]) -> Vec<(String, datum_graph::ValueRef)> {
        let mut session = Session::default();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models").join(model);
        session.execute("open", &json!({"path": path.display().to_string()})).unwrap();
        let (graph, evaluation) = (session.graph(), session.evaluation());
        names.iter().map(|n| (n.to_string(), evaluation.results[graph.find(n).unwrap() as usize].as_ref().unwrap().clone())).collect()
    }

    /// A viewer showing reference model `model`, and the requests it sends.
    pub(super) fn viewer(model: &str) -> (Viewer, std::sync::mpsc::Receiver<Request>) {
        let (doc, inbox) = document(model);
        let v = Viewer {
            docs: vec![doc],
            active: 0,
            smooth: true,
            touchpad: false,
            renderer: None,
            texture: None,
            drawn: None,
            element_highlight: None,
            frame_ms: 0.0,
            ui_ms: 0.0,
            adapter: String::new(),
            native_windows: NativeWindows::default(),
            materials: Vec::new(),
            rules: Vec::new(),
            tools: Vec::new(),
            rule_material: None,
            new_material: Default::default(),
            new_rule: Default::default(),
            new_tool: Default::default(),
            new_preset: Default::default(),
            update: channel().1,
            newer: None,
            library: crate::templates::library(None),
            stamps: datum_model::library::load("part", None).entries,
            stamp_thumbnails: BTreeMap::new(),
            stamp_placement: None,
            selected_part: None,
            removing_part: None,
            part_error: None,
            library_filter: String::new(),
            keeping: None,
            side_bar: crate::sidebar::SideBar::default(),
            modes: crate::sketch::Modes::default(),
            dock: crate::dock::default_layout(),
            quitting: None,
            quitting_dialog: false,
            worked_in: None,
            recent: Vec::new(),
            project: None,
            recent_projects: Vec::new(),
            titled: String::new(),
            keys: Keys::default(),
            language: "en".into(),
            language_chosen: false,
            theme: egui::ThemePreference::default(),
            theme_chosen: false,
            i18n: crate::i18n::I18n::default(),
            settings: None,
            settings_problems: Vec::new(),
            table_zoom: 1.0,
            fillet_presets: vec![2.0, 5.0],
            chamfer_presets: vec![(2.0, None), (4.0, None)],
            fillet_presets_editor: None,
            settings_editor: None,
            settings_capture: None,
            settings_tab: Default::default(),
            shown: 0,
            maximized: false,
            lessons: Vec::new(),
            lessons_dir: crate::lessons::folder(),
            playing: None,
            lesson_editor: crate::lesson_editor::LessonEditor::default(),
            lesson_record: None,
            lesson_pick_place: false,
            lesson_test: None,
            own_records: Default::default(),
            spots: BTreeMap::new(),
        };
        (v, inbox)
    }

    /// Reset layout also forgets what egui keeps: a side bar dragged wide is not remembered.
    #[test]
    fn reset_layout_forgets_the_side_bar_width() {
        let (mut v, _inbox) = viewer("parametric.json");
        let id = egui::Id::new("datum_side");
        let mut h = egui_kittest::Harness::builder().with_size([800.0, 400.0]).build_ui(|ui| v.run(ui, Act::ResetLayout));
        let wide = egui::containers::panel::PanelState { outer_rect: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(700.0, 400.0)) };
        h.ctx.data_mut(|d| d.insert_persisted(id, wide));
        h.step();
        assert!(egui::containers::panel::PanelState::load(&h.ctx, id).is_none());
    }

    /// Without a model there is no sketch to start: S sends nothing and picks nothing; with one it
    /// is available and picks a plane.
    /// While the hand works the engineer's input does not reach the window, and Esc stops it,
    /// taking back what it did.
    #[test]
    fn the_hand_takes_the_input_and_esc_stops_it() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        let text = r#"{"format": "datum-lesson/1", "title": "t", "steps": [
            {"what": "w", "show": [{"key": "enter"}], "done": {"window": {"form": true}}}]}"#;
        v.lessons = vec![crate::lessons::Read { group: None, path: "a.json".into(), lesson: crate::lessons::Lesson::parse(text) }];
        v.playing = Some(Playing { lesson: 0, draft: None, step: 0, showing: None, lost: None });
        let ctx = egui::Context::default();
        v.start_hand(&ctx, true);
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Mark)), "a model to come back to");
        v.docs[v.active].busy = true;
        let click = egui::Event::PointerButton {
            pos: egui::pos2(5.0, 5.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        };
        let mut raw = egui::RawInput { events: vec![click, egui::Event::Text("x".into())], ..Default::default() };
        v.hand_input(&ctx, &mut raw);
        assert!(raw.events.is_empty(), "{:?}", raw.events);
        assert!(v.playing.as_ref().unwrap().showing.is_some());
        let esc = egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        let mut raw = egui::RawInput { events: vec![esc], ..Default::default() };
        v.hand_input(&ctx, &mut raw);
        assert!(raw.events.is_empty() && v.playing.as_ref().unwrap().showing.is_none());
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Back)), "taken back");
    }

    /// A viewer with the plate's outline sketch open, the origin selected, the tool Line.
    fn viewer_in_sketch() -> (Viewer, std::sync::mpsc::Receiver<Request>) {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("outline".into(), Context { id: session.graph().nodes()[0].id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.docs[v.active].entering = Some("outline".into());
        v.sync_sketch(v.active);
        let sk = v.docs[v.active].sketch.as_mut().unwrap();
        sk.draft.take_up(Tool::Line);
        sk.selected = vec![Pick::Point("o".into())];
        (v, inbox)
    }

    fn lesson_with_escape(v: &mut Viewer) {
        let text = r#"{"format": "datum-lesson/1", "title": "t", "steps": [{"what": "w", "show": [{"point": "view"}]}]}"#;
        v.lessons = vec![crate::lessons::Read { group: None, path: "a.json".into(), lesson: crate::lessons::Lesson::parse(text) }];
        v.playing = Some(Playing { lesson: 0, draft: None, step: 0, showing: None, lost: None });
    }

    fn press_esc(v: &mut Viewer, ctx: &egui::Context) {
        let esc = egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        let mut raw = egui::RawInput { events: vec![esc], ..Default::default() };
        v.hand_input(ctx, &mut raw);
    }

    /// Show me leaves an open sketch as it was: selection, tool and the pattern menu.
    #[test]
    fn show_me_keeps_an_open_sketch_as_it_was() {
        let (mut v, inbox) = viewer_in_sketch();
        lesson_with_escape(&mut v);
        let at = egui::pos2(30.0, 30.0);
        v.docs[v.active].menu = Some(Menu::open(v.docs[v.active].sketch.as_ref().unwrap(), at));
        assert!(matches!(v.docs[v.active].menu, Some(Menu::Pattern { .. })));
        let ctx = egui::Context::default();
        v.start_hand(&ctx, true);
        // The hand changes things meanwhile.
        let sk = v.docs[v.active].sketch.as_mut().unwrap();
        sk.selected = vec![Pick::Curve("right_hole".into())];
        sk.draft.escape();
        v.docs[v.active].menu = None;
        press_esc(&mut v, &ctx);
        let sk = v.docs[v.active].sketch.as_ref().expect("the sketch stays open");
        assert_eq!(sk.feature, "outline");
        assert_eq!(sk.selected, vec![Pick::Point("o".into())]);
        assert_eq!(sk.draft.tool, Tool::Line);
        assert!(matches!(v.docs[v.active].menu, Some(Menu::Pattern { .. })), "the menu is back");
        let requests: Vec<Request> = inbox.try_iter().collect();
        assert!(requests.iter().any(|r| matches!(r, Request::Back)));
        assert!(!requests.iter().any(|r| matches!(r, Request::Editing(None))), "the sketch was not left");
    }

    /// With no sketch open at the mark, the one the hand opened is left.
    #[test]
    fn show_me_leaves_a_sketch_the_hand_opened() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        lesson_with_escape(&mut v);
        assert!(v.docs[v.active].sketch.is_none());
        let ctx = egui::Context::default();
        v.start_hand(&ctx, true);
        let (mut opened, _) = viewer_in_sketch();
        v.docs[v.active].sketch = opened.docs[opened.active].sketch.take();
        assert!(v.docs[v.active].sketch.is_some());
        press_esc(&mut v, &ctx);
        assert!(v.docs[v.active].sketch.is_none());
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Back)));
    }

    #[test]
    fn the_window_tells_selection_and_the_pattern_menu() {
        let (mut v, _inbox) = viewer_in_sketch();
        let w = v.lesson_window();
        assert_eq!(w["selected"], json!(["Point(\"o\")"]));
        assert_eq!(w["pattern_menu"], json!(false));
        assert_eq!(w["pattern_picked"], json!(false));
        let mut menu = Menu::open(v.docs[v.active].sketch.as_ref().unwrap(), egui::pos2(10.0, 10.0));
        v.docs[v.active].menu = Some(menu.clone());
        let w = v.lesson_window();
        assert_eq!((&w["pattern_menu"], &w["pattern_picked"]), (&json!(true), &json!(false)));
        if let Menu::Pattern { form, .. } = &mut menu {
            form.cell = vec!["right_hole".into()];
        }
        v.docs[v.active].menu = Some(menu);
        assert_eq!(v.lesson_window()["pattern_picked"], json!(true));
        v.docs[v.active].sketch.as_mut().unwrap().selected.clear();
        assert_eq!(v.lesson_window()["selected"], json!([]));
    }

    /// A place that never appears ends the hand and says so plainly: no technical text on the card.
    #[test]
    fn a_lost_place_ends_the_hand_with_a_plain_message() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        lesson_with_escape(&mut v);
        let ctx = egui::Context::default();
        v.start_hand(&ctx, true);
        v.docs[v.active].busy = false;
        let mut raw = egui::RawInput { predicted_dt: 6.0, ..Default::default() };
        v.hand_input(&ctx, &mut raw);
        let p = v.playing.as_ref().unwrap();
        assert!(p.lost.is_some() && p.showing.is_none());
        let ru = crate::i18n::I18n::of("ru");
        let text = ru.t("lesson-lost", "");
        assert!(!text.is_empty() && !text.contains("{ $") && !text.contains("Click("), "{text}");
    }

    /// The hand finds a curve where the engineer drew it, not where the lesson's author did;
    /// off the view it is not there to click.
    #[test]
    fn the_hand_clicks_a_curve_where_it_is() {
        let (mut v, _inbox) = viewer_in_sketch();
        v.docs[v.active].sketch_rect = egui::Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(600.0, 400.0));
        let ctx = egui::Context::default();
        let line = crate::lessons::Move::Curve("line".into());
        let (center, h) = (v.docs[v.active].sketch_rect.center(), f64::from(v.docs[v.active].sketch_rect.height()));
        let lines = &v.docs[v.active].sketch.as_ref().unwrap().placed.as_ref().unwrap().lines;
        let first = lines.iter().find(|(_, l)| !l.construction).unwrap().0.clone();
        let spots: Vec<egui::Pos2> = [[0.0, 0.0], [20.0, -10.0]]
            .into_iter()
            .map(|shift: [f64; 2]| {
                let sk = v.docs[v.active].sketch.as_mut().unwrap();
                sk.camera.center = [shift[0], shift[1]];
                let Some(crate::lessons::Aim::Spot(at)) = v.aim(&ctx, &line) else { panic!("a line in view") };
                let sk = v.docs[v.active].sketch.as_ref().unwrap();
                let (x, y) = (f64::from(at.x - center.x), f64::from(at.y - center.y));
                assert_eq!(sk.curve_at(x, y, h).as_deref(), Some(first.as_str()), "the click takes the line");
                at
            })
            .collect();
        assert_ne!(spots[0], spots[1], "it follows the line on the screen");
        v.docs[v.active].sketch.as_mut().unwrap().camera.center = [1e9, 1e9];
        assert!(v.aim(&ctx, &line).is_none(), "off the view");
    }

    /// One frame of the whole window: the hand's input and step recording, as `raw_input_hook` takes it.
    fn window_frame(h: &mut egui_kittest::Harness<'_, Viewer>) {
        let ctx = h.ctx.clone();
        let mut raw = std::mem::take(h.input_mut());
        if h.state().lesson_test.is_some() {
            h.state_mut().test_hand_input(&ctx, &mut raw);
        } else if h.state().lesson_pick_place {
            h.state_mut().pick_place_input(&ctx, &mut raw);
        } else {
            h.state_mut().hand_input(&ctx, &mut raw);
            h.state_mut().record_input(&ctx, &raw);
        }
        *h.input_mut() = raw;
        h.step();
    }

    /// Frames until `done`; a worker's rebuild takes what it takes, a lesson does not get stuck.
    fn window_until(h: &mut egui_kittest::Harness<'_, Viewer>, what: &str, done: impl Fn(&Viewer) -> bool) {
        let start = std::time::Instant::now();
        while !done(h.state()) {
            assert!(start.elapsed().as_secs() < 60, "{what}: never happened");
            window_frame(h);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// The window as the engineer has it, with the worker: the repo's lessons in `project`.
    fn lesson_window_harness(project: &std::path::Path) -> egui_kittest::Harness<'static, Viewer> {
        let project = project.to_path_buf();
        let mut v = Viewer::new(None, None, egui::Context::default(), "test".into());
        v.i18n = crate::i18n::I18n::of("ru");
        v.lessons = crate::lessons::read(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../lessons")));
        v.set_project(Some(project));
        egui_kittest::Harness::builder().with_size([1280.0, 800.0]).build_ui_state(|ui, v: &mut Viewer| v.window(ui, None), v)
    }

    fn features_of(v: &Viewer) -> usize {
        v.docs[v.active].model.as_ref().map_or(0, |m| m.inspect["features"].as_array().map_or(0, Vec::len))
    }

    /// Every lesson of the repo, played in the real window from its first step to its last: each
    /// step that can be shown is shown and taken back, then done by the hand. The moves go the
    /// way the engineer's do; a menu, key or form that changes breaks this test, not a learner.
    #[test]
    fn the_lessons_play_through_the_window() {
        let project = std::env::temp_dir().join(format!("datum-lessons-window-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&project);
        std::fs::create_dir_all(project.join("part")).unwrap();
        std::fs::write(project.join(datum_model::workspace::PROJECT_FILE), "{}").unwrap();
        let mut h = lesson_window_harness(&project);
        let lessons = h.state().lessons.len();
        assert!(lessons >= 2);
        let ctx = h.ctx.clone();
        for lesson in 0..lessons {
            let title = h.state().lessons[lesson].lesson.as_ref().unwrap().title.clone();
            h.state_mut().start_lesson(lesson);
            window_until(&mut h, "a lesson starts", |v| !v.docs[v.active].busy && v.docs[v.active].model.is_none());
            for _ in 0..3 {
                window_frame(&mut h);
            }
            loop {
                window_until(&mut h, "the model comes", |v| !v.docs[v.active].busy);
                // Here a table's window lies in the frame, over the menu; in the program it is a
                // window of its own.
                h.state_mut().docs[0].table = None;
                window_frame(&mut h);
                let at = h.state().playing.as_ref().unwrap().step;
                let steps = &h.state().lessons[lesson].lesson.as_ref().unwrap().steps;
                let Some(step) = steps.get(at) else { break };
                let (show, perform, own, what) = (step.can_show(), step.can_do(), step.own, step.what.clone());
                let reading = step.done.window.is_none() && step.done.model.is_none();
                let said = format!("{title}, step {}: {what}", at + 1);
                if show {
                    let (model, features, sketch) = (
                        h.state().docs[h.state().active].model.is_some(),
                        features_of(h.state()),
                        h.state().docs[h.state().active].sketch.as_ref().map(|s| s.feature.clone()),
                    );
                    h.state_mut().start_hand(&ctx, true);
                    window_until(&mut h, &said, |v| v.playing.as_ref().is_some_and(|p| p.showing.is_none()) && !v.docs[v.active].busy);
                    for _ in 0..5 {
                        window_frame(&mut h);
                    }
                    window_until(&mut h, &said, |v| !v.docs[v.active].busy);
                    let v = h.state();
                    assert_eq!(v.playing.as_ref().unwrap().lost, None, "{said}");
                    assert_eq!(v.playing.as_ref().unwrap().step, at, "shown, not done: {said}");
                    assert_eq!(
                        (v.docs[v.active].model.is_some(), features_of(v), v.docs[v.active].sketch.as_ref().map(|s| s.feature.clone())),
                        (model, features, sketch),
                        "taken back: {said}"
                    );
                }
                if perform {
                    h.state_mut().start_hand(&ctx, false);
                    window_until(&mut h, &said, |v| v.playing.as_ref().is_some_and(|p| p.showing.is_none()) && !v.docs[v.active].busy);
                    assert_eq!(h.state().playing.as_ref().unwrap().lost, None, "{said}");
                } else if reading {
                    h.state_mut().playing.as_mut().unwrap().step += 1;
                } else if own {
                    // The engineer's to choose in a system dialog: the file's place. The project
                    // was chosen before the lesson.
                    let v = h.state_mut();
                    let path = project.join("part").join(format!("lesson{lesson}.json"));
                    v.send(Request::Command("save", json!({"path": path.display().to_string()})));
                    v.set_path(Some(path));
                }
                window_until(&mut h, &format!("done: {said}"), |v| v.playing.as_ref().unwrap().step > at);
            }
            // What each lesson leaves: the learner gets the real thing.
            let features = h.state().docs[h.state().active].model.as_ref().unwrap().inspect["features"].clone();
            let sketch = features.as_array().unwrap().iter().find(|f| f["op"] == "sketch").cloned().unwrap_or_default();
            match lesson {
                0 => assert!(project.join("library/material/08пс.json").is_file() && project.join("library/rule/08пс 2 мм.json").is_file()),
                1 => assert!(features.as_array().unwrap().iter().any(|f| f["op"] == "plate"), "the part was made: {features}"),
                2 => {
                    assert_eq!(sketch["sketch"]["patterns"].as_object().unwrap().values().next().unwrap()["count"][0].as_f64(), Some(5.0), "{sketch}")
                }
                _ => {}
            }
            h.state_mut().playing = None;
        }
        drop(h);
        let _ = std::fs::remove_dir_all(&project);
    }

    #[test]
    fn lesson_editor_records_saves_and_plays_in_nested_chapter() {
        use egui_kittest::kittest::Queryable;

        let pid = std::process::id();
        let project = std::env::temp_dir().join(format!("datum-lesson-editor-proj-{pid}"));
        let lessons_dir = std::env::temp_dir().join(format!("datum-lesson-editor-dir-{pid}"));
        let _ = std::fs::remove_dir_all(&project);
        let _ = std::fs::remove_dir_all(&lessons_dir);
        std::fs::create_dir_all(project.join("part")).unwrap();
        std::fs::write(project.join(datum_model::workspace::PROJECT_FILE), "{}").unwrap();

        let mut h = lesson_window_harness(&project);
        {
            let v = h.state_mut();
            v.lessons_dir = Some(lessons_dir.clone());
            v.reload_lessons();
            v.lesson_editor.open = true;
            v.lesson_editor.title = "Тестовый урок".into();
            v.lesson_editor.about = "Записан в редакторе".into();
            v.lesson_editor.group = "01-basics/sub".into();
            v.lesson_editor.file_name = "01-recorded".into();
            v.lesson_editor.steps[0].what = "Создайте новую модель".into();
        }
        window_until(&mut h, "initial settle", |v| !v.docs[v.active].busy && v.docs[v.active].model.is_none());
        window_frame(&mut h);
        assert!(h.state().lesson_editor.rect.is_some(), "editor window must render");

        // Start recording via the editor button.
        h.get_by_label("Записать шаг").click();
        window_frame(&mut h);
        assert!(h.state().lesson_record.is_some(), "recording started");

        // Perform Ctrl+N (New model) while recording, plus a stray localized Text event as Windows emits.
        let mods = egui::Modifiers::COMMAND | egui::Modifiers::CTRL;
        h.input_mut().events.push(egui::Event::Key { key: egui::Key::N, physical_key: None, pressed: true, repeat: false, modifiers: mods });
        h.input_mut().events.push(egui::Event::Text("т".into()));
        window_frame(&mut h);
        h.input_mut().events.push(egui::Event::Key { key: egui::Key::N, physical_key: None, pressed: false, repeat: false, modifiers: mods });
        window_until(&mut h, "new model created during recording", |v| !v.docs[v.active].busy && v.docs[v.active].model.is_some());

        // Stop recording: editor populates show, at, and done automatically (no stray "т").
        h.get_by_label("Стоп").click();
        window_frame(&mut h);
        assert!(h.state().lesson_record.is_none(), "recording stopped");
        let step = &h.state().lesson_editor.steps[0];
        assert_eq!(step.show, vec![crate::lessons::Move::Key("file.new".into())]);
        assert_eq!(step.at, vec!["file.new", "menu.file"]);
        assert_eq!(step.done, crate::lessons::Done { window: Some(json!({"model": true})), model: None });
        assert_eq!(h.state().lesson_editor.validation_error(), None);

        // Save into the language-specific nested chapter and verify reload.
        h.get_by_label("Сохранить").click();
        window_frame(&mut h);
        let expected_path = lessons_dir.join("ru/01-basics/sub/01-recorded.json");
        assert!(expected_path.exists(), "saved lesson file must exist at {}", expected_path.display());
        assert_eq!(h.state().lessons.len(), 1);
        assert_eq!(h.state().lessons[0].group.as_deref(), Some("01-basics/sub"));
        assert_eq!(h.state().lessons[0].lesson.as_ref().unwrap().title, "Тестовый урок");

        // Close editor and play the saved lesson from the beginning through Hand.
        h.state_mut().lesson_editor.open = false;
        h.state_mut().start_lesson(0);
        window_until(&mut h, "saved lesson starts", |v| !v.docs[v.active].busy && v.docs[v.active].model.is_none());
        let ctx = h.ctx.clone();
        h.state_mut().start_hand(&ctx, false);
        window_until(&mut h, "saved lesson step played", |v| {
            v.playing.as_ref().is_some_and(|p| p.showing.is_none()) && !v.docs[v.active].busy && v.docs[v.active].model.is_some()
        });
        for _ in 0..3 {
            window_frame(&mut h);
        }
        assert_eq!(h.state().playing.as_ref().unwrap().lost, None);
        assert_eq!(h.state().playing.as_ref().unwrap().step, 1);

        drop(h);
        let _ = std::fs::remove_dir_all(&project);
        let _ = std::fs::remove_dir_all(&lessons_dir);
    }

    #[test]
    fn a_sketch_needs_a_model() {
        let press_s = |v: &mut Viewer| {
            let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
            h.event(egui::Event::Key { key: egui::Key::S, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
            h.run();
        };
        let new_sketch = ACTIONS.iter().find(|a| a.act == Act::NewSketch).unwrap();
        let (mut v, inbox) = viewer("parametric.json");
        v.docs[v.active].model = None;
        let _ = inbox.try_iter().count();
        assert!(!v.available(new_sketch));
        press_s(&mut v);
        assert!(v.docs[v.active].picking.is_none() && inbox.try_iter().next().is_none());
        let (mut v, _inbox) = viewer("parametric.json");
        assert!(v.available(new_sketch));
        press_s(&mut v);
        assert_eq!(v.docs[v.active].picking, Some(Purpose::Sketch));
    }

    /// A lesson starts with no model, no rule, at its first step; a step shows done only once the
    /// last command is answered, and the steps done together are passed together.
    #[test]
    fn a_lesson_starts_clean_and_steps_wait_for_the_model() {
        let (mut v, _inbox) = viewer("parametric.json");
        v.docs[v.active].model = None;
        v.docs[v.active].next_rule = Some("Лист".into());
        v.docs[v.active].material = Some((None, "Сталь".into()));
        let step = |model: bool| format!(r#"{{"what": "w", "done": {{"window": {{"model": {model}}}}}}}"#);
        let text = format!(r#"{{"format": "datum-lesson/1", "title": "t", "steps": [{}, {}, {}]}}"#, step(false), step(false), step(true));
        v.lessons = vec![crate::lessons::Read { group: None, path: "t.json".into(), lesson: crate::lessons::Lesson::parse(&text) }];
        v.start_lesson(0);
        assert!(v.docs[v.active].next_rule.is_none() && v.docs[v.active].material.is_none());
        let playing = v.playing.take().expect("playing");
        assert_eq!((playing.lesson, playing.step), (0, 0));
        let lesson = v.lessons[0].lesson.as_ref().unwrap();
        v.docs[v.active].busy = true;
        assert_eq!(v.lesson_step(&playing, lesson), 0, "busy: what shows is old");
        v.docs[v.active].busy = false;
        assert_eq!(v.lesson_step(&playing, lesson), 2, "two done steps pass together, the third waits");
    }

    /// The first lesson leads somewhere: its model patterns match what a real session says once the
    /// engineer has drawn four lines and built the plate, and not before.
    #[test]
    fn the_first_lesson_is_true_to_the_model() {
        let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../lessons/02-new-part.json")).unwrap();
        let lesson = crate::lessons::Lesson::parse(&text).unwrap();
        let (sketch_done, plate_done) = (lesson.steps[4].done.model.as_ref().unwrap(), lesson.steps[5].done.model.as_ref().unwrap());
        let root = std::env::temp_dir().join(format!("datum-lesson-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("part")).unwrap();
        std::fs::write(root.join("datum-project.json"), "{}").unwrap();
        let mut s = Session::default();
        let mut run = |cmd: &str, p: Json| s.execute(cmd, &p).unwrap_or_else(|e| panic!("{cmd}: {e}"));
        run("new", json!({}));
        run("save", json!({"path": root.join("part/plate.json").display().to_string()}));
        run("put_library", json!({"level": "material", "element": {"name": "Сталь", "density": 7850}}));
        run(
            "put_library",
            json!({"level": "rule", "element": {"name": "Лист", "kind": "sheet", "material": "Сталь", "thickness": 2, "radius": "t"}}),
        );
        let before = run("inspect", json!({}));
        assert!(!crate::lessons::matches(sketch_done, &before) && !crate::lessons::matches(plate_done, &before));
        let points = json!({"a": [0, 0], "b": [100, 0], "c": [100, 50], "d": [0, 50]});
        let line = |a: &str, b: &str| json!({"from": a, "to": b});
        run(
            "add",
            json!({"name": "three", "op": "sketch", "sketch": {"points": points,
            "lines": {"ab": line("a", "b"), "bc": line("b", "c"), "cd": line("c", "d")}}}),
        );
        let three = run("inspect", json!({}));
        assert!(!crate::lessons::matches(sketch_done, &three), "three lines are not a rectangle: {three}");
        run(
            "add",
            json!({"name": "skel", "op": "sketch", "sketch": {"points": points,
            "lines": {"ab": line("a", "b"), "bc": line("b", "c"), "cd": line("c", "d"), "da": line("d", "a")}}}),
        );
        let drawn = run("inspect", json!({}));
        assert!(crate::lessons::matches(sketch_done, &drawn), "four lines: {drawn}");
        assert!(!crate::lessons::matches(plate_done, &drawn), "no plate yet: {drawn}");
        run("plate", json!({"name": "face", "sketch": "skel", "rule": "Лист"}));
        let built = run("inspect", json!({}));
        assert!(crate::lessons::matches(plate_done, &built), "plate: {built}");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn sent(inbox: &std::sync::mpsc::Receiver<Request>) -> Vec<(&'static str, Json)> {
        inbox
            .try_iter()
            .filter_map(|r| match r {
                Request::Command(c, p) => Some((c, p)),
                _ => None,
            })
            .collect()
    }

    /// A fresh project folder in the temp directory, marked with `datum-project.json`.
    fn project_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("datum-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("part")).unwrap();
        std::fs::write(root.join("datum-project.json"), "{}").unwrap();
        root
    }

    /// New model and `set_project` tell the session the project open, if any.
    #[test]
    fn the_session_is_told_the_project() {
        let (mut v, inbox) = viewer("parametric.json");
        // New in an intact tab reuses it: a model with nothing made in it.
        {
            let m = v.docs[v.active].model.as_mut().unwrap();
            m.inspect["features"] = json!([]);
            m.inspect["modified"] = json!(false);
        }
        let ctx = egui::Context::default();
        v.new_model(&ctx);
        let cmds = sent(&inbox);
        assert_eq!(cmds.len(), 1, "{cmds:?}");
        assert_eq!(cmds[0].0, "new");
        assert!(cmds[0].1.get("project").is_none(), "{:?}", cmds[0].1);
        let root = project_root("viewer_told_project");
        v.project = Some(root.clone());
        v.docs[v.active].busy = false;
        v.new_model(&ctx);
        let cmds = sent(&inbox);
        assert_eq!((cmds[0].0, &cmds[0].1["project"]), ("new", &json!(root)));
        v.set_project(Some(root.clone()));
        let cmds = sent(&inbox);
        assert_eq!((cmds[0].0, &cmds[0].1["project"]), ("set_project", &json!(root)));
        v.set_project(None);
        let cmds = sent(&inbox);
        assert_eq!(cmds[0].0, "set_project");
        assert!(cmds[0].1.get("project").is_none());
        v.docs[v.active].model = None;
        v.set_project(Some(root.clone()));
        assert!(sent(&inbox).is_empty(), "no model, nothing to tell");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn opening_a_file_tells_its_session_the_open_project() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        let root = project_root("viewer_open_with_project");
        v.project = Some(root.clone());
        let path = reference_model("stamp-slot-rounded.json");
        v.open(path.clone());
        assert!(matches!(inbox.try_recv(), Ok(Request::Open { path: file, project: Some(project) }) if file == path && project == root));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A project beside the program is not safe from a new version; one elsewhere is.
    #[test]
    fn beside_the_program_is_told_from_elsewhere() {
        let exe = std::env::current_exe().unwrap();
        assert!(beside_program(&exe.parent().unwrap().join("some-project")));
        let temp = std::env::temp_dir();
        if !temp.starts_with(exe.parent().unwrap()) {
            assert!(!beside_program(&temp.join("some-project")));
        }
    }

    /// A step to read is not done by the model, only by its button: the lesson stays on it.
    #[test]
    fn a_step_to_read_waits_for_its_button() {
        let (mut v, _inbox) = viewer("parametric.json");
        let text = r#"{"format": "datum-lesson/1", "title": "t", "steps": [{"what": "read this"}]}"#;
        v.lessons = vec![crate::lessons::Read { group: None, path: "t.json".into(), lesson: crate::lessons::Lesson::parse(text) }];
        let lesson = v.lessons[0].lesson.as_ref().unwrap();
        assert!(!v.step_done(&lesson.steps[0]));
        v.docs[v.active].busy = false;
        let playing = Playing { lesson: 0, draft: None, step: 0, showing: None, lost: None };
        assert_eq!(v.lesson_step(&playing, lesson), 0);
    }

    /// The project lesson is true to real files: what the engineer writes in the project's library
    /// through a real session is what its patterns look for.
    #[test]
    fn the_project_lesson_is_true_to_the_files() {
        let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../lessons/01-project.json")).unwrap();
        let lesson = crate::lessons::Lesson::parse(&text).unwrap();
        let (materials_step, rules_step) = (&lesson.steps[3], &lesson.steps[5]);
        let root = project_root("viewer_project_lesson");
        let (mut v, _inbox) = viewer("parametric.json");
        v.project = Some(root.clone());
        v.docs[v.active].path = None;
        v.docs[v.active].model = None;
        v.reload_library_records();
        assert!(v.own_records.0.is_empty() && v.own_records.1.is_empty(), "{:?}", v.own_records);
        assert!(!v.step_done(materials_step) && !v.step_done(rules_step));
        let mut s = Session::default();
        let mut run = |cmd: &str, p: Json| s.execute(cmd, &p).unwrap_or_else(|e| panic!("{cmd}: {e}"));
        run("new", json!({"project": root.display().to_string()}));
        v.reload_library_records();
        assert!(!v.step_done(materials_step), "no material yet");
        run("put_library", json!({"level": "material", "element": {"name": "Сталь"}}));
        v.reload_library_records();
        assert!(!v.step_done(materials_step), "a name only is not a material of the lesson: {:?}", v.own_records);
        run("put_library", json!({"level": "material", "element": {"name": "Сталь", "density": 7850}, "was": "Сталь"}));
        v.reload_library_records();
        assert!(v.step_done(materials_step), "{:?}", v.own_records);
        assert!(!v.step_done(rules_step));
        run("put_library", json!({"level": "rule", "element": {"name": "Деталь", "kind": "part", "material": "Сталь"}}));
        v.reload_library_records();
        assert!(!v.step_done(rules_step), "a part rule is not a sheet rule: {:?}", v.own_records);
        run(
            "put_library",
            json!({"level": "rule", "element": {"name": "Лист", "kind": "sheet", "material": "Сталь", "thickness": 2, "radius": "t"}}),
        );
        v.reload_library_records();
        assert!(v.step_done(rules_step), "{:?}", v.own_records);
        // The records are the project's own only.
        assert!(v.own_records.0.iter().all(|m| m["name"] == "Сталь") && v.own_records.1.len() == 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The side panel of a real model: every parameter's definition shows whole in its field.
    #[test]
    fn expressions_show_whole() {
        let (mut v, _inbox) = viewer("parametric.json");
        // Layout needs no GPU; only a picture of the panel (`DATUM_VIEW_SHOT=file.png`) does.
        let shot = std::env::var_os("DATUM_VIEW_SHOT");
        let builder = egui_kittest::Harness::builder().with_size([360.0, 420.0]);
        let builder = if shot.is_some() { builder.wgpu() } else { builder };
        let mut h = builder.build_ui(|ui| {
            egui::Panel::left("datum_side").min_size(340.0).show(ui, |ui| v.side(ui));
        });
        h.run();
        for text in ["floor_count", "hole * 2.5", "w / 2"] {
            // `floor_count` is also a parameter's name: the widest node is the field.
            let width = h.get_all_by_value(text).map(|n| n.rect().width()).fold(0.0f32, f32::max);
            let needed = h.ctx.fonts_mut(|f| f.layout_no_wrap(text.into(), egui::FontId::proportional(14.0), egui::Color32::WHITE).size().x);
            assert!(width > needed + 8.0, "`{text}` needs {needed}, the field is {width}");
        }
        if let Some(path) = shot {
            h.render().unwrap().save(path).unwrap();
        }
    }

    /// The pencil on a sketch asks to edit it; the model that comes back opens it in the view.
    #[test]
    fn a_sketch_opens_for_editing() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        {
            let mut h = egui_kittest::Harness::builder().with_size([360.0, 600.0]).build_ui(|ui| {
                egui::Panel::left("datum_side").min_size(340.0).show(ui, |ui| v.side(ui));
            });
            h.run();
            h.get_by_label("Edit the sketch").click();
            h.run();
        }
        assert!(matches!(inbox.try_recv(), Ok(Request::Editing(Some(n))) if n == "outline"));
        // The worker's answer: the sketch's context with the model.
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        let id = session.graph().nodes()[0].id;
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("outline".into(), Context { id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.sync_sketch(v.active);
        let sk = v.docs[v.active].sketch.as_ref().expect("editing");
        assert_eq!(sk.placed.as_ref().map(|p| p.solved.dof), Ok(0));
        // The view looks at the whole sketch, 80 × 40.
        assert!(sk.camera.half_height > 20.0 && (sk.camera.center[0] - 40.0).abs() < 1e-9, "{:?}", sk.camera);
        // When the model no longer has it (undone), the window stops editing it.
        if let Some(m) = &mut v.docs[v.active].model {
            m.inspect["features"] = json!([]);
        }
        v.sync_sketch(v.active);
        assert!(v.docs[v.active].sketch.is_none());
        assert!(matches!(inbox.try_recv(), Ok(Request::Editing(None))));
    }

    /// The navigation cube in the model's view, as the window has it: a click on the top's
    /// middle turns the camera to look from above, frames coming only as long as the window
    /// asks for them (a turn that asked for none waited for the mouse to move).
    #[test]
    fn a_click_on_the_cube_turns_the_view() {
        let (v, _inbox) = viewer("symmetric_plate.json");
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).with_step_dt(1.0 / 60.0).with_max_steps(100).build_ui_state(
            |ui, v: &mut Viewer| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                v.view_input(ui, rect, &r);
                v.view_cube(ui, rect);
            },
            v,
        );
        h.run();
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(600.0, 400.0));
        let top = crate::cube::face_middle(&h.state().docs[h.state().active].camera, rect, datum_math::Vec3::new(0.0, 0.0, 1.0));
        h.hover_at(top);
        h.run();
        // As a hand clicks: the button held for a tenth of a second, the mouse a pixel off.
        h.event(egui::Event::PointerButton { pos: top, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
        for k in 0..6 {
            if k == 3 {
                h.hover_at(top + egui::vec2(1.0, 1.0));
            }
            h.step();
        }
        let at = top + egui::vec2(1.0, 1.0);
        h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
        h.step();
        h.run();
        let c = h.state().docs[h.state().active].camera;
        assert_eq!((c.right, c.up), (datum_math::Vec3::new(1.0, 0.0, 0.0), datum_math::Vec3::new(0.0, 1.0, 0.0)));
    }

    /// S picks where to sketch with XY picked already: Enter starts the sketch on it. Look at,
    /// then a click on XY, turns the view to look down at it.
    #[test]
    fn a_plane_is_picked_for_a_sketch_or_to_look_at() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        let frame = |v: &mut Viewer, events: Vec<egui::Event>| {
            let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).with_step_dt(1.0 / 60.0).with_max_steps(100).build_ui_state(
                |ui, v: &mut Viewer| {
                    let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                    let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                    v.view_input(ui, rect, &r);
                    v.pick_input(ui, rect, &r, offset);
                },
                std::mem::replace(v, viewer("symmetric_plate.json").0),
            );
            h.run();
            for e in events {
                if let egui::Event::PointerButton { pos, .. } = e {
                    h.hover_at(pos);
                    h.step();
                }
                h.event(e);
                h.step();
            }
            h.run();
            *v = std::mem::replace(h.state_mut(), viewer("symmetric_plate.json").0);
        };
        v.start_sketch();
        assert_eq!(v.docs[v.active].picking, Some(Purpose::Sketch));
        let enter = egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        frame(&mut v, vec![enter]);
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(
            sent.iter()
                .any(|r| matches!(r, Request::Command("add", f) if f["op"] == "sketch" && f.get("plane").is_none() && f.get("face").is_none())),
            "a sketch on XY"
        );
        // A point of XY in front of the eye, where nothing else is: (2, −2, 0).
        v.pick(Purpose::Look);
        let (m, _) = v.docs[v.active].camera.matrices(datum_math::Vec3::ZERO, 1.5, 10.0);
        let at =
            on_screen(&m, datum_math::Vec3::new(2.0, -2.0, 0.0), egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(600.0, 400.0))).unwrap();
        let click = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        frame(&mut v, vec![click(true), click(false)]);
        assert_eq!(v.docs[v.active].picking, None);
        assert_eq!(
            (v.docs[v.active].camera.right, v.docs[v.active].camera.up),
            (datum_math::Vec3::new(1.0, 0.0, 0.0), datum_math::Vec3::new(0.0, 1.0, 0.0)),
            "from above"
        );
        // A work plane through a sketch line: the line picked is all it takes; no offset.
        v.docs[v.active].camera = Camera::default();
        let through = PlaneLine {
            sketch: "skeleton".into(),
            line: "l".into(),
            ends: [datum_math::Vec3::new(1.0, -2.0, 0.0), datum_math::Vec3::new(3.0, -2.0, 0.0)],
        };
        v.docs[v.active].model.as_mut().unwrap().lines = vec![through];
        v.pick(Purpose::Plane);
        frame(&mut v, vec![click(true), click(false)]);
        assert_eq!(v.docs[v.active].plane_draft, Some((json!({"inputs": ["skeleton"], "line": {"input": 0, "line": "l"}}), "0".to_string())));
        assert_eq!(v.docs[v.active].picking, None);
        v.docs[v.active].plane_draft = None;
        v.docs[v.active].model.as_mut().unwrap().lines.clear();
        // A work plane from XY: the plane picked, then its offset typed and Enter.
        v.docs[v.active].camera = Camera::default();
        v.pick(Purpose::Plane);
        frame(&mut v, vec![click(true), click(false)]);
        assert_eq!(v.docs[v.active].plane_draft, Some((json!({"base": "xy"}), "10".to_string())));
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(|ui, v: &mut Viewer| v.plane_window(ui.ctx()), v);
        h.run();
        h.key_press(egui::Key::Enter);
        h.run();
        let v = h.into_state();
        assert!(v.docs[v.active].plane_draft.is_none());
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(sent.iter().any(|r| matches!(r, Request::Command("add", f) if f["op"] == "plane" && f["base"] == "xy" && f["offset"] == 10.0)));
    }

    /// A right click ends the command, as Esc does, for those who draw with the mouse alone, and
    /// with no command on takes the last one up again, as Enter does; a right drag still pans.
    #[test]
    fn a_right_click_ends_the_command_and_repeats_it() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("outline".into(), Context { id: session.graph().nodes()[0].id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.docs[v.active].entering = Some("outline".into());
        v.sync_sketch(v.active);
        v.docs[v.active].sketch.as_mut().unwrap().draft.take_up(Tool::Line);
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.sketch_input(ui, rect, &r, offset);
            },
            v,
        );
        let tool = |h: &egui_kittest::Harness<Viewer>| h.state().docs[h.state().active].sketch.as_ref().unwrap().draft.tool;
        let button = |h: &mut egui_kittest::Harness<Viewer>, pressed, at: egui::Pos2| {
            h.hover_at(at);
            h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed, modifiers: egui::Modifiers::NONE });
            h.step();
        };
        h.run();
        button(&mut h, true, egui::pos2(300.0, 200.0));
        button(&mut h, false, egui::pos2(400.0, 250.0));
        assert_eq!(tool(&h), Tool::Line, "a right drag pans");
        button(&mut h, true, egui::pos2(300.0, 200.0));
        button(&mut h, false, egui::pos2(300.0, 200.0));
        assert_eq!(tool(&h), Tool::Select, "a right click ends");
        button(&mut h, true, egui::pos2(300.0, 200.0));
        button(&mut h, false, egui::pos2(400.0, 250.0));
        assert_eq!(tool(&h), Tool::Select, "a right drag pans, with no command on too");
        button(&mut h, true, egui::pos2(300.0, 200.0));
        button(&mut h, false, egui::pos2(300.0, 200.0));
        assert_eq!(tool(&h), Tool::Line, "a right click again: the last command");
        button(&mut h, true, egui::pos2(300.0, 200.0));
        button(&mut h, false, egui::pos2(300.0, 200.0));
        assert_eq!(tool(&h), Tool::Select);
        h.key_press(egui::Key::Enter);
        h.run();
        assert_eq!(tool(&h), Tool::Line, "Enter: the last command again");
    }

    /// Without a mouse (D199): in touchpad mode two fingers move the sketch and a pinch zooms; in
    /// mouse mode the wheel zooms. Space with a left drag moves the view in either, and selects
    /// nothing.
    #[test]
    fn a_touchpad_moves_the_view() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("outline".into(), Context { id: session.graph().nodes()[0].id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.docs[v.active].entering = Some("outline".into());
        v.sync_sketch(v.active);
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.sketch_input(ui, rect, &r, offset);
            },
            v,
        );
        let camera = |h: &egui_kittest::Harness<Viewer>| {
            let c = &h.state().docs[h.state().active].sketch.as_ref().unwrap().camera;
            (c.center, c.half_height)
        };
        let wheel = |h: &mut egui_kittest::Harness<Viewer>, modifiers| {
            h.hover_at(egui::pos2(300.0, 200.0));
            let unit = egui::MouseWheelUnit::Point;
            h.event(egui::Event::MouseWheel { unit, delta: egui::vec2(40.0, 0.0), phase: egui::TouchPhase::Move, modifiers });
            h.run();
        };
        h.run();
        let (center, half) = camera(&h);
        h.state_mut().touchpad = true;
        wheel(&mut h, egui::Modifiers::NONE);
        let (moved, same) = camera(&h);
        assert!(moved[0] != center[0] && same == half, "two fingers pan: {center:?} → {moved:?}, {half} → {same}");
        wheel(&mut h, egui::Modifiers::COMMAND);
        assert!(camera(&h).1 != half, "a pinch zooms");
        h.state_mut().touchpad = false;
        let before = camera(&h);
        h.hover_at(egui::pos2(300.0, 200.0));
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, 40.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        });
        h.run();
        assert!(camera(&h).1 != before.1, "the wheel zooms");
        // Space and a left drag: the view moves, nothing is framed or selected.
        let before = camera(&h);
        let key = |pressed| egui::Event::Key { key: egui::Key::Space, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
        h.event(key(true));
        let button = |h: &mut egui_kittest::Harness<Viewer>, pressed, at: egui::Pos2| {
            h.hover_at(at);
            h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
            h.step();
        };
        button(&mut h, true, egui::pos2(100.0, 100.0));
        h.hover_at(egui::pos2(250.0, 180.0));
        h.step();
        h.hover_at(egui::pos2(400.0, 260.0));
        h.step();
        button(&mut h, false, egui::pos2(400.0, 260.0));
        h.event(key(false));
        h.run();
        let sk = h.state().docs[h.state().active].sketch.as_ref().unwrap();
        assert!(sk.camera.center != before.0 && sk.frame.is_none() && sk.selected.is_empty(), "{:?} → {:?}", before.0, sk.camera.center);
    }

    /// A circle placed untyped opens its diameter's field; Esc and a click elsewhere close it
    /// and end the command, the circle stays (D286).
    #[test]
    fn a_placed_circles_field_leaves_on_esc_or_a_click() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("outline".into(), Context { id: session.graph().nodes()[0].id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.docs[v.active].entering = Some("outline".into());
        v.sync_sketch(v.active);
        v.docs[v.active].sketch.as_mut().unwrap().draft.take_up(Tool::Circle);
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).with_step_dt(1.0 / 60.0).build_ui_state(
            |ui, v: &mut Viewer| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.sketch_input(ui, rect, &r, offset);
            },
            v,
        );
        let click = |h: &mut egui_kittest::Harness<'_, Viewer>, at: egui::Pos2| {
            h.hover_at(at);
            h.step();
            h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
            h.step();
            h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
            h.step();
        };
        click(&mut h, egui::pos2(40.0, 40.0));
        click(&mut h, egui::pos2(60.0, 40.0));
        let sk = h.state().docs[h.state().active].sketch.as_ref().unwrap();
        assert!(sk.placed.as_ref().unwrap().circles.contains_key("c1"), "the circle placed");
        let f = sk.field.as_ref().expect("the diameter's field opened");
        assert!(matches!(f.entry, crate::dims::Entry::Diameter(_)), "{f:?}");
        let _ = inbox.try_iter().count(); // the placement's own command
        // Esc: the size edit goes, the circle stays, the command ends.
        h.key_press(egui::Key::Escape);
        h.run();
        let sk = h.state().docs[h.state().active].sketch.as_ref().unwrap();
        assert!(sk.field.is_none(), "the field gone");
        assert_eq!(sk.draft.tool, Tool::Select, "the command ended");
        assert!(sk.placed.as_ref().unwrap().circles.contains_key("c1"), "the circle stays");
        assert!(inbox.try_iter().next().is_none(), "nothing sent: the circle was not re-edited");
        // A click elsewhere leaves the same way.
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("outline".into(), Context { id: session.graph().nodes()[0].id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.docs[v.active].entering = Some("outline".into());
        v.sync_sketch(v.active);
        v.docs[v.active].sketch.as_mut().unwrap().draft.take_up(Tool::Circle);
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).with_step_dt(1.0 / 60.0).build_ui_state(
            |ui, v: &mut Viewer| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.sketch_input(ui, rect, &r, offset);
            },
            v,
        );
        click(&mut h, egui::pos2(40.0, 40.0));
        click(&mut h, egui::pos2(60.0, 40.0));
        assert!(h.state().docs[h.state().active].sketch.as_ref().unwrap().field.is_some(), "the field opened again");
        h.hover_at(egui::pos2(300.0, 300.0));
        h.step();
        h.event(egui::Event::PointerButton {
            pos: egui::pos2(300.0, 300.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
        h.event(egui::Event::PointerButton {
            pos: egui::pos2(300.0, 300.0),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
        let sk = h.state().docs[h.state().active].sketch.as_ref().unwrap();
        assert!(sk.field.is_none(), "a click leaves the field");
        assert!(sk.placed.as_ref().unwrap().circles.contains_key("c1"), "the circle stays");
    }

    /// A right click held still opens the menu (D155) and repeats nothing: the point selected
    /// first makes it a pattern around it; the hole picked next is copied, sent on Enter.
    #[test]
    fn a_held_right_click_opens_the_pattern_menu() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("outline".into(), Context { id: session.graph().nodes()[0].id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.docs[v.active].entering = Some("outline".into());
        v.sync_sketch(v.active);
        let sk = v.docs[v.active].sketch.as_mut().unwrap();
        sk.draft.take_up(Tool::Line);
        sk.draft.escape();
        sk.selected = vec![Pick::Point("o".into())];
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).with_step_dt(1.0 / 60.0).build_ui_state(
            |ui, v: &mut Viewer| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.sketch_input(ui, rect, &r, offset);
                v.sketch_menu(ui.ctx());
            },
            v,
        );
        let at = egui::pos2(40.0, 40.0);
        h.run();
        h.hover_at(at);
        h.step();
        h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed: true, modifiers: egui::Modifiers::NONE });
        for _ in 0..40 {
            h.step();
        }
        h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed: false, modifiers: egui::Modifiers::NONE });
        h.step();
        assert_eq!(h.state().docs[h.state().active].sketch.as_ref().unwrap().draft.tool, Tool::Select, "held: no command again");
        let Some(Menu::Pattern { form, .. }) = &mut h.state_mut().docs[0].menu else { panic!("the pattern menu") };
        assert_eq!(form.base, crate::pattern::Base::Around("o".into()));
        form.fields.insert("n", "2".into());
        form.fields.insert("angle", "90".into());
        form.picking = true;
        h.state_mut().docs[0].sketch.as_mut().unwrap().selected = vec![Pick::Curve("right_hole".into())];
        h.step();
        assert_eq!(h.state().docs[h.state().active].sketch.as_ref().unwrap().placed.as_ref().map(|p| p.patterns.len()), Ok(1), "previewed");
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(h.state().docs[h.state().active].menu.is_none());
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(
            sent.iter().any(|r| matches!(r, Request::Command("edit_sketch", p)
                if p["patterns"]["pattern1"] == json!({"of": "right_hole", "around": {"center": "o", "count": 2.0, "angle": 90.0}}))),
            "the pattern sent"
        );
        // The pattern's badge: a click selects its copy; held, the menu as it was given.
        let sk = h.state().docs[h.state().active].sketch.as_ref().unwrap();
        let badge = sk.badges(400.0).into_iter().find(|b| b.pick == Pick::Pattern("pattern1".into())).expect("a badge");
        let at = egui::pos2(300.0 + badge.at.0 as f32, 200.0 + badge.at.1 as f32);
        h.hover_at(at);
        h.step();
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
            h.step();
        }
        assert_eq!(h.state().docs[h.state().active].sketch.as_ref().unwrap().selected, [Pick::Copy("pattern1".into(), [1, 0])]);
        h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed: true, modifiers: egui::Modifiers::NONE });
        for _ in 0..40 {
            h.step();
        }
        h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed: false, modifiers: egui::Modifiers::NONE });
        h.step();
        let Some(Menu::Pattern { form, .. }) = &h.state().docs[h.state().active].menu else { panic!("the pattern's menu") };
        assert_eq!((form.name.as_str(), form.fields["n"].as_str(), form.fields["angle"].as_str()), ("pattern1", "2", "90"));
        assert_eq!(form.of.as_deref(), Some("right_hole"));
    }

    /// The menu in Russian: its titles and an action's label come from the catalog.
    #[test]
    fn the_menu_speaks_the_language_chosen() {
        let (mut v, _inbox) = viewer("parametric.json");
        v.i18n = crate::i18n::I18n::of("ru");
        let mut h = egui_kittest::Harness::builder().with_size([800.0, 200.0]).build_ui(|ui| {
            egui::Panel::top("menu").show(ui, |ui| egui::MenuBar::new().ui(ui, |ui| v.menu(ui)));
        });
        h.run();
        for title in ["Файл", "Правка", "Вид", "Эскиз", "Справка"] {
            assert!(h.query_by_label(title).is_some(), "{title}");
        }
        assert!(h.query_by_label("File").is_none());
        h.get_by_label("Файл").click();
        h.run();
        assert!(h.query_all_by_label_contains("Сохранить как").count() == 1, "an action's label");
    }

    /// The side bar in Russian: sections, buttons, fields' hints and the status line.
    #[test]
    fn the_side_bar_speaks_the_language_chosen() {
        let (mut v, _inbox) = viewer("parametric.json");
        v.i18n = crate::i18n::I18n::of("ru");
        let mut h = egui_kittest::Harness::builder().with_size([360.0, 900.0]).build_ui(|ui| {
            egui::Panel::left("datum_side").min_size(340.0).show(ui, |ui| v.side(ui));
        });
        h.run();
        for text in ["ДЕТАЛИ", "ПАРАМЕТРЫ", "ОПЕРАЦИИ", "Добавить", "Записывать действия для агента"]
        {
            assert!(h.query_by_label_contains(text).is_some(), "{text}");
        }
        for text in ["PARAMETERS", "Add", "Record actions"] {
            assert!(h.query_by_label_contains(text).is_none(), "{text} stays English");
        }
    }

    /// The language menu changes the menu at once, and what it chose is what is kept.
    #[test]
    fn the_language_menu_switches_at_once() {
        let (mut v, _inbox) = viewer("parametric.json");
        assert!(!v.language_chosen, "nothing chosen yet: the settings file's word stands");
        v.set_language("ru");
        assert!(v.language_chosen && v.i18n.t("menu-file", "File") == "Файл");
        let mut h = egui_kittest::Harness::builder().with_size([800.0, 500.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                egui::Panel::top("menu").show(ui, |ui| egui::MenuBar::new().ui(ui, |ui| v.menu(ui)));
            },
            v,
        );
        h.run();
        h.get_by_label("Вид").click();
        h.run();
        h.get_by_label_contains("Язык").click();
        h.run();
        h.get_by_label("English").click();
        h.run();
        assert_eq!(h.state().language, "en");
        assert!(h.query_by_label("File").is_some() && h.query_by_label("Файл").is_none());
    }

    /// The theme menu changes the theme at once, and what it chose is what is kept.
    #[test]
    fn the_theme_menu_switches_at_once() {
        let (v, _inbox) = viewer("parametric.json");
        assert!(!v.theme_chosen, "nothing chosen yet: the settings file's word stands");
        let mut h = egui_kittest::Harness::builder().with_size([800.0, 600.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                egui::Panel::top("menu").show(ui, |ui| egui::MenuBar::new().ui(ui, |ui| v.menu(ui)));
            },
            v,
        );
        h.run();
        h.get_by_label("View").click();
        h.run();
        h.get_by_label_contains("Theme").click();
        h.run();
        h.get_by_label("Dark").click();
        h.run();
        assert!(h.state().theme_chosen && h.state().theme == egui::ThemePreference::Dark);
        assert_eq!(h.ctx.options(|o| o.theme_preference), egui::ThemePreference::Dark);
    }

    /// A step typed as 0 on its way to 0.5: no error says so while the field is being typed in; it
    /// does once the field is left.
    #[test]
    fn a_pattern_field_is_not_blamed_while_typed_in() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("outline".into(), Context { id: session.graph().nodes()[0].id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.docs[v.active].entering = Some("outline".into());
        v.sync_sketch(v.active);
        let sk = v.docs[v.active].sketch.as_mut().unwrap();
        sk.selected = vec![Pick::Curve("right_hole".into())];
        let mut form = crate::pattern::PatternForm::new(sk, crate::pattern::Base::Grid([[1.0, 0.0], [0.0, 1.0]]));
        form.picking = true;
        form.fields.insert("n1", "3".into());
        v.docs[v.active].menu = Some(Menu::Pattern { at: egui::pos2(20.0, 20.0), form, error: None });
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                v.sketch_input(ui, rect, &r, None);
                v.sketch_menu(ui.ctx());
            },
            v,
        );
        h.run();
        h.get_all_by_value("18").next().unwrap().click();
        h.run();
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.event(egui::Event::Text("0".into()));
        h.run();
        let Some(Menu::Pattern { error, .. }) = &h.state().docs[h.state().active].menu else { panic!("the pattern menu") };
        assert!(error.as_deref().is_some_and(|e| e.contains("degenerate")), "the pattern is degenerate, as it was");
        assert!(h.query_by_label_contains("degenerate").is_none(), "but not said while the field is typed in");
        h.get_by_label("Pattern on a grid").click();
        h.run();
        assert!(h.query_by_label_contains("degenerate").is_some(), "said once the field is left");
    }

    /// 0,5 with a comma is 0.5; a step that does not place leaves the sketch on the screen.
    #[test]
    fn a_pattern_preview_that_fails_keeps_the_picture() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("outline".into(), Context { id: session.graph().nodes()[0].id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.docs[v.active].entering = Some("outline".into());
        v.sync_sketch(v.active);
        let sk = v.docs[v.active].sketch.as_mut().unwrap();
        sk.selected = vec![Pick::Curve("right_hole".into())];
        let mut form = crate::pattern::PatternForm::new(sk, crate::pattern::Base::Grid([[1.0, 0.0], [0.0, 1.0]]));
        form.take_cell(sk);
        form.fields.insert("n1", "3".into());
        form.fields.insert("s1", "18".into());
        form.fields.insert("n2", "1".into());
        form.fields.insert("s2", "18".into());
        form.fields.insert("s1", "10".into());
        form.fields.insert("s2", "10".into());
        assert_eq!(form.preview(sk), Ok(()));
        let placed = sk.json.clone();
        for broken in ["0", "max(1,", "(1,5", "2"] {
            form.fields.insert("s1", broken.into());
            assert!(form.preview(sk).is_err(), "{broken}");
            assert!(sk.placed.is_ok() && sk.json == placed, "`{broken}` keeps the sketch as it was");
        }
        form.fields.insert("s1", "10,5".into());
        assert_eq!(form.patch().unwrap().unwrap()["patterns"]["pattern1"]["step"][0][0], json!(10.5), "a comma is a decimal point");
    }

    /// A opens the pattern menu at once, as a held right click does; G groups the selection.
    #[test]
    fn keys_open_the_pattern_menu_and_group() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("outline".into(), Context { id: session.graph().nodes()[0].id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.docs[v.active].entering = Some("outline".into());
        v.sync_sketch(v.active);
        v.docs[v.active].sketch.as_mut().unwrap().selected = vec![Pick::Point("o".into())];
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                v.sketch_menu(ui.ctx());
            },
            v,
        );
        h.run();
        h.key_press(egui::Key::A);
        h.step();
        let Some(Menu::Pattern { form, .. }) = &h.state().docs[h.state().active].menu else { panic!("the pattern menu") };
        assert_eq!(form.base, crate::pattern::Base::Around("o".into()));
        h.key_press(egui::Key::Escape);
        h.step();
        assert!(h.state().docs[h.state().active].menu.is_none());
        h.state_mut().docs[0].sketch.as_mut().unwrap().selected = vec![Pick::Curve("right_hole".into())];
        h.key_press(egui::Key::G);
        h.step();
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(
            sent.iter().any(|r| matches!(r, Request::Command("edit_sketch", p) if p["groups"].as_object().is_some_and(|g| g.values().any(|m| m == &json!(["right_hole"]))))),
            "the group sent"
        );
    }

    /// In the dimension tool a click on a line opens its length at once; a click on a line
    /// parallel to it then makes it their distance, and Enter puts that in (here, the width
    /// given already: offered as a reference dimension).
    #[test]
    fn a_line_then_a_parallel_one_dimensions_their_distance() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("outline".into(), Context { id: session.graph().nodes()[0].id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.docs[v.active].entering = Some("outline".into());
        v.sync_sketch(v.active);
        v.docs[v.active].sketch.as_mut().unwrap().draft.take_up(Tool::Dimension);
        let screen = |v: &Viewer, q: [f64; 2]| {
            let (x, y) = v.docs[v.active].sketch.as_ref().unwrap().camera.offset(q, 400.0);
            egui::pos2(300.0 + x as f32, 200.0 + y as f32)
        };
        let (right, left) = (screen(&v, [80.0, 12.0]), screen(&v, [0.0, 12.0]));
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.sketch_input(ui, rect, &r, offset);
            },
            v,
        );
        let click = |h: &mut egui_kittest::Harness<Viewer>, at: egui::Pos2| {
            h.hover_at(at);
            h.step();
            for pressed in [true, false] {
                h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
                h.step();
            }
        };
        let field =
            |h: &egui_kittest::Harness<Viewer>| match h.state().docs[h.state().active].sketch.as_ref().unwrap().field.as_ref().map(|f| &f.entry) {
                Some(Entry::New { constraint, .. }) => constraint.clone(),
                _ => Json::Null,
            };
        h.run();
        click(&mut h, right);
        assert_eq!(field(&h), json!({"type": "length", "line": "right"}), "a line: its length at once");
        click(&mut h, left);
        assert_eq!(field(&h)["type"], "point_line", "then a parallel line: their distance");
        h.key_press(egui::Key::Enter);
        h.run();
        // The plate's width is `w` already: the distance would repeat it, so it is offered as a
        // reference dimension.
        let sk = h.state().docs[h.state().active].sketch.as_ref().unwrap();
        assert_eq!(sk.conflict.as_ref().map(|c| c.constraint["type"].clone()), Some(json!("point_line")));
        assert!(sk.draft.picks.is_empty() && sk.draft.asked.is_none(), "the next pick starts anew");
        drop(h);
        assert!(!inbox.try_iter().any(|r| matches!(r, Request::Command("edit_sketch", _))));
    }

    /// Placing a library element with parameters in one stream of input: the field by the
    /// cursor asks the first, Tab the next, what is typed goes into its dimension, Enter puts the
    /// element at the cursor, Esc ends the command.
    #[test]
    fn an_element_asked_in_one_stream() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("outline".into(), Context { id: session.graph().nodes()[0].id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.docs[v.active].entering = Some("outline".into());
        v.sync_sketch(v.active);
        let element = json!({"name": "Plate", "anchors": ["a", "c"],
            "parameters": [{"name": "width", "value": 100}, {"name": "height", "value": 50}],
            "presets": {"Small": {"width": 20, "height": 10}},
            "sketch": {"points": {"a": [0, 0], "b": [1, 0], "c": [1, 1], "d": [0, 1]},
                       "lines": {"bottom": {"from": "a", "to": "b"}, "right": {"from": "b", "to": "c"}, "top": {"from": "c", "to": "d"}, "left": {"from": "d", "to": "a"}},
                       "constraints": [{"type": "length", "line": "bottom", "value": "width"}, {"type": "length", "line": "left", "value": "height"}]}});
        v.docs[v.active].sketch.as_mut().unwrap().draft.choose(element);
        // `DATUM_ELEMENT_SHOT=file.png` saves a picture of the field and the preview.
        let shot = std::env::var_os("DATUM_ELEMENT_SHOT");
        let builder = egui_kittest::Harness::builder().with_size([600.0, 400.0]);
        let builder = if shot.is_some() { builder.wgpu() } else { builder };
        let mut h = builder.build_ui(|ui| {
            let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
            ui.painter().rect_filled(rect, 0.0, egui::Color32::from_rgb(235, 238, 242));
            let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
            v.sketch_input(ui, rect, &r, offset);
            if let Some(sk) = &v.docs[v.active].sketch {
                let painter = ui.painter().with_clip_rect(rect);
                sk.paint(&painter, rect);
                sk.draft.paint(sk, &painter, rect, &crate::i18n::I18n::default());
            }
        });
        // The two anchors are clicked first, then the sizes are asked by the first.
        for at in [egui::pos2(250.0, 150.0), egui::pos2(350.0, 250.0)] {
            h.hover_at(at);
            h.run();
            for pressed in [true, false] {
                h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
                h.run();
            }
        }
        h.get_by_label("width (1/2)");
        h.get_by_value("Element's values");
        if let Some(path) = shot {
            h.render().unwrap().save(path).unwrap();
        }
        // The anchors' clicks size what is not typed: the width is typed too.
        h.get_by_role(egui::accesskit::Role::TextInput).type_text("100");
        h.run();
        h.key_press(egui::Key::Tab);
        h.run();
        h.get_by_label("height (2/2)");
        h.get_by_role(egui::accesskit::Role::TextInput).type_text("7");
        h.run();
        h.key_press(egui::Key::Enter);
        h.run();
        h.key_press(egui::Key::Escape);
        h.run();
        drop(h);
        let sent: Vec<Request> = inbox.try_iter().collect();
        let edit = sent.iter().find_map(|r| if let Request::Command("edit_sketch", p) = r { Some(p.clone()) } else { None }).expect("placed");
        let lengths: Vec<&Json> = edit["add_constraints"].as_array().unwrap().iter().filter(|c| c["type"] == "length").map(|c| &c["value"]).collect();
        assert_eq!(lengths, [&json!(100.0), &json!(7.0)], "{edit}");
        let sk = v.docs[v.active].sketch.as_ref().unwrap();
        assert!(sk.draft.tool == Tool::Select && sk.field.is_none(), "Esc ends the command");
    }

    /// The whole plate kept in the library: its dimensions name w, h, pitch and hole, which the
    /// dialog lists to be put in order; Up moves one up. `DATUM_KEEP_SHOT=file.png` saves a picture.
    #[test]
    fn a_selection_kept_in_the_library() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("outline".into(), Context { id: session.graph().nodes()[0].id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.docs[v.active].entering = Some("outline".into());
        v.sync_sketch(v.active);
        let sk = v.docs[v.active].sketch.as_mut().unwrap();
        sk.selected = ["bottom", "right", "top", "left", "axis", "left_hole", "right_hole"].iter().map(|n| Pick::Curve(n.to_string())).collect();
        let element = sk.extract("Plate", Some(&sk.params)).unwrap();
        let names = |e: &Json| e["parameters"].as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        let first = names(&element);
        assert_eq!(first.len(), 4, "w, h, pitch, hole: {element}");
        v.keeping = Some(Keep::new(element));
        let shot = std::env::var_os("DATUM_KEEP_SHOT");
        let builder = egui_kittest::Harness::builder().with_size([560.0, 560.0]);
        let builder = if shot.is_some() { builder.wgpu() } else { builder };
        let mut h = builder.build_ui(|ui| v.keep(ui.ctx()));
        h.run();
        h.get_by_label("Asked in this order:");
        if let Some(path) = shot {
            h.render().unwrap().save(path).unwrap();
        }
        h.get_all_by_label("Up").nth(1).unwrap().click();
        h.run();
        // The second insertion point: Pick, then a click in the sketch.
        h.get_all_by_label("Pick").nth(1).unwrap().click();
        h.run();
        h.get_by_label("Click a point of the selection in the sketch · Esc cancels");
        drop(h);
        let k = v.keeping.as_mut().unwrap();
        let now = names(&k.element);
        assert_eq!((&now[0], &now[1]), (&first[1], &first[0]), "the second moved up");
        assert_eq!(k.picking, Some(1));
        let proposed = datum_model::library::anchors(&k.element)[0].clone();
        k.anchor(1, Some("b".into()));
        assert_eq!((&k.element["anchors"], &k.element["fit"]), (&json!([proposed, "b"]), &json!("stretch")), "{}", k.element);
        k.anchor(0, Some("b".into()));
        assert_eq!((&k.element["anchors"], k.element.get("fit")), (&json!(["b"]), None), "one point twice is one point");
    }

    /// Dimensions given as numbers (no model parameters at all): a tick asks one when placing,
    /// under the name typed beside it. `DATUM_KEEP_SHOT=file.png` saves a picture.
    #[test]
    fn a_dimension_ticked_is_asked() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        v.keeping = Some(Keep::new(json!({"name": "test", "anchors": ["p5"],
            "links": [{"constraint": {"type": "perpendicular", "lines": ["?", "l5"]}, "kind": "line"}],
            "sketch": {"points": {"p5": [0, 0], "p6": [-4, -8], "p7": [5, -11]},
                       "lines": {"l5": {"from": "p5", "to": "p6"}, "l6": {"from": "p6", "to": "p7"}},
                       "constraints": [{"type": "perpendicular", "lines": ["l5", "l6"]},
                                       {"type": "length", "line": "l5", "value": 8.900914}, {"type": "length", "line": "l6", "value": 6.62265}]}})));
        let shot = std::env::var_os("DATUM_KEEP_SHOT");
        let builder = egui_kittest::Harness::builder().with_size([560.0, 360.0]);
        let builder = if shot.is_some() { builder.wgpu() } else { builder };
        let mut h = builder.build_ui(|ui| v.keep(ui.ctx()));
        h.run();
        h.get_by_label("length l5").click();
        h.run();
        h.get_by_label("perpendicular ? l5 (? a line)");
        h.get_all_by_value("d1").next().unwrap().click();
        h.run();
        h.get_all_by_value("d1").next().unwrap().type_text("x");
        h.run();
        if let Some(path) = shot {
            h.render().unwrap().save(path).unwrap();
        }
        drop(h);
        let e = &v.keeping.as_ref().unwrap().element;
        assert_eq!(e["parameters"], json!([{"name": "d1x", "value": 8.900914}]), "{e}");
        assert_eq!(e["sketch"]["constraints"][1]["value"], "d1x");
        assert!(datum_model::library::check("sketch", e).is_ok());
    }

    /// The "Presets…" button of the keep dialog opens the presets in the table window, and closes it.
    #[test]
    fn the_keep_dialog_opens_the_presets_table() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        v.keeping = Some(Keep::new(json!({"name": "Plate", "parameters": [{"name": "w", "value": 100}], "presets": {"big": {"w": 200}}})));
        let mut h = egui_kittest::Harness::builder().with_size([560.0, 360.0]).build_ui(|ui| v.keep(ui.ctx()));
        h.run();
        h.get_by_label("Presets: 1");
        h.get_by_label("Presets…").click();
        h.run();
        drop(h);
        assert_eq!(v.docs[v.active].table.as_ref().map(|t| t.0), Some(crate::table::Source::Presets));
    }

    /// The library palette: a double click on an element starts placing it, a drag onto the
    /// sketch puts it where it is let go. `DATUM_PALETTE_SHOT=file.png` saves a picture.
    #[test]
    fn the_palette_places_by_double_click_and_drag() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("outline".into(), Context { id: session.graph().nodes()[0].id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.docs[v.active].entering = Some("outline".into());
        v.sync_sketch(v.active);
        let shot = std::env::var_os("DATUM_PALETTE_SHOT");
        let ui = |v: &mut Viewer, ui: &mut egui::Ui| {
            egui::Panel::right("datum_library").min_size(200.0).show(ui, |ui| v.palette(ui));
            egui::CentralPanel::default().show(ui, |ui| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.sketch_input(ui, rect, &r, offset);
            });
        };
        {
            // Frames of 1/60 s, as on a screen: kittest's own quarter second is longer than a
            // double click.
            let builder = egui_kittest::Harness::builder().with_size([800.0, 400.0]).with_step_dt(1.0 / 60.0);
            let builder = if shot.is_some() { builder.wgpu() } else { builder };
            let mut h = builder.build_ui(|u| ui(&mut v, u));
            h.run();
            if let Some(path) = &shot {
                h.render().unwrap().save(path).unwrap();
            }
            // A double click: two clicks within egui's double-click time.
            let item = h.get_by_label("Center rectangle");
            item.click();
            item.click();
            h.run();
        }
        assert_eq!(v.docs[v.active].sketch.as_ref().unwrap().draft.template.as_ref().map(|t| t["name"].clone()), Some(json!("Center rectangle")));
        {
            let mut h = egui_kittest::Harness::builder().with_size([800.0, 400.0]).build_ui(|u| ui(&mut v, u));
            h.run();
            let from = h.get_by_label("Rectangle").rect().center();
            h.drag_at(from);
            h.run();
            h.hover_at(egui::pos2(300.0, 200.0));
            h.run();
            h.drop_at(egui::pos2(300.0, 200.0));
            h.run();
        }
        let sk = v.docs[v.active].sketch.as_ref().unwrap();
        assert_eq!(sk.draft.template.as_ref().map(|t| t["name"].clone()), Some(json!("Rectangle")), "the dragged one is being placed");
        assert_eq!(sk.draft.tool, Tool::Template);
        assert!(sk.draft.clicks.is_empty(), "hangs at the cursor: the base point is not clicked yet");
        assert!(inbox.try_iter().all(|r| !matches!(r, Request::Command("edit_sketch", _))), "nothing placed yet");
    }

    /// The palette's groups (D259): an element of a subfolder is under its group's fold, the
    /// top's ones as they were; a filter opens the groups of matches and hides the others.
    #[test]
    fn the_palette_shows_the_groups() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        let a = folder("palette-groups", false);
        let piece = |name: &str| json!({"name": name, "anchors": ["a"], "sketch": {"points": {"a": [0, 0]}}});
        for (rel, name) in [("Плиты/Перегородки/plate.json", "Плита"), ("Косынки/gusset.json", "Косынка")] {
            let path = a.join("library/sketch").join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, piece(name).to_string()).unwrap();
        }
        v.open_project(a, false);
        let ui = |v: &mut Viewer, ui: &mut egui::Ui| {
            egui::Panel::right("datum_library").min_size(200.0).show(ui, |ui| v.palette(ui));
        };
        {
            let mut h = egui_kittest::Harness::builder().with_size([400.0, 600.0]).build_ui(|u| ui(&mut v, u));
            h.run();
            // The folds are there, their elements are not drawn until opened.
            h.get_by_label("Плиты");
            h.get_by_label("Косынки");
            assert!(h.query_by_label("Плита").is_none() && h.query_by_label("Rectangle").is_some(), "folded: only the top's elements");
        }
        {
            v.library_filter = "плита".into();
            let mut h = egui_kittest::Harness::builder().with_size([400.0, 600.0]).build_ui(|u| ui(&mut v, u));
            h.run();
            // A group of matches is open, its nested group too; the others are gone.
            h.get_by_label("Плита");
            assert!(h.query_by_label("Косынки").is_none(), "a group of no matches is not shown");
            assert!(h.query_by_label("Косынка").is_none());
        }
    }

    /// The plate's sketch in the window: the `button` of a constraint, then a click on each
    /// hole. `DATUM_CONSTRAIN_SHOT=file.png` saves a picture of the panel.
    /// A click on a face takes its contour on sheet metal alone: an ordinary part offers none.
    #[test]
    fn only_sheet_metal_has_contours_to_click() {
        let contours = |model: &str| {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models");
            let mut s = Session::default();
            s.execute("open", &json!({"path": dir.join(model).display().to_string()})).unwrap();
            picture(&s, None, None, &mut MeshCache::default()).contours
        };
        assert!(!contours("sheet_rims.json").is_empty());
        assert!(contours("drilled_plate.json").is_empty());
    }

    /// A viewer editing the sketch of the symmetric plate.
    fn sketching() -> (Viewer, std::sync::mpsc::Receiver<Request>) {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("outline".into(), Context { id: session.graph().nodes()[0].id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.docs[v.active].entering = Some("outline".into());
        v.sync_sketch(v.active);
        (v, inbox)
    }

    #[test]
    fn l_in_the_model_opens_the_loft_form() {
        let (mut v, _inbox) = viewer("loft-01-line.json");
        v.rules = vec![json!({"name":"Sheet","kind":"sheet"})];
        v.docs[v.active].next_rule = Some("Sheet".into());
        let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
        h.event(egui::Event::Key { key: egui::Key::L, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        h.run();
        drop(h);
        assert!(v.loft_is_picking() && v.docs[v.active].sketch.is_none());
        v.leave();
        assert!(v.docs[v.active].loft.is_none());
        v.reedit("loft");
        assert_eq!(v.edited_feature().as_deref(), Some("loft"));
    }

    #[test]
    fn the_toolbar_loft_starts_profile_picking_with_a_sheet_rule() {
        let (mut v, _) = viewer("loft-01-line.json");
        v.rules = vec![json!({"name":"Sheet","kind":"sheet"})];
        v.docs[v.active].next_rule = None;
        let label = v.i18n.label(Act::Loft).to_string();
        let mut h = egui_kittest::Harness::builder().with_size([900.0, 200.0]).build_ui_state(|ui, v: &mut Viewer| v.toolbar(ui), v);

        h.get_by_label(&label).click();
        h.run();
        assert!(!h.state().loft_is_picking());
        assert!(h.state().docs[h.state().active].contour_hint.is_some_and(|(_, _, act)| act == Act::Loft));

        h.state_mut().docs[0].next_rule = Some("Sheet".into());
        h.get_by_label(&label).click();
        h.run();
        assert!(h.state().loft_is_picking());
    }

    #[test]
    fn a_loft_can_pick_visible_arcs_and_uses_the_active_parts_rule() {
        let (mut v, _) = viewer("loft-04-concentric-arcs.json");
        let mut session = Session::default();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/loft-04-concentric-arcs.json");
        session.execute("open", &json!({"path": path})).unwrap();
        let picture = picture(&session, None, None, &mut MeshCache::default());
        let model = v.docs[v.active].model.as_mut().unwrap();
        model.scene = picture.scene;
        model.loft_profiles = picture.loft_profiles;
        model.inspect["parts"] = json!([{"part":"loft","rule":"Active"}]);
        v.rules = vec![json!({"name":"Next","kind":"sheet"}), json!({"name":"Active","kind":"sheet"})];
        v.docs[v.active].next_rule = Some("Next".into());
        assert_eq!(v.loft_toolbar_rule().as_deref(), Some("Next"));
        v.docs[v.active].part = Some("loft".into());
        assert_eq!(v.loft_toolbar_rule().as_deref(), Some("Active"));
        v.open_loft(egui::Pos2::ZERO);

        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let (anchor, radius) = sphere(&v.docs[v.active].model.as_ref().unwrap().scene);
        let (vp, _) = v.docs[v.active].camera.matrices(anchor, 800.0 / 600.0, radius);
        let project = |q| on_screen(&vp, q - anchor, rect);
        for name in ["sketch1", "sketch2"] {
            let model = v.docs[v.active].model.as_ref().unwrap();
            let profile = model.loft_profiles.iter().find(|p| p.name == name).unwrap();
            let hit = profile.screen(&project).map(|[a, b]| a + (b - a) * 0.5).find_map(|p| {
                let i = v.loft_profile_at(rect, p)?;
                (model.loft_profiles[i].name == name).then_some(i)
            });
            assert!(hit.is_some(), "{name} must be pickable");
            v.pick_loft_profile(name);
            assert!(!v.loft_can_pick(name));
        }
        assert!(!v.loft_is_picking());
    }

    /// The actions' keys in a sketch: L takes up the line, Shift+L does not; S, the model's key
    /// for a sketch, does nothing there.
    #[test]
    fn keys_in_a_sketch() {
        let (mut v, inbox) = sketching();
        let _ = inbox.try_iter().count();
        let mut press = |key, modifiers| {
            let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
            h.event(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
            h.run();
        };
        press(egui::Key::L, egui::Modifiers::SHIFT);
        press(egui::Key::S, egui::Modifiers::NONE);
        assert_eq!(v.docs[v.active].sketch.as_ref().map(|sk| sk.draft.tool), Some(Tool::Select));
        assert!(v.docs[v.active].picking.is_none() && inbox.try_iter().next().is_none(), "no other sketch");
        let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
        h.event(egui::Event::Key { key: egui::Key::L, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        h.run();
        drop(h);
        assert_eq!(v.docs[v.active].sketch.as_ref().map(|sk| sk.draft.tool), Some(Tool::Line));
    }

    /// A harness of the metadata window alone, as the window draws it.
    fn metadata_harness(v: Viewer) -> egui_kittest::Harness<'static, Viewer> {
        egui_kittest::Harness::builder().with_size([700.0, 500.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                let ctx = ui.ctx().clone();
                v.metadata_window(&ctx);
            },
            v,
        )
    }

    #[test]
    fn f12_positions_each_opening_at_the_cursor() {
        let (mut v, _) = sketching();
        v.docs[v.active].sketch.as_mut().unwrap().selected = vec![Pick::Curve("bottom".into())];
        let id = egui::Id::new(("datum_metadata", v.docs[v.active].id));
        let mut h = egui_kittest::Harness::builder().with_size([700.0, 500.0]).build_ui_state(
            |ui, (v, rect): &mut (Viewer, Option<egui::Rect>)| {
                v.shortcuts(ui);
                v.metadata_window(ui.ctx());
                *rect = ui.ctx().memory(|m| m.area_rect(id));
            },
            (v, None),
        );
        let cursor = egui::pos2(50.0, 70.0);
        h.event(egui::Event::PointerMoved(cursor));
        h.key_press(egui::Key::F12);
        h.run();
        let first = h.state().1.unwrap();
        assert!(first.min.distance(cursor) < 24.0, "{first:?}");
        h.event(egui::Event::PointerMoved(egui::pos2(695.0, 495.0)));
        h.key_press(egui::Key::F12);
        h.run();
        assert_eq!(h.state().1.unwrap().min, first.min);

        h.key_press(egui::Key::Escape);
        h.run();
        assert!(h.state().0.docs[0].metadata.is_none());
        h.hover_at(egui::pos2(695.0, 495.0));
        h.key_press(egui::Key::F12);
        h.run();
        let reopened = h.state().1.unwrap();
        assert!(reopened.min.x > first.min.x && reopened.min.y > first.min.y, "{reopened:?}");
        assert!(reopened.max.x <= 700.0 && reopened.max.y <= 500.0, "{reopened:?}");
    }

    /// F12 in a sketch with the lines selected opens the editor on them, sending nothing by
    /// itself; the selection made in the sketch afterwards is not taken for a target.
    #[test]
    fn f12_opens_metadata_on_the_selection() {
        let (mut v, inbox) = sketching();
        v.docs[v.active].sketch.as_mut().unwrap().selected =
            vec![Pick::Curve("bottom".into()), Pick::Curve("left_hole".into()), Pick::Point("h1".into())];
        let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
        h.event(egui::Event::Key { key: egui::Key::F12, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        h.run();
        drop(h);
        let form = v.docs[v.active].metadata.as_ref().expect("the editor opened");
        assert_eq!(form.targets, ["bottom", "left_hole", "h1"]);
        assert!(inbox.try_iter().next().is_none(), "opening sends no command");
        // A second F12 keeps the draft, and the sketch's selection changing does not retarget it.
        let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
        h.event(egui::Event::Key { key: egui::Key::F12, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        h.run();
        drop(h);
        v.docs[v.active].sketch.as_mut().unwrap().selected = vec![Pick::Curve("top".into())];
        assert_eq!(v.docs[v.active].metadata.as_ref().unwrap().targets, ["bottom", "left_hole", "h1"]);
    }

    #[test]
    fn f12_edits_stamp_settings_of_the_selected_sketch_feature() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        let d = &mut v.docs[v.active];
        d.tree.selected = Some("outline".into());
        d.model.as_mut().unwrap().inspect["features"][0]["metadata"] = json!({"stamp.section_side": "outer", "stamp.cut": "flat", "note": 42});
        let mut h = egui_kittest::Harness::builder().with_size([700.0, 500.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                v.metadata_window(ui.ctx());
            },
            v,
        );
        press(&mut h, egui::Key::F12);
        h.run();
        h.get_by_value("Outside").click();
        h.run();
        h.get_by_label("Inside").click();
        h.run();
        h.get_by_value("Cuts on flat pattern").click();
        h.run();
        h.get_by_label("Cut by tool").click();
        h.run();
        h.get_by_label("OK").click();
        h.run();
        let sent: Vec<Json> = inbox.try_iter().filter_map(|r| if let Request::Command("edit_metadata", p) = r { Some(p) } else { None }).collect();
        assert_eq!(
            sent,
            [json!({"name": "outline", "target": "feature", "set": {"stamp.section_side": "inner", "stamp.cut": "tool"}, "remove": []})]
        );
    }

    /// On a clean sketch F12 opens a form that takes the selection made in the sketch while it is
    /// open; a second F12 does the same for a form still without targets.
    #[test]
    fn a_form_without_targets_takes_the_selection_made_in_the_sketch() {
        let (mut v, _inbox) = sketching();
        {
            let sk = v.docs[v.active].sketch.as_mut().unwrap();
            sk.selected.clear();
            sk.json["sketch"]["metadata"] = Json::Null;
        }
        v.open_metadata(egui::Pos2::ZERO);
        assert!(v.docs[v.active].metadata.as_ref().is_some_and(|f| f.targets.is_empty() && f.marked.is_empty()));
        // The window is open; a curve selected in the sketch becomes its target.
        v.docs[v.active].sketch.as_mut().unwrap().selected = vec![Pick::Curve("bottom".into())];
        let mut h = metadata_harness(v);
        h.run();
        assert_eq!(h.state().docs[h.state().active].metadata.as_ref().unwrap().targets, ["bottom"]);
    }

    /// A second F12 fills a form that is still without targets, and leaves one with targets alone.
    #[test]
    fn a_second_f12_only_fills_a_form_without_targets() {
        let (mut v, _inbox) = sketching();
        v.docs[v.active].sketch.as_mut().unwrap().selected.clear();
        v.open_metadata(egui::Pos2::ZERO);
        assert!(v.docs[v.active].metadata.as_ref().is_some_and(|f| f.targets.is_empty()));
        v.docs[v.active].sketch.as_mut().unwrap().selected = vec![Pick::Curve("top".into())];
        let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
        h.event(egui::Event::Key { key: egui::Key::F12, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        h.run();
        drop(h);
        assert_eq!(v.docs[v.active].metadata.as_ref().unwrap().targets, ["top"]);
        v.docs[v.active].sketch.as_mut().unwrap().selected = vec![Pick::Curve("bottom".into())];
        let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
        h.event(egui::Event::Key { key: egui::Key::F12, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        h.run();
        drop(h);
        assert_eq!(v.docs[v.active].metadata.as_ref().unwrap().targets, ["top"], "a begun draft is not retargeted");
    }

    /// Leaving the sketch, or entering another, closes the metadata editor.
    #[test]
    fn leaving_a_sketch_closes_the_metadata_editor() {
        let (mut v, _inbox) = sketching();
        v.open_metadata(egui::Pos2::ZERO);
        assert!(v.docs[v.active].metadata.is_some());
        v.leave();
        assert!(v.docs[v.active].metadata.is_none(), "leave closes it");
        let (mut v, _inbox) = viewer_in_sketch();
        v.open_metadata(egui::Pos2::ZERO);
        assert!(v.docs[v.active].metadata.is_some());
        v.enter("other".into());
        assert!(v.docs[v.active].metadata.is_none(), "enter closes it");
    }

    /// Without a selection F12 lists the marked curves; one picked is edited, and Apply sends one
    /// `edit_metadata` with the changed value.
    #[test]
    fn the_metadata_editor_changes_a_marked_curve() {
        let (mut v, inbox) = sketching();
        {
            let sk = v.docs[v.active].sketch.as_mut().unwrap();
            sk.selected.clear();
            sk.json["sketch"]["metadata"] = json!({"bottom": {"note": "old"}, "top": {"stamp.role": "cut"}});
        }
        v.open_metadata(egui::Pos2::ZERO);
        let form = v.docs[v.active].metadata.as_ref().unwrap();
        assert!(form.targets.is_empty() && form.marked == ["bottom", "top"], "{:?}", form.marked);
        let mut h = metadata_harness(v);
        h.run();
        h.get_by_label("bottom").click();
        h.run();
        let form = h.state().docs[h.state().active].metadata.as_ref().expect("still open");
        assert_eq!(form.targets, ["bottom"]);
        assert_eq!(form.values.get("note").map(String::as_str), Some("\"old\""), "the existing value shown");
        h.state_mut().docs[0].metadata.as_mut().unwrap().values.insert("note".into(), "42".into());
        h.get_by_label("OK").click();
        h.run();
        assert!(h.state().docs[h.state().active].metadata.is_none(), "applied, the window closes");
        let sent: Vec<Json> = inbox.try_iter().filter_map(|r| if let Request::Command("edit_metadata", p) = r { Some(p) } else { None }).collect();
        assert_eq!(sent.len(), 1, "one Apply, one command");
        assert_eq!(sent[0], json!({"name": "outline", "elements": ["bottom"], "set": {"note": 42}, "remove": []}));
    }

    /// Escape closes the editor without sending the draft; a mixed value is shown as none of the
    /// targets' own, and typing nothing changes nothing.
    #[test]
    fn escape_closes_metadata_and_a_mixed_value_is_honest() {
        let (mut v, inbox) = sketching();
        {
            let sk = v.docs[v.active].sketch.as_mut().unwrap();
            sk.selected = vec![Pick::Curve("bottom".into()), Pick::Curve("top".into())];
            sk.json["sketch"]["metadata"] = json!({"bottom": {"note": "a"}, "top": {"note": "b", "stamp.role": "cut"}});
        }
        v.open_metadata(egui::Pos2::ZERO);
        let form = v.docs[v.active].metadata.as_ref().unwrap();
        assert!(form.mixed.contains("note"), "the targets disagree");
        assert_eq!(form.values.get("note").map(String::as_str), Some(""), "no false common value");
        assert!(form.mixed.contains("stamp.role"), "on one target only");
        assert_eq!(form.values.get("stamp.role").map(String::as_str), Some(""), "no false common value");
        assert!(v.apply_metadata().is_err(), "nothing typed, nothing to change");
        assert!(inbox.try_iter().next().is_none());
        // Typed, it is set on every target; Escape drops it.
        v.docs[v.active].metadata.as_mut().unwrap().values.insert("note".into(), "7".into());
        let mut h = metadata_harness(v);
        h.run();
        h.key_press(egui::Key::Escape);
        h.run();
        assert!(h.state().docs[h.state().active].metadata.is_none(), "Escape closes it");
        assert!(inbox.try_iter().next().is_none(), "the draft is not sent");
    }

    /// A preset fills the draft's properties and is sent as an ordinary `edit_metadata.set`: the
    /// model keeps the values, not a reference to the preset.
    #[test]
    fn a_preset_fills_the_properties_to_send() {
        let (mut v, inbox) = sketching();
        v.docs[v.active].sketch.as_mut().unwrap().selected = vec![Pick::Curve("bottom".into())];
        v.open_metadata(egui::Pos2::ZERO);
        let form = v.docs[v.active].metadata.as_mut().unwrap();
        form.presets.push(super::forms::Preset {
            id: "mine".into(),
            label: "Mine".into(),
            set: json!({"stamp.role": "cut"}).as_object().unwrap().clone(),
        });
        assert!(form.use_preset("mine"));
        assert_eq!(form.values.get("stamp.role").map(String::as_str), Some("\"cut\""));
        assert_eq!(form.initial.get("stamp.role"), None, "a preset is typed over, so it is set");
        v.apply_metadata().unwrap();
        let sent: Vec<Json> = inbox.try_iter().filter_map(|r| if let Request::Command("edit_metadata", p) = r { Some(p) } else { None }).collect();
        assert_eq!(sent, [json!({"name": "outline", "elements": ["bottom"], "set": {"stamp.role": "cut"}, "remove": []})]);
    }

    /// N with a circle selected takes up the polygon; with nothing selected it does nothing, as
    /// the polygon goes on a circle or an arc alone.
    #[test]
    fn n_takes_up_the_polygon_on_a_circle() {
        let (mut v, inbox) = sketching();
        let _ = inbox.try_iter().count();
        fn press(v: &mut Viewer, key: egui::Key) {
            let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
            h.event(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
            h.run();
        }
        press(&mut v, egui::Key::N);
        assert_eq!(v.docs[v.active].sketch.as_ref().map(|sk| sk.draft.tool), Some(Tool::Select), "nothing selected");
        v.docs[v.active].sketch.as_mut().unwrap().selected = vec![Pick::Curve("left_hole".into())];
        press(&mut v, egui::Key::N);
        assert_eq!(v.docs[v.active].sketch.as_ref().map(|sk| sk.draft.tool), Some(Tool::Polygon));
    }

    /// A polygon's group badge clicked opens the sides form; Done with a new count rebuilds the
    /// polygon in the same group and sends it.
    #[test]
    fn a_polygons_badge_changes_its_sides() {
        let (mut v, inbox) = sketching();
        let _ = inbox.try_iter().count();
        let sk = v.docs[v.active].sketch.as_mut().unwrap();
        sk.selected = vec![Pick::Curve("left_hole".into())];
        let p = crate::polygon::plan(sk, &(json!(6), 6.0)).expect("a polygon");
        sk.apply(p);
        let group = sk.json["sketch"]["groups"].as_object().unwrap().keys().next().unwrap().clone();
        assert_eq!(crate::polygon::sides_of(sk, &group), Some(6));
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).with_step_dt(1.0 / 60.0).build_ui_state(
            |ui, v: &mut Viewer| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.sketch_input(ui, rect, &r, offset);
                v.sketch_menu(ui.ctx());
            },
            v,
        );
        h.run();
        let badge = h.state().docs[h.state().active]
            .sketch
            .as_ref()
            .unwrap()
            .badges(400.0)
            .into_iter()
            .find(|b| b.pick == Pick::Group(group.clone()))
            .expect("the polygon's badge");
        let at = egui::pos2(300.0 + badge.at.0 as f32, 200.0 + badge.at.1 as f32);
        h.hover_at(at);
        h.step();
        let button = |h: &mut egui_kittest::Harness<Viewer>, pressed| {
            h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
            h.step();
        };
        button(&mut h, true);
        button(&mut h, false);
        let Some(Menu::Polygon { sides, .. }) = &mut h.state_mut().docs[0].menu else { panic!("the polygon's form") };
        assert_eq!(sides, "6");
        *sides = "4".into();
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(h.state().docs[h.state().active].menu.is_none(), "Done closes the form");
        let p = inbox
            .try_iter()
            .find_map(|r| match r {
                Request::Command("edit_sketch", p) => Some(p),
                _ => None,
            })
            .expect("the edit_sketch sent");
        assert_eq!(p["groups"][&group].as_array().unwrap().len(), 9, "four vertices, four sides, the circle");
        assert_eq!(p["points"].as_object().unwrap().values().filter(|v| v.is_null()).count(), 6, "the six old vertices go");
        let sk = h.state().docs[h.state().active].sketch.as_ref().unwrap();
        assert_eq!(crate::polygon::sides_of(sk, &group), Some(4), "the same group, four sides now");
    }

    /// Placing a library element, the mirror tool's key flips the element; it does not take the
    /// tool up, and the element stays the one being placed (D258).
    #[test]
    fn the_mirror_key_flips_the_element_being_placed() {
        let (mut v, inbox) = sketching();
        let _ = inbox.try_iter().count();
        v.docs[v.active].sketch.as_mut().unwrap().draft.choose(json!({"name": "Dot", "anchors": ["a"],
            "sketch": {"points": {"a": [0, 0], "b": [1, 0]}, "lines": {"l": {"from": "a", "to": "b"}}}}));
        assert!(!v.docs[v.active].sketch.as_ref().unwrap().draft.mirror);
        let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
        h.event(egui::Event::Key { key: egui::Key::M, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        h.run();
        drop(h);
        let sk = v.docs[v.active].sketch.as_ref().unwrap();
        assert!(sk.draft.mirror, "M flips the element being placed");
        assert_eq!(sk.draft.tool, Tool::Template, "the mirror tool is not taken up");
        assert!(sk.draft.template.is_some(), "still the same element");
    }

    /// A key moved in the settings: the action runs by the new one, no longer by its default.
    #[test]
    fn a_key_moved() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        v.keys.set(Act::Undo, Some(egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::F2)));
        let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
        let press = |key, modifiers| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
        h.event(press(egui::Key::Z, egui::Modifiers::COMMAND));
        h.run();
        drop(h);
        assert!(inbox.try_iter().next().is_none(), "Ctrl+Z no more");
        let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
        h.event(press(egui::Key::F2, egui::Modifiers::NONE));
        h.run();
        drop(h);
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("undo", _))), "F2 undoes");
    }

    /// The tree of a model whose `outline` is titled "Plate", and the requests it sends; the keys
    /// and the rows run as in the window.
    fn titled_tree() -> (egui_kittest::Harness<'static, Viewer>, std::sync::mpsc::Receiver<Request>) {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        v.docs[v.active].model.as_mut().unwrap().inspect["features"][0]["title"] = json!("Plate");
        let h = egui_kittest::Harness::builder().with_size([400.0, 300.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                v.features_section(ui);
            },
            v,
        );
        (h, inbox)
    }

    fn titles(inbox: &std::sync::mpsc::Receiver<Request>) -> Vec<Json> {
        inbox.try_iter().filter_map(|r| if let Request::Command("set_title", p) = r { Some(p) } else { None }).collect()
    }

    fn press(h: &mut egui_kittest::Harness<'_, Viewer>, key: egui::Key) {
        h.event(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        h.run();
    }

    #[test]
    fn tree_geometry_and_viewport_selection_share_feature_names() {
        use datum_math::Vec3;

        let (mut v, _) = viewer("symmetric_plate.json");
        let mut session = Session::default();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": path})).unwrap();
        session
            .execute(
                "add",
                &json!({"name": "loose", "op": "sketch", "sketch": {
                    "points": {"a": [140, 10], "b": [160, 10]},
                    "lines": {"side": {"from": "a", "to": "b"}}, "constraints": []
                }}),
            )
            .unwrap();
        let pic = picture(&session, None, None, &mut MeshCache::default());
        let d = &mut v.docs[0];
        let m = d.model.as_mut().unwrap();
        m.scene = pic.scene;
        m.bodies = pic.bodies;
        m.feature_values = pic.feature_values;
        m.shown_sketches = pic.shown_sketches;
        m.spots = pic.spots;
        assert!(!m.shown_sketches.iter().any(|n| n == "outline"));
        m.update_feature_outline(Some("outline"));
        let outline = m.feature_outline.as_ref().unwrap();
        assert_eq!(outline.name, "outline");
        assert!(outline.lines.len() > 4 && !outline.points.is_empty(), "a consumed sketch still shows its curves and points");
        m.update_feature_outline(Some("plate"));
        assert!(!m.feature_outline.as_ref().unwrap().lines.is_empty());
        m.update_feature_outline(None);
        assert!(m.feature_outline.is_none());

        d.camera.set(Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0));
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 400.0));
        d.camera.fit(m.scene.bounds, 2.0);
        let (anchor, radius) = sphere(&m.scene);
        let (vp, _) = d.camera.matrices(anchor, 2.0, radius);
        for (point, expected) in [(Vec3::new(150.0, 10.0, 0.0), "loose"), (Vec3::new(40.0, 20.0, 0.0), "plate")] {
            v.docs[0].selection_mode = if expected == "loose" { SelectionMode::Elements } else { SelectionMode::Bodies };
            let hit = v.model_selection_at(rect, on_screen(&vp, point - anchor, rect).unwrap());
            let expected = if expected == "loose" { ModelSelection::Element(expected.into()) } else { ModelSelection::Body(expected.into()) };
            assert!(hit == Some(expected));
        }
    }

    #[test]
    fn model_selection_distinguishes_an_operation_its_body_and_an_origin_plane() {
        use datum_math::Vec3;

        let (mut v, _) = viewer("pocket_boss.json");
        let mut session = Session::default();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/pocket_boss.json");
        session.execute("open", &json!({"path": path.display().to_string()})).unwrap();
        let pic = picture(&session, None, None, &mut MeshCache::default());
        let d = &mut v.docs[0];
        let m = d.model.as_mut().unwrap();
        m.scene = pic.scene;
        m.bodies = pic.bodies;
        m.feature_values = pic.feature_values;
        let mesh = &m.scene.bodies[0];
        assert!(mesh.faces.iter().any(|&id| m.face_element(id) == Some("pockets")));
        assert!(mesh.faces.iter().any(|&id| m.face_element(id) == Some("plate")));

        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 400.0));
        d.camera.set(Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0));
        d.camera.fit(m.scene.bounds, 2.0);
        let (anchor, radius) = sphere(&m.scene);
        let (vp, _) = d.camera.matrices(anchor, 2.0, radius);
        let outside = on_screen(&vp, Vec3::new(-5.0, 10.0, 0.0) - anchor, rect).unwrap();
        assert!(v.model_selection_at(rect, outside).is_none());
        v.docs[0].selection_mode = SelectionMode::Auxiliary;
        let plane = v.model_selection_at(rect, outside);
        assert!(matches!(plane, Some(ModelSelection::Origin(_))));
        v.select_model_object(plane.clone(), false);
        assert_eq!(v.docs[0].model_selection.len(), 1);
        v.select_model_object(plane, true);
        assert!(v.docs[0].model_selection.is_empty());
    }

    #[test]
    fn model_edge_selection_toggles_straight_and_curved_edges_by_topology_id() {
        use datum_math::Vec3;

        let file = "symmetric_plate.json";
        let (mut v, inbox) = viewer(file);
        let mut session = Session::default();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models").join(file);
        session.execute("open", &json!({"path": path})).unwrap();
        let pic = picture(&session, None, None, &mut MeshCache::default());
        let d = &mut v.docs[0];
        d.selection_mode = SelectionMode::Edges;
        let m = d.model.as_mut().unwrap();
        m.inspect = pic.inspect;
        m.scene = pic.scene;
        m.bodies = pic.bodies;
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 400.0));
        d.camera.set(Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0));
        d.camera.fit(m.scene.bounds, 2.0);
        let (anchor, radius) = sphere(&m.scene);
        let (vp, _) = d.camera.matrices(anchor, 2.0, radius);
        let mesh = &m.scene.bodies[0];
        let targets = [false, true].map(|curved| {
            let (&id, range) =
                mesh.edge_ranges.iter().find(|(_, range)| (range.len() > 1) == curved && mesh.edges[range.start].iter().all(|p| p.z == 4.0)).unwrap();
            let [a, b] = mesh.edges[range.start + range.len() / 2];
            let cursor = on_screen(&vp, (a + b) * 0.5 - anchor, rect).unwrap();
            (id, cursor)
        });
        for (i, (id, cursor)) in targets.into_iter().enumerate() {
            let hit = v.model_selection_at(rect, cursor);
            assert!(hit == Some(ModelSelection::Edge("plate".into(), id)), "edge {id:?}");
            v.select_model_object(hit, i > 0);
        }
        assert_eq!(v.docs[0].model_selection.len(), 2);
        v.select_model_object(v.model_selection_at(rect, targets[1].1), true);
        assert!(v.docs[0].model_selection == [ModelSelection::Edge("plate".into(), targets[0].0)]);
        v.select_model_object(v.model_selection_at(rect, targets[1].1), true);
        let expected = json!({
            "name": "group1", "body": "plate", "edges": targets.map(|(id, _)| format!("{id:?}")), "editing": false
        });
        let mut h = egui_kittest::Harness::builder().build_ui_state(|ui, v: &mut Viewer| v.shortcuts(ui), v);
        h.key_press(egui::Key::G);
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("feature_group", p) if p == expected)));
    }

    #[test]
    fn e_opens_the_flange_form_for_a_tangent_edge_group() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
        let mut session = Session::default();
        session.execute("open", &json!({"path": path})).unwrap();
        session.execute("remove", &json!({"name": "blank1"})).unwrap();
        session.execute("remove", &json!({"name": "flange1"})).unwrap();
        let pic = picture(&session, None, None, &mut MeshCache::default());
        let (mut v, inbox) = viewer("bend_round_plate.json");
        let d = &mut v.docs[0];
        d.camera.set(datum_math::Vec3::new(1.0, 0.0, 0.0), datum_math::Vec3::new(0.0, 0.0, 1.0));
        d.fitted = false;
        d.selection_mode = SelectionMode::Elements;
        let m = d.model.as_mut().unwrap();
        m.scene = pic.scene;
        m.shown_sketches = pic.shown_sketches;
        m.inspect = pic.inspect;
        m.bodies = pic.bodies;
        m.begun = pic.begun;
        m.feature_values = pic.feature_values;
        let sheet = session.value("plate1").unwrap().body().unwrap();
        let mut ids: Vec<_> = m.edge_group("group1").unwrap().1.collect();
        let ordered = datum_ops::flange_path(sheet, &ids).unwrap();
        assert_eq!(ordered.half_edges.len(), 4);
        ids.reverse();
        assert_eq!(datum_ops::flange_path(sheet, &ids).unwrap(), ordered);
        let id = |h| sheet.edges()[sheet.half_edges()[h as usize].edge as usize].id;
        assert!(datum_ops::flange_path(sheet, &[id(ordered.half_edges[0]), id(ordered.half_edges[2])]).is_err());

        v.select_model_object(Some(ModelSelection::Element("group1".into())), false);
        let mut h = egui_kittest::Harness::builder().with_size([1000.0, 600.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                v.viewport(ui, None);
                v.flange_window(ui.ctx());
            },
            v,
        );
        h.key_press(egui::Key::E);
        h.run();
        let (group, result) = h.state().docs[0].flange.as_ref().unwrap().path.as_ref().unwrap();
        assert_eq!(group, "group1");
        assert_eq!(result.as_ref().unwrap(), &ordered);
        h.get_by_label("Straight length");
        let dimensional = json!({
            "name": "flange1", "op": "flange", "path": true, "inputs": ["plate1", "group1"], "height": 20.0, "flip": false
        });
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("add", p))) if p == dimensional)));
        let profile = session.value("sketch3").unwrap().sketch().unwrap();
        let points = datum_ops::flange_profile(sheet, &ordered, profile).unwrap();
        assert_eq!(points.len(), 2);
        let segment = points[1] - points[0];
        assert!((segment.dot(segment).sqrt() - 20.0).abs() < 1e-8);

        let mut dimensional_trial = dimensional;
        // The reference fixture supplies its radius directly, while the window uses the sheet rule.
        dimensional_trial["radius"] = json!(2.0);
        assert!(session.trial("add", &dimensional_trial, |_, reply| previewed(reply.clone(), &dimensional_trial["name"])).unwrap().is_ok());

        let d = &h.state().docs[0];
        let rect = d.viewport;
        let (anchor, radius) = sphere(&d.model.as_ref().unwrap().scene);
        let (vp, _) = d.camera.matrices(anchor, f64::from(rect.width() / rect.height()), radius);
        let cursor = on_screen(&vp, (points[0] + points[1]) * 0.5 - anchor, rect).unwrap();

        h.get_by_label("Pick sketch").click();
        h.run();
        assert!(h.state().docs[0].flange.as_ref().unwrap().picking_profile);
        click_with(&mut h, cursor, egui::Modifiers::NONE);
        assert_eq!(h.state().docs[0].flange.as_ref().unwrap().profile_sketch, "sketch3");
        h.get_by_label("Segments in profile: 1");
        h.get_by_label("Pick another sketch").click();
        h.run();
        h.key_press(egui::Key::Escape);
        h.run();
        assert!(!h.state().docs[0].flange.as_ref().unwrap().picking_profile);
        assert_eq!(h.state().docs[0].flange.as_ref().unwrap().profile_sketch, "sketch3");
        h.get_by_label("Cancel").click();
        h.run();

        click_with(&mut h, cursor, egui::Modifiers::CTRL);
        assert_eq!(h.state().selected_flange_path(), Some(("group1", Some("sketch3"))));
        h.state_mut().docs[0].model_selection.reverse();
        h.key_press(egui::Key::E);
        h.run();
        assert_eq!(h.state().docs[0].flange.as_ref().unwrap().profile_sketch, "sketch3");
        assert!(h.state().docs[0].picking.is_none());
        let profiled = json!({
            "name": "flange1", "op": "flange", "path": true, "inputs": ["plate1", "group1", "sketch3"], "flip": false
        });
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(sent.iter().any(|r| matches!(r, Request::Preview(Some(("add", p))) if *p == profiled)));
        assert!(!sent.iter().any(|r| matches!(r, Request::Command("add", _))));
        let mut profiled_trial = profiled.clone();
        profiled_trial["radius"] = json!(2.0);
        let reply = session.execute("add", &profiled_trial).unwrap();
        let preview = previewed(reply, &profiled["name"]);
        assert!(preview.is_ok(), "{preview:?}");
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((profiled.clone(), preview));
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("add", p) if p == profiled)));
        let pic = picture(&session, None, None, &mut MeshCache::default());
        let model = h.state_mut().docs[0].model.as_mut().unwrap();
        model.inspect = pic.inspect;
        model.bodies = pic.bodies;
        model.begun = pic.begun;
        model.feature_values = pic.feature_values;
        model.ends = pic.ends;
        assert!(!model.ends.is_empty(), "ordinary edge targets are still available after a path flange");
        assert!(h.state().selected_flange_path().is_none(), "the old input body's group cannot take the next E");
        h.key_press(egui::Key::E);
        h.run();
        assert!(h.state().docs[0].picking == Some(Purpose::Flange));
        let edge = h.state().docs[0].model.as_ref().unwrap().ends[0].1;
        let trial = json!({"name": "flange2", "op": "flange", "inputs": ["flange1"],
            "edges": [format!("{edge:?}")], "height": 20.0, "radius": 2.0});
        let normal_flange = session.trial("add", &trial, |_, reply| previewed(reply.clone(), &trial["name"])).unwrap();
        assert!(normal_flange.is_ok(), "{normal_flange:?}");

        h.state_mut().docs[0].flange_edges = vec![("flange1".into(), edge)];
        h.key_press(egui::Key::E);
        h.run();
        assert!(h.state().docs[0].flange.as_ref().is_some_and(|form| form.path.is_none()));
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("add", p))) if p["edges"] == json!([format!("{edge:?}")]))));
        h.state_mut().docs[0].model.as_mut().unwrap().inspect = session.inspect();
        h.state_mut().docs[0].model.as_mut().unwrap().preview = None;
        h.state_mut().reedit("flange1");
        h.run();
        let form = h.state().docs[0].flange.as_ref().unwrap();
        assert!(form.editing);
        assert_eq!(form.path.as_ref().unwrap().0, "group1");
        assert_eq!(form.profile_sketch, "sketch3");
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("edit", p))) if p == profiled)));
    }

    #[test]
    fn picking_path_flange_profile_from_the_tree() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
        let mut session = Session::default();
        session.execute("open", &json!({"path": path})).unwrap();
        session.execute("remove", &json!({"name": "blank1"})).unwrap();
        session.execute("remove", &json!({"name": "flange1"})).unwrap();
        let pic = picture(&session, None, None, &mut MeshCache::default());
        let (mut v, _) = viewer("bend_round_plate.json");
        let m = v.docs[0].model.as_mut().unwrap();
        m.inspect = pic.inspect;
        m.bodies = pic.bodies;
        m.feature_values = pic.feature_values;
        v.select_model_object(Some(ModelSelection::Element("group1".into())), false);
        let mut h = egui_kittest::Harness::builder().with_size([1000.0, 600.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                v.features_section(ui);
                v.flange_window(ui.ctx());
            },
            v,
        );
        h.key_press(egui::Key::E);
        h.run();
        h.get_by_label("Pick sketch").click();
        h.run();
        assert!(h.state().docs[0].flange.as_ref().unwrap().picking_profile);
        h.get_by_label_contains("sketch3").click();
        h.run();
        let form = h.state().docs[0].flange.as_ref().unwrap();
        assert!(!form.picking_profile);
        assert_eq!(form.profile_sketch, "sketch3");
    }

    #[test]
    fn ctrl_selecting_group_and_sketch_in_tree_prefills_profile_even_after_mode_switch() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
        let mut session = Session::default();
        session.execute("open", &json!({"path": path})).unwrap();
        session.execute("remove", &json!({"name": "blank1"})).unwrap();
        session.execute("remove", &json!({"name": "flange1"})).unwrap();
        let pic = picture(&session, None, None, &mut MeshCache::default());
        let (mut v, _) = viewer("bend_round_plate.json");
        let m = v.docs[0].model.as_mut().unwrap();
        m.inspect = pic.inspect;
        m.bodies = pic.bodies;
        m.feature_values = pic.feature_values;

        let mut h = egui_kittest::Harness::builder().with_size([1000.0, 600.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                v.features_section(ui);
                v.flange_window(ui.ctx());
            },
            v,
        );
        h.get_by_label_contains("sketch3").click();
        h.run();
        // Simulate mode switch / 3D clear leaving tree selection intact.
        h.state_mut().docs[0].model_selection.clear();
        h.get_by_label_contains("group1").click_modifiers(egui::Modifiers::CTRL);
        h.run();
        h.key_press(egui::Key::E);
        h.run();
        let form = h.state().docs[0].flange.as_ref().unwrap();
        assert_eq!(form.path.as_ref().unwrap().0, "group1");
        assert_eq!(form.profile_sketch, "sketch3");
    }

    #[test]
    fn a_round_sheet_bend_selects_the_moving_panel_and_its_rim_together() {
        let file = "bend_round_plate.json";
        let (mut v, _) = viewer(file);
        let mut session = Session::default();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models").join(file);
        session.execute("open", &json!({"path": path.display().to_string()})).unwrap();
        let pic = picture(&session, None, None, &mut MeshCache::default());
        let m = v.docs[0].model.as_mut().unwrap();
        m.scene = pic.scene;
        m.bodies = pic.bodies;
        m.feature_values = pic.feature_values;
        let bent = m.feature_values["bend1"].body().unwrap();
        let plate = m.feature_values["plate1"].body().unwrap();

        let mut split_rim_stays_with_plate = false;
        let mut reused_rim_moves_with_bend = false;
        for face in bent.faces() {
            let owner = m.face_element(face.id);
            match face.surface {
                datum_brep::Surface::Cylinder(c) if c.axis.x == 0.0 && c.axis.y == 0.0 => {
                    assert_eq!(owner, Some("plate1"), "a vertical rim is on the fixed panel");
                    split_rim_stays_with_plate |= !plate.faces().iter().any(|original| original.id == face.id);
                }
                datum_brep::Surface::Cylinder(_) | datum_brep::Surface::Wall(_) => {
                    assert_eq!(owner, Some("bend1"), "a rotated rim or the bend surface follows the bend");
                    reused_rim_moves_with_bend |= plate.faces().iter().any(|original| original.id == face.id);
                }
                _ => {}
            }
        }
        assert!(split_rim_stays_with_plate);
        assert!(reused_rim_moves_with_bend);
    }

    #[test]
    fn two_tree_sketches_create_a_stamp_and_save_it_in_parts() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        let project = project_root("stamp-library");
        v.project = Some(project.clone());
        let m = v.docs[0].model.as_mut().unwrap();
        let features = m.inspect["features"].as_array_mut().unwrap();
        let mut boundary = features[0].clone();
        boundary["name"] = json!("boundary");
        features.push(boundary);
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 450.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                v.features_section(ui);
                v.keep(ui.ctx());
            },
            v,
        );
        h.get_by_label("outline  ·  sketch").click();
        h.run();
        let boundary = h.get_by_label("boundary  ·  sketch").rect().center();
        click_with(&mut h, boundary, egui::Modifiers::CTRL);
        press(&mut h, egui::Key::C);
        assert!(
            inbox.try_iter().any(|r| matches!(r, Request::Command("create_stamp", p) if p == json!({"section": "outline", "boundary": "boundary"})))
        );

        let model: Json = serde_json::from_str(include_str!("../../../tests/models/stamp-tongue-straight.json")).unwrap();
        let part = model["features"].as_array().unwrap().iter().find(|f| f["op"] == "component").unwrap()["part"].clone();
        let name = part["name"].as_str().unwrap().to_string();
        let v = h.state_mut();
        let mut answer = v.docs[0].model.take().unwrap();
        let definition: datum_ops::PartDef = serde_json::from_value(part.clone()).unwrap();
        let form = definition.forming_preview().unwrap();
        answer.stamp = Some((part, StampPreview::new(&form, &mut MeshCache::default())));
        v.took(0, answer);
        h.run();
        let label = h.get_by_label("Reference sheet · thickness 0.5 mm").rect();
        h.get_by_label("Drag to rotate · scroll to zoom");
        h.hover_at(label.center_bottom() + egui::vec2(0.0, 30.0));
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, 40.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        });
        h.run();
        let pose = h.state().keeping.as_ref().unwrap().preview.as_ref().unwrap().pose().unwrap();
        assert!(pose["zoom"].as_f64().unwrap() < 1.0);
        h.get_by_label("Save").click();
        h.run();

        assert!(h.state().keeping.is_none());
        assert!(h.state().stamp_thumbnails.values().flatten().any(|image| image.size() == StampPreview::THUMBNAIL_SIZE));
        let record = h.state().stamps.iter().find(|entry| entry.name() == name).unwrap();
        let saved_zoom = record.element["thumbnail"]["zoom"].as_f64().unwrap();
        assert!(saved_zoom <= pose["zoom"].as_f64().unwrap());
        let mut restored = StampPreview::new(&form, &mut MeshCache::default()).unwrap();
        restored.restore(&record.element["thumbnail"]);
        assert!((restored.pose().unwrap()["zoom"].as_f64().unwrap() - saved_zoom).abs() <= f64::EPSILON);
        assert!(project.join("library/part").join(datum_model::library::file_name(&name)).is_file());
        assert!(crate::dock::is_open(&h.state().dock, crate::dock::Pane::Library));
    }

    #[test]
    fn opening_a_sheet_shows_the_stamp_library_even_if_the_sheet_failed() {
        let (mut v, _) = viewer("stamp-dimple-sphere.json");
        let project = project_root("stamp-library-on-open");
        v.project = Some(project.clone());
        let mut answer = v.docs[0].model.take().unwrap();
        let part = &answer.inspect["features"][3]["part"];
        datum_model::library::put("part", part, None, None, Some(&project)).unwrap();
        answer.inspect["features"][1]["error"] = json!("missing sheet rule");
        answer.scene = Scene::default();
        answer.opened = true;
        v.took(0, answer);
        assert!(crate::dock::is_open(&v.dock, crate::dock::Pane::Library));
    }

    #[test]
    fn stamp_drag_locks_a_sketch_point_before_touchpad_rotation_and_confirmation() {
        let (mut v, inbox) = viewer("stamp-dimple-sphere.json");
        let seed: Json = serde_json::from_str(include_str!("../../../tests/models/stamp-dimple-sphere.json")).unwrap();
        let features = seed["features"].as_array().unwrap();
        let part = features[3]["part"].clone();
        let project = project_root("stamp-drag");
        datum_model::library::put("part", &part, None, None, Some(&project)).unwrap();
        v.project = Some(project);
        v.reload_library();
        v.touchpad = true;

        let mut session = Session::default();
        for feature in &features[..3] {
            session.execute("add", feature).unwrap();
        }
        let mut meshes = MeshCache::default();
        let pic = picture(&session, None, None, &mut meshes);
        let doc = &mut v.docs[0];
        doc.camera = Camera::view("top").unwrap();
        doc.fitted = false;
        let model = doc.model.as_mut().unwrap();
        model.edge_base = Arc::new(EdgeBase::new(&pic, &session, None, &mut meshes));
        model.inspect = pic.inspect;
        model.scene = pic.scene;
        model.spots = pic.spots;

        let mut h = egui_kittest::Harness::builder().with_size([750.0, 520.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                ui.columns(2, |columns| {
                    v.part_library(&mut columns[0]);
                    v.viewport(&mut columns[1], None);
                });
                v.stamp_after_dock(ui);
            },
            v,
        );
        h.run();
        let doc = &h.state().docs[0];
        let m = doc.model.as_ref().unwrap();
        let pos = m.spots.iter().find(|(p, _)| p["of"] == "places" && p["point"] == "p1").unwrap().1;
        let rect = doc.viewport;
        let (anchor, radius) = sphere(&m.scene);
        let (matrix, _) = doc.camera.matrices(anchor, f64::from(rect.width() / rect.height()), radius);
        let to = on_screen(&matrix, pos - anchor, rect).unwrap();
        let from = h.get_by_label(part["name"].as_str().unwrap()).rect().center();
        let pointer =
            |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        h.hover_at(from);
        h.run();
        h.event(pointer(from, true));
        h.step();
        h.hover_at(to);
        h.run();
        assert!(h.state().stamp_placement.is_some());
        // Keep the live snap even if the finger shifts outside the initial capture radius.
        let released = to + egui::vec2(11.0, 0.0);
        h.hover_at(released);
        h.event(pointer(released, false));
        h.run();
        assert!(h.state().stamp_placement.is_some());
        assert!(!inbox.try_iter().any(|r| matches!(r, Request::ApplyStamp(_))));
        h.hover_at(from);
        h.run();
        press(&mut h, egui::Key::ArrowLeft);
        h.event(egui::Event::Key {
            key: egui::Key::N,
            physical_key: Some(egui::Key::M),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.run();
        press(&mut h, egui::Key::Enter);
        let requests: Vec<_> = inbox.try_iter().collect();
        let final_params = requests.iter().find_map(|r| if let Request::ApplyStamp(p) = r { Some(p) } else { None }).unwrap();
        assert_eq!(final_params["body"], "plate");
        assert_eq!(final_params["sketch"], "places");
        assert_eq!(final_params["point"], "p1");
        assert_eq!(final_params["quarter_turn"], 1);
        assert_eq!(final_params["mirrored"], true);
        assert!(requests.iter().any(|r| matches!(r, Request::Preview(Some(("insert_stamp", p))) if p == final_params)));

        let mut part = part;
        datum_model::library::parametrize(&mut part, "sketch1 · length l1", "height").unwrap();
        datum_model::library::parametrize(&mut part, "sketch2 · diameter c1", "width").unwrap();
        part["presets"] = json!({"Shallow": {"height": 2.5}});
        h.state_mut().start_stamp_placement(part, false);
        h.run();
        click_with(&mut h, to, egui::Modifiers::NONE);
        assert!(h.state().stamp_placement.is_some());
        assert!(!inbox.try_iter().any(|r| matches!(r, Request::ApplyStamp(_))));
        let field = h.get_by_role(egui::accesskit::Role::TextInput).rect();
        assert!(field.min.distance(to) < 150.0, "the size field is next to the fixed point: {field:?}");
        h.get_by_label("height (1/2)");
        h.get_by_value("Element's values").click();
        h.run();
        h.get_by_label("Shallow").click();
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("insert_stamp", p))) if p["point"] == "p1" && p["preset"] == "Shallow")));
        h.get_by_role(egui::accesskit::Role::TextInput).type_text("2.25");
        h.run();
        press(&mut h, egui::Key::Tab);
        h.get_by_label("width (2/2)");
        press(&mut h, egui::Key::Enter);
        let requests: Vec<_> = inbox.try_iter().collect();
        let applied = requests.iter().find_map(|r| if let Request::ApplyStamp(p) = r { Some(p) } else { None }).unwrap();
        assert_eq!(applied["point"], "p1");
        assert_eq!(applied["preset"], "Shallow");
        assert_eq!(applied["values"], json!({"height": 2.25}));
        assert!(requests.iter().any(|r| matches!(r, Request::Preview(Some(("insert_stamp", p))) if p == applied)));
    }

    #[test]
    fn library_part_overwrite_and_delete_require_confirmation() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        let project = project_root("library-part-confirm");
        v.project = Some(project.clone());
        let model: Json = serde_json::from_str(include_str!("../../../tests/models/stamp-tongue-straight.json")).unwrap();
        let mut part = model["features"].as_array().unwrap().iter().find(|f| f["op"] == "component").unwrap()["part"].clone();
        let name = part["name"].as_str().unwrap().to_string();
        let path = datum_model::library::put("part", &part, None, None, Some(&project)).unwrap();
        let read = || std::fs::read_to_string(&path).unwrap();
        let before = read();
        part["description"] = json!("Replacement");
        v.reload_library();
        v.keeping = Some(Keep::new(part));
        let mut h = egui_kittest::Harness::builder().with_size([660.0, 500.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.part_library(ui);
                v.keep(ui.ctx());
            },
            v,
        );

        h.get_by_label("Save").click();
        h.run();
        assert_eq!(read(), before);
        press(&mut h, egui::Key::Escape);
        h.run();
        assert_eq!(read(), before);
        h.get_by_label("Save").click();
        h.run();
        h.get_by_label("Replace").click();
        h.run();
        assert!(read().contains("Replacement"));
        assert!(h.state().keeping.is_none());

        h.get_by_label(&name).click();
        h.run();
        press(&mut h, egui::Key::Delete);
        h.run();
        assert!(path.is_file());
        h.get_by_label("Cancel").click();
        h.run();
        assert!(path.is_file());
        h.get_by_label(&name).click();
        h.run();
        press(&mut h, egui::Key::Delete);
        h.run();
        h.get_by_label("Delete").click();
        h.run();
        assert!(!path.exists());
        assert!(h.state().stamps.is_empty());
    }

    #[test]
    fn a_grouped_library_stamp_opens_the_shared_presets_editor() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        let project = project_root("library-stamp-family");
        let model: Json = serde_json::from_str(include_str!("../../../tests/models/stamp-dimple-sphere.json")).unwrap();
        let mut part = model["features"][3]["part"].clone();
        datum_model::library::parametrize(&mut part, "sketch1 · length l1", "height").unwrap();
        let path = datum_model::library::put("part", &part, None, Some("Forms"), Some(&project)).unwrap();
        v.project = Some(project);
        v.reload_library();
        let mut h = egui_kittest::Harness::builder().with_size([680.0, 540.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.part_library(ui);
                v.keep(ui.ctx());
            },
            v,
        );
        h.run();
        h.get_by_label("Edit element…").click();
        h.run();
        h.get_by_label("Presets…").click();
        h.run();
        assert_eq!(h.state().docs[0].table.as_ref().map(|t| t.0), Some(crate::table::Source::Presets));

        let k = h.state_mut().keeping.as_mut().unwrap();
        k.element["presets"] = json!({"Shallow": {"height": 2.5}});
        h.get_by_label("Save").click();
        h.run();
        h.get_by_label("Replace").click();
        h.run();
        let saved: Json = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(saved["presets"]["Shallow"]["height"], 2.5);
        assert_eq!(h.state().stamps[0].group.as_deref(), Some("Forms"));
    }

    #[test]
    fn a_feature_group_expands_in_the_tree_and_can_be_selected_as_one_source() {
        let (mut v, _) = viewer("mirror_sheet_cuts.json");
        let model = v.docs[0].model.as_mut().unwrap();
        model.bodies = vec!["mirror1".into()];
        model.inspect["features"].as_array_mut().unwrap().push(json!({
            "name": "group1", "op": "feature_group", "inputs": ["extrude1"], "members": ["extrude1"]
        }));
        let mut h = egui_kittest::Harness::builder().with_size([700.0, 600.0]).build_ui_state(|ui, v: &mut Viewer| v.features_section(ui), v);
        h.get_by_label("group1  ·  Group").click();
        h.run();
        assert_eq!(h.state().cut_target(is_pattern_source).unwrap().sources, ["group1"]);
        assert_eq!(h.state().mirror_target().unwrap().0.sources, ["group1"]);
        h.get_by_label("+").click();
        h.run();
        assert!(h.query_all_by_label_contains("extrude1  ·").next().is_some());
    }

    #[test]
    fn a_flange_feature_group_selects_for_automatic_mirror_in_the_tree() {
        let (mut v, _) = viewer("sheet_mirror_flange_group.json");
        let model = v.docs[0].model.as_mut().unwrap();
        model.bodies = vec!["pattern1".into()];
        model.inspect["features"].as_array_mut().unwrap().push(json!({
            "name": "group1", "op": "feature_group",
            "inputs": ["flange1", "extrude1", "pattern1"],
            "members": ["flange1", "extrude1", "pattern1"]
        }));
        let mut h = egui_kittest::Harness::builder().with_size([700.0, 600.0]).build_ui_state(|ui, v: &mut Viewer| v.features_section(ui), v);
        h.get_by_label("group1  ·  Group").click();
        h.run();
        assert!(h.state().cut_target(is_pattern_source).is_none());
        let (target, automatic) = h.state().mirror_target().unwrap();
        assert_eq!(target.body, "pattern1");
        assert_eq!(target.sources, ["group1"]);
        assert!(automatic);
    }

    #[test]
    fn a_formed_stamp_selects_for_pattern_and_mirror() {
        let (mut v, _) = viewer("stamp-dimple-sphere.json");
        let d = &mut v.docs[0];
        d.model.as_mut().unwrap().bodies = vec!["stamp".into()];
        d.selection_mode = SelectionMode::Elements;
        d.model_selection = vec![ModelSelection::Element("stamp".into())];
        assert_eq!(v.cut_target(is_pattern_source).unwrap().sources, ["stamp"]);
        let (target, automatic) = v.mirror_target().unwrap();
        assert_eq!(target.sources, ["stamp"]);
        assert!(!automatic);
    }

    /// Delete on the selected row removes that feature, and the selection goes with it.
    #[test]
    fn delete_removes_the_selected_feature() {
        let (mut h, inbox) = titled_tree();
        h.run();
        h.state_mut().docs[0].tree.selected = Some("plate".into());
        press(&mut h, egui::Key::Delete);
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(sent.iter().any(|r| matches!(r, Request::Command("remove", p) if *p == json!({"name": "plate"}))), "removed");
        assert!(h.state().docs[h.state().active].tree.selected.is_none(), "selection cleared");
    }

    /// A row shows its title, and the key in the tooltip.
    #[test]
    fn a_row_shows_its_title() {
        let (mut h, _inbox) = titled_tree();
        h.run();
        h.get_by_label("Plate  ·  sketch").hover();
        h.run();
        h.get_by_label("Key: outline — commands and the agent use it");
    }

    /// A click selects, F2 opens the field with the title; Enter sends the new one. The key
    /// typed back sends none (the title is removed); E in the field starts no tool.
    #[test]
    fn a_title_typed_in_the_row() {
        let (mut h, inbox) = titled_tree();
        h.run();
        h.get_by_label("Plate  ·  sketch").click();
        h.run();
        assert_eq!(h.state().docs[h.state().active].tree.selected.as_deref(), Some("outline"));
        press(&mut h, egui::Key::F2);
        h.run();
        assert_eq!(h.state().docs[h.state().active].tree.renaming.as_ref().map(|r| r.text.as_str()), Some("Plate"));
        h.event(egui::Event::Text("Deska".into()));
        h.run();
        press(&mut h, egui::Key::Enter);
        assert_eq!(titles(&inbox), vec![json!({"name": "outline", "title": "Deska"})]);
        assert!(h.state().docs[h.state().active].tree.renaming.is_none());

        press(&mut h, egui::Key::F2);
        h.run();
        h.event(egui::Event::Text("outline".into()));
        h.run();
        press(&mut h, egui::Key::Enter);
        assert_eq!(titles(&inbox), vec![json!({"name": "outline", "title": null})]);
    }

    /// A second click on the selected row opens the field; Esc drops it, sending nothing.
    #[test]
    fn a_second_click_renames_and_esc_cancels() {
        let (mut h, inbox) = titled_tree();
        h.run();
        h.get_by_label("Plate  ·  sketch").click();
        h.run();
        h.get_by_label("Plate  ·  sketch").click();
        h.run();
        h.run();
        assert!(h.state().docs[h.state().active].tree.renaming.is_some());
        h.event(egui::Event::Text("x".into()));
        h.run();
        press(&mut h, egui::Key::Escape);
        h.run();
        assert!(h.state().docs[h.state().active].tree.renaming.is_none());
        assert!(titles(&inbox).is_empty());
        // Esc again clears the selection.
        press(&mut h, egui::Key::Escape);
        assert!(h.state().docs[h.state().active].tree.selected.is_none());
    }

    /// A folder `name` in the temporary folder, emptied; a project if `project`.
    fn folder(name: &str, project: bool) -> PathBuf {
        let d = std::env::temp_dir().join(format!("datum-view-{name}"));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        if project {
            std::fs::write(d.join(datum_model::workspace::PROJECT_FILE), "{}").unwrap();
        }
        d
    }

    /// A project opened (D142): a folder becomes one; a new model works in it, its library in
    /// the palette; a model of another project keeps its own, and the project open stays.
    #[test]
    fn a_project_open() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        let a = folder("project-a", false);
        std::fs::create_dir_all(a.join("library/sketch")).unwrap();
        let own = json!({"name": "A's slot", "anchors": ["a"], "sketch": {"points": {"a": [0, 0]}}});
        std::fs::write(a.join("library/sketch/slot.json"), own.to_string()).unwrap();
        v.open_project(a.clone(), false);
        assert!(is_project(&a), "made a project");
        assert_eq!((v.current_project(), v.recent_projects.first()), (Some(a.clone()), Some(&std::path::absolute(&a).unwrap())));
        assert!(v.library.iter().any(|t| t.entry.name() == "A's slot"), "A's library in the palette");
        assert_eq!(kept_in(v.current_project().as_deref(), "part"), Some(a.join("part")), "a new model goes to A's part");
        let b = folder("project-b", true);
        v.set_path(Some(b.join("part/plate.json")));
        assert_eq!((v.current_project(), v.project.clone()), (Some(b.clone()), Some(a.clone())), "B's model, A open");
        assert!(!v.library.iter().any(|t| t.entry.name() == "A's slot"), "B's model, B's library");
        v.set_path(None);
        v.set_project(None);
        assert_eq!(v.current_project(), None);
        let name = a.file_name().unwrap().to_string_lossy().to_string();
        assert_eq!(title(Some(&a), Some(std::path::Path::new("m.json"))), format!("Datum — [{name}] — m.json"));
    }

    /// The recent models: the latest first, each once, ten kept.
    #[test]
    fn recent_latest_first_once() {
        let mut recent = Vec::new();
        for k in 0..12 {
            remember(&mut recent, format!("/m/{k}.json").into());
        }
        remember(&mut recent, "/m/5.json".into());
        let names: Vec<String> = recent.iter().map(|p| p.display().to_string()).collect();
        assert_eq!(
            names,
            ["/m/5.json", "/m/11.json", "/m/10.json", "/m/9.json", "/m/8.json", "/m/7.json", "/m/6.json", "/m/4.json", "/m/3.json", "/m/2.json"]
        );
    }

    fn both_holes_by_hand(button: &str, kind: crate::constrain::Kind) -> (Viewer, std::sync::mpsc::Receiver<Request>) {
        let (mut v, inbox) = sketching();
        {
            let shot = std::env::var_os("DATUM_CONSTRAIN_SHOT");
            let builder = egui_kittest::Harness::builder().with_size([360.0, 700.0]);
            let builder = if shot.is_some() { builder.wgpu() } else { builder };
            let mut h = builder.build_ui(|ui| {
                egui::Panel::left("datum_side").min_size(340.0).show(ui, |ui| v.side(ui));
            });
            h.run();
            if let Some(path) = shot {
                h.render().unwrap().save(path).unwrap();
            }
            h.get_by_label(button).click();
            h.run();
        }
        assert_eq!(v.docs[v.active].sketch.as_ref().unwrap().draft.tool, Tool::Constrain(kind));
        let area = std::cell::Cell::new(egui::Rect::NOTHING);
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui(|ui| {
            let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
            area.set(rect);
            let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
            v.sketch_input(ui, rect, &r, offset);
        });
        h.run();
        drop(h);
        // Where each hole's rightmost point is on the screen.
        let sk = v.docs[v.active].sketch.as_ref().unwrap();
        let rect = area.get();
        let at = |c: &str| {
            let q = sk.placed.as_ref().unwrap().solved.points[c];
            let (x, y) = sk.camera.offset([q.x + 4.5, q.y], f64::from(rect.height()));
            rect.center() + egui::vec2(x as f32, y as f32)
        };
        let (first, second) = (at("h1"), at("h2"));
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui(|ui| {
            let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
            let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
            v.sketch_input(ui, rect, &r, offset);
        });
        for pos in [first, second] {
            h.hover_at(pos);
            h.run();
            h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
            h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
            h.run();
        }
        drop(h);
        (v, inbox)
    }

    /// Projecting, a drag turns the view and offers every edge, a click takes one in 3D; the tool
    /// over, the view is the sketch's again and what falls on another is offered once (D248).
    #[test]
    fn a_drag_turns_the_view_to_project_and_the_end_of_the_tool_turns_it_back() {
        let (mut v, inbox) = sketching();
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        let sk = v.docs[v.active].sketch.as_mut().unwrap();
        let plate = session.graph().find("plate").unwrap();
        sk.context.sources = vec![("plate".to_string(), session.evaluation().results[plate as usize].as_ref().unwrap().clone())];
        sk.draft.tool = Tool::Project;
        sk.draft.projectable_on = None;
        sk.solve();
        let flat = sk.draft.projectable.len();
        let before = sk.camera;
        let _ = inbox.try_iter().count();
        let frame = |v: &mut Viewer, events: Vec<egui::Event>, hover: Option<egui::Pos2>| {
            let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui(|ui| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.sketch_input(ui, rect, &r, offset);
            });
            if let Some(p) = hover {
                h.hover_at(p);
                h.run();
            }
            for e in events {
                h.event(e);
                h.run();
            }
        };
        let press =
            |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        let (a, b) = (egui::pos2(300.0, 200.0), egui::pos2(340.0, 160.0));
        frame(&mut v, vec![egui::Event::PointerMoved(a), press(a, true), egui::Event::PointerMoved(b), press(b, false)], Some(a));
        let sk = v.docs[v.active].sketch.as_ref().unwrap();
        assert!(sk.turned.is_some(), "a drag turned it");
        assert!(sk.draft.projectable.len() > flat, "every edge offered: {} of {flat}", sk.draft.projectable.len());
        assert_eq!(sk.camera.center, before.center, "the sketch's own view stays");
        // The vertex the cursor can take, as the view shows it.
        let t = sk.turned.as_ref().unwrap();
        let m = t.view_projection();
        let (i, (x, y)) = sk
            .draft
            .projectable
            .iter()
            .enumerate()
            .filter(|(_, c)| matches!(c.shape, crate::draw::Flat::Point(_)))
            .filter_map(|(i, c)| Some((i, t.offset(&m, c.world[0][0])?)))
            .find(|&(_, (x, y))| t.spot(sk.draft.projectable.iter().enumerate(), x, y).is_some())
            .expect("a vertex in view");
        let id = sk.draft.projectable[i].entry.1.clone();
        let pos = egui::pos2(300.0 + x as f32, 200.0 + y as f32);
        frame(&mut v, vec![press(pos, true), press(pos, false)], Some(pos));
        let sent: Vec<Json> = inbox.try_iter().filter_map(|r| if let Request::Command("edit_sketch", p) = r { Some(p) } else { None }).collect();
        let [patch] = &sent[..] else { panic!("one edit: {sent:?}") };
        let taken = patch["project"].as_object().unwrap().values().next().unwrap();
        assert_eq!((taken["from"].as_str(), taken["id"].as_str()), (Some("plate"), Some(id.as_str())), "{patch}");
        assert!(v.docs[v.active].sketch.as_ref().unwrap().turned.is_some(), "still turned: for the next edge");
        v.docs[v.active].sketch.as_mut().unwrap().draft.escape();
        frame(&mut v, vec![], Some(a));
        let sk = v.docs[v.active].sketch.as_ref().unwrap();
        assert!(sk.turned.is_none(), "back on the sketch's plane");
        assert_eq!(sk.draft.projectable.len(), flat);
    }

    /// X takes up trim and extend; over the top left of the axis, the piece to the corner is
    /// shown going, and a click sends it away: the top ends where the axis meets it.
    #[test]
    fn the_top_is_trimmed_at_the_axis_in_the_window() {
        let (mut v, inbox) = sketching();
        let _ = inbox.try_iter().count();
        let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
        h.event(egui::Event::Key { key: egui::Key::X, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        h.run();
        drop(h);
        assert_eq!(v.docs[v.active].sketch.as_ref().unwrap().draft.tool, Tool::Trim);
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(600.0, 400.0));
        let sk = v.docs[v.active].sketch.as_ref().unwrap();
        let (x, y) = sk.camera.offset([20.0, 40.0], f64::from(rect.height()));
        let pos = rect.center() + egui::vec2(x as f32, y as f32);
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui(|ui| {
            let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
            let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
            v.sketch_input(ui, rect, &r, offset);
        });
        h.hover_at(pos);
        h.run();
        h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
        h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
        h.run();
        drop(h);
        let sent: Vec<Json> = inbox.try_iter().filter_map(|r| if let Request::Command("edit_sketch", p) = r { Some(p) } else { None }).collect();
        let [patch] = &sent[..] else { panic!("one edit: {sent:?}") };
        assert_eq!(patch["lines"]["top"], json!({"from": "b", "to": "n"}), "{patch}");
        assert_eq!(patch["remove_constraints"], json!([{"type": "on", "point": "n", "curve": "top"}]));
        assert!(patch.get("points").is_none(), "the corner holds the left side");
        assert!(v.docs[v.active].sketch.as_ref().unwrap().placed.is_ok());
    }

    /// O takes up offset; with 3 typed, a click a hair inside the plate's bottom sends one edit:
    /// the outline copied 3 inside, four new lines each 3 from its own, and the construction
    /// axis left out; the sketch still solves.
    #[test]
    fn the_outline_is_offset_in_the_window() {
        let (mut v, inbox) = sketching();
        let _ = inbox.try_iter().count();
        let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
        h.event(egui::Event::Key { key: egui::Key::O, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        h.run();
        drop(h);
        assert_eq!(v.docs[v.active].sketch.as_ref().unwrap().draft.tool, Tool::Offset);
        v.docs[v.active].sketch.as_mut().unwrap().draft.offset = Some((json!(3), 3.0));
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(600.0, 400.0));
        let sk = v.docs[v.active].sketch.as_ref().unwrap();
        let points = &sk.placed.as_ref().unwrap().solved.points;
        let (o, a) = (points["o"], points["a"]);
        // A quarter of the way along, off the axis that starts at the middle.
        let (x, y) = sk.camera.offset([o.x + 0.25 * (a.x - o.x), o.y + 0.25 * (a.y - o.y)], f64::from(rect.height()));
        let pos = rect.center() + egui::vec2(x as f32, y as f32) + egui::vec2(0.0, -2.0);
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui(|ui| {
            let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
            let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
            v.sketch_input(ui, rect, &r, offset);
        });
        h.hover_at(pos);
        h.run();
        h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
        h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
        h.run();
        drop(h);
        let sent: Vec<Json> = inbox.try_iter().filter_map(|r| if let Request::Command("edit_sketch", p) = r { Some(p) } else { None }).collect();
        let [patch] = &sent[..] else { panic!("one edit: {sent:?}") };
        assert_eq!(patch["lines"].as_object().unwrap().len(), 4, "{patch}");
        let dims: Vec<_> = patch["add_constraints"].as_array().unwrap().iter().filter(|c| c["type"] == "point_line").collect();
        assert_eq!(dims.len(), 4, "{patch}");
        assert!(dims.iter().all(|c| c["value"].as_f64() == Some(3.0) && c["line"] != "axis"), "{patch}");
        assert!(v.docs[v.active].sketch.as_ref().unwrap().placed.is_ok());
    }

    /// M takes up the mirror tool for the selected hole, Tab turns "the original goes" on and
    /// off; a click on the axis sends one new circle at the hole's reflection, where the other
    /// hole is, and the tool is let go.
    #[test]
    fn a_hole_is_mirrored_in_the_window() {
        let (mut v, inbox) = sketching();
        let _ = inbox.try_iter().count();
        v.docs[v.active].sketch.as_mut().unwrap().selected = vec![Pick::Curve("left_hole".into())];
        let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
        h.event(egui::Event::Key { key: egui::Key::M, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        h.run();
        drop(h);
        assert_eq!(v.docs[v.active].sketch.as_ref().unwrap().draft.tool, Tool::Mirror);
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(600.0, 400.0));
        let mut toggled = Vec::new();
        for _ in 0..2 {
            let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui(|ui| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.sketch_input(ui, rect, &r, offset);
            });
            h.event(egui::Event::Key { key: egui::Key::Tab, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
            h.run();
            drop(h);
            toggled.push(v.docs[v.active].sketch.as_ref().unwrap().draft.mirror_moves);
        }
        assert_eq!(toggled, [true, false], "Tab: the original goes, then stays");
        let sk = v.docs[v.active].sketch.as_ref().unwrap();
        let points = &sk.placed.as_ref().unwrap().solved.points;
        let (m, n, h1, h2) = (points["m"], points["n"], points["h1"], points["h2"]);
        let mid = [0.5 * (m.x + n.x), 0.5 * (m.y + n.y)];
        let (x, y) = sk.camera.offset(mid, f64::from(rect.height()));
        let pos = rect.center() + egui::vec2(x as f32, y as f32);
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui(|ui| {
            let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
            let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
            v.sketch_input(ui, rect, &r, offset);
        });
        h.hover_at(pos);
        h.run();
        h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
        h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
        h.run();
        drop(h);
        let sent: Vec<Json> = inbox.try_iter().filter_map(|r| if let Request::Command("edit_sketch", p) = r { Some(p) } else { None }).collect();
        let [patch] = &sent[..] else { panic!("one edit: {sent:?}") };
        let circles = patch["circles"].as_object().unwrap();
        assert_eq!(circles.len(), 1, "{patch}");
        let (_, circle) = circles.iter().next().unwrap();
        assert_eq!(circle["diameter"], json!("hole"), "{patch}");
        let centre = &patch["points"][circle["center"].as_str().unwrap()];
        // The reflection of h1 across the axis is h2.
        let at = [centre[0].as_f64().unwrap(), centre[1].as_f64().unwrap()];
        assert!((at[0] - h2.x).abs() < 1e-6 && (at[1] - h2.y).abs() < 1e-6, "{at:?} vs {h1:?} {h2:?}");
        assert_eq!(v.docs[v.active].sketch.as_ref().unwrap().draft.tool, Tool::Select);
    }

    /// A viewer with the model open and its sketch `sketch1` being edited, as `sketching` does.
    fn model_sketch(name: &str) -> (Viewer, std::sync::mpsc::Receiver<Request>) {
        let (mut v, inbox) = viewer(name);
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models").join(name);
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("sketch1".into(), Context { id: session.graph().nodes()[0].id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.docs[v.active].entering = Some("sketch1".into());
        v.sync_sketch(v.active);
        (v, inbox)
    }

    /// A rectangle fully defined by construction diagonals (the engineer's usual way) still
    /// fillets: the diagonals are not of the profile, both the region inside and every corner
    /// offer a plan (issue: `test15.json` gave no preview and no fillet at all).
    #[test]
    fn a_rectangle_held_by_construction_diagonals_still_fillets() {
        let (mut v, _inbox) = model_sketch("rectangle_construction.json");
        let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
        h.event(egui::Event::Key { key: egui::Key::F, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        h.run();
        drop(h);
        {
            let sk = v.docs[v.active].sketch.as_mut().unwrap();
            sk.draft.fillet = Some((json!(2), 2.0));
            sk.draft.chamfer = false;
        }
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(600.0, 400.0));
        let follow = |v: &mut Viewer, at: [f64; 2]| {
            let (x, y) = v.docs[v.active].sketch.as_ref().unwrap().camera.offset(at, f64::from(rect.height()));
            rect.center() + egui::vec2(x as f32, y as f32)
        };
        // Inside the region, away from every point, so the region is asked, not a corner.
        let hover = {
            let sk = v.docs[v.active].sketch.as_ref().unwrap();
            let pts = &sk.placed.as_ref().unwrap().solved.points;
            let (o, c) = (pts["origin"], pts["p3"]);
            follow(&mut v, [0.5 * (o.x + c.x), 0.5 * (o.y + c.y)])
        };
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui(|ui| {
            let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
            let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
            v.sketch_input(ui, rect, &r, offset);
        });
        h.hover_at(hover);
        h.run();
        drop(h);
        assert!(v.docs[v.active].sketch.as_ref().unwrap().draft.plan.is_some(), "no fillet plan inside the region");
        // And at a corner, where a construction diagonal also ends: still a corner.
        let hover = {
            let sk = v.docs[v.active].sketch.as_ref().unwrap();
            let q = sk.placed.as_ref().unwrap().solved.points["p1"];
            follow(&mut v, [q.x, q.y])
        };
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui(|ui| {
            let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
            let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
            v.sketch_input(ui, rect, &r, offset);
        });
        h.hover_at(hover);
        h.run();
        drop(h);
        assert!(v.docs[v.active].sketch.as_ref().unwrap().draft.plan.is_some(), "no fillet plan at a corner with a construction diagonal");
    }

    /// F takes up the fillet tool, Tab turns it into chamfers and back; with the size 5, a click
    /// on the plate's corner `a` rounds it: an arc and a radius sent, the dimension kept.
    #[test]
    fn a_corner_is_rounded_in_the_window() {
        let (mut v, inbox) = sketching();
        let _ = inbox.try_iter().count();
        let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
        h.event(egui::Event::Key { key: egui::Key::F, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        h.run();
        drop(h);
        assert_eq!(v.docs[v.active].sketch.as_ref().unwrap().draft.tool, Tool::Fillet);
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(600.0, 400.0));
        let mut toggled = Vec::new();
        for _ in 0..2 {
            let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui(|ui| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.sketch_input(ui, rect, &r, offset);
            });
            h.event(egui::Event::Key { key: egui::Key::Tab, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
            h.run();
            drop(h);
            toggled.push(v.docs[v.active].sketch.as_ref().unwrap().draft.chamfer);
        }
        assert_eq!(toggled, [true, false], "Tab: chamfer, then fillet");
        {
            let sk = v.docs[v.active].sketch.as_mut().unwrap();
            sk.draft.fillet = Some((json!(5), 5.0));
            sk.draft.chamfer = false;
        }
        let sk = v.docs[v.active].sketch.as_ref().unwrap();
        let q = sk.placed.as_ref().unwrap().solved.points["a"];
        let (x, y) = sk.camera.offset([q.x, q.y], f64::from(rect.height()));
        let pos = rect.center() + egui::vec2(x as f32, y as f32);
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui(|ui| {
            let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
            let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
            v.sketch_input(ui, rect, &r, offset);
        });
        h.hover_at(pos);
        h.run();
        h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
        h.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
        h.run();
        drop(h);
        let sent: Vec<Json> = inbox.try_iter().filter_map(|r| if let Request::Command("edit_sketch", p) = r { Some(p) } else { None }).collect();
        let [patch] = &sent[..] else { panic!("one edit: {sent:?}") };
        assert_eq!(patch["arcs"].as_object().map(|a| a.len()), Some(1), "{patch}");
        let added = patch["add_constraints"].as_array().unwrap();
        assert!(added.iter().any(|c| c["type"] == "radius" && c["value"] == json!(5)), "{patch}");
        let sk = v.docs[v.active].sketch.as_ref().unwrap();
        assert!(sk.placed.is_ok(), "{:?}", sk.placed.as_ref().err());
        let kept = sk.json["sketch"]["constraints"].as_array().unwrap();
        assert!(kept.iter().any(|c| c["type"] == "horizontal_distance" && c["points"] == json!(["o", "a"])));
    }

    /// The fillet tool's presets (D283) by the arrows: up the next larger, down the next smaller,
    /// the value kept as a typed one would be; Tab turned to chamfers, the chamfers' presets.
    #[test]
    fn the_arrows_take_a_preset_of_the_fillet_tool() {
        let (mut v, _inbox) = sketching();
        let mut h = egui_kittest::Harness::builder().with_size([200.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
        h.event(egui::Event::Key { key: egui::Key::F, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        h.run();
        drop(h);
        {
            let sk = v.docs[v.active].sketch.as_mut().unwrap();
            sk.draft.fillet_presets = vec![2.0, 5.0];
            sk.draft.chamfer_presets = vec![(2.0, None), (4.0, None)];
        }
        let press = |v: &mut Viewer, key: egui::Key| {
            let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui(|ui| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                let offset = r.hover_pos().map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.sketch_input(ui, rect, &r, offset);
            });
            h.event(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
            h.run();
            drop(h);
        };
        let taken = |v: &Viewer| v.docs[v.active].sketch.as_ref().unwrap().draft.fillet.as_ref().map(|(j, s)| (j.as_f64(), *s));
        press(&mut v, egui::Key::ArrowUp);
        assert_eq!(taken(&v), Some((Some(2.0), 2.0)), "no value yet: up the smallest");
        press(&mut v, egui::Key::ArrowUp);
        assert_eq!(taken(&v), Some((Some(5.0), 5.0)), "up the next larger");
        press(&mut v, egui::Key::ArrowDown);
        assert_eq!(taken(&v), Some((Some(2.0), 2.0)), "down the next smaller");
        press(&mut v, egui::Key::Tab);
        press(&mut v, egui::Key::ArrowUp);
        assert_eq!(taken(&v), Some((Some(4.0), 4.0)), "the chamfers' presets: the size 2 stood, the next larger");
        press(&mut v, egui::Key::ArrowUp);
        assert_eq!(taken(&v), Some((Some(2.0), 2.0)), "the chamfers' presets: around from the largest");
    }

    /// Constraints by hand: the plate is fully defined and its holes 50 apart, so concentric is
    /// refused with why, nothing sent.
    #[test]
    fn a_constraint_by_hand() {
        let (v, inbox) = both_holes_by_hand("Concentric", crate::constrain::Kind::Concentric);
        let sk = v.docs[v.active].sketch.as_ref().unwrap();
        assert!(sk.draft.picks.is_empty(), "two holes picked, then done: {:?}", sk.draft.picks);
        let why = &sk.conflict.as_ref().expect("refused").why;
        assert!(!why.is_empty(), "with why");
        assert!(inbox.try_iter().all(|r| !matches!(r, Request::Command("edit_sketch", _))), "nothing sent");
    }

    /// Two circles made equal (issue #57): nothing moves, yet the second's diameter follows the
    /// first's from now on, so it is sent; the second shows no diameter of its own.
    #[test]
    fn equal_circles_by_hand() {
        let (v, inbox) = both_holes_by_hand("Equal", crate::constrain::Kind::Equal);
        let sk = v.docs[v.active].sketch.as_ref().unwrap();
        assert!(sk.conflict.is_none(), "{:?}", sk.conflict.as_ref().map(|c| &c.why));
        let sent: Vec<Json> = inbox.try_iter().filter_map(|r| if let Request::Command("edit_sketch", p) = r { Some(p) } else { None }).collect();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["add_constraints"][0]["type"], "equal_radius", "{}", sent[0]);
        let diameters: Vec<String> = sk.labels().into_iter().filter(|l| l.text.starts_with('Ø')).map(|l| l.text).collect();
        assert_eq!(diameters, ["Øhole = 9"], "one diameter shown");
    }

    /// Close (in the menu): a model with nothing unsaved closes without asking; the background thread is told,
    /// the file and title go.
    #[test]
    fn close_a_saved_model() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        v.docs[v.active].path = Some("plate.json".into());
        assert!(!v.modified());
        {
            // `DATUM_MENU_SHOT=file.png` saves a picture of the open File menu.
            let shot = std::env::var_os("DATUM_MENU_SHOT");
            let builder = egui_kittest::Harness::builder().with_size([800.0, 300.0]);
            let builder = if shot.is_some() { builder.wgpu() } else { builder };
            let mut h = builder.build_ui(|ui| v.top_row(ui));
            h.run();
            h.get_by_label("File").click();
            h.run();
            if let Some(path) = shot {
                h.render().unwrap().save(path).unwrap();
            }
            h.get_by_label("Close tab Ctrl+W").click();
            h.run();
        }
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Close)));
        assert!(v.docs[v.active].path.is_none() && v.docs[v.active].sketch.is_none());
    }

    /// A new parameter from the panel (issue #57): Add sends it, a formula as typed; a name
    /// taken already is refused in the window; the remove button drops one.
    #[test]
    fn parameters_are_added_and_removed() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        let panel = |v: &mut Viewer, click: &str| {
            let mut h = egui_kittest::Harness::builder().with_size([360.0, 700.0]).build_ui(|ui| v.side(ui));
            h.run();
            h.get_all_by_label(click).next().unwrap().click();
            h.run();
        };
        v.docs[v.active].new_parameter = vec!["gap".into(), "w / 10".into()];
        panel(&mut v, "Add");
        assert!(v.docs[v.active].new_parameter.iter().all(String::is_empty) && v.docs[v.active].local_error.is_none());
        v.docs[v.active].new_parameter = vec!["hole".into(), "5".into()];
        panel(&mut v, "Add");
        assert!(v.docs[v.active].local_error.as_ref().is_some_and(|e| e.contains("already")), "{:?}", v.docs[v.active].local_error);
        assert_eq!(v.docs[v.active].new_parameter[0], "hole", "kept to be renamed");
        panel(&mut v, "Remove the parameter");
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(sent.iter().any(|r| matches!(r, Request::SetParameter(n, val) if n == "gap" && val == "w / 10")));
        assert!(!sent.iter().any(|r| matches!(r, Request::SetParameter(n, _) if n == "hole")));
        assert!(sent.iter().any(|r| matches!(r, Request::Command("remove_parameter", p) if p["name"] == "h")), "the first row's");
    }

    /// The parameters table (D178): the cursor on a value, a character typed replaces it, Enter
    /// sends the new value.
    #[test]
    fn the_parameters_table_sets_a_value() {
        let (mut v, inbox) = viewer("parametric.json");
        v.docs[v.active].table = Some(Default::default());
        let mut h = egui_kittest::Harness::builder().with_size([500.0, 500.0]).build_ui(|ui| v.table_window(ui.ctx(), None));
        h.run();
        for key in [egui::Key::ArrowDown, egui::Key::ArrowRight] {
            h.key_press(key);
            h.run();
        }
        h.event(egui::Event::Text("9".into()));
        h.run();
        h.key_press(egui::Key::Enter);
        h.run();
        drop(h);
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(matches!(&sent[..], [Request::SetParameter(n, val)] if n == "floor_count" && *val == json!(9.0)), "{sent:?}");
    }

    /// The base and its parts in the panel (D152, D169): a click on a part works in it, in the
    /// variant the product has of it (D160); the base works in the root; a new variant is made of
    /// its part below the one chosen; in a variant, the sketch it changes has the undo arrow, which takes it back.
    #[test]
    fn parts_and_variants_in_the_panel() {
        let (mut v, inbox) = viewer("wall_variants.json");
        let click = |v: &mut Viewer, label: &str| {
            let mut h = egui_kittest::Harness::builder().with_size([360.0, 900.0]).build_ui(|ui| v.side(ui));
            h.run();
            h.get_by_label(label).click();
            h.run();
        };
        click(&mut v, "Стенка верхняя");
        v.docs[v.active].new_level = Some((Some("2 м".into()), "wall".into(), "Variant 1".into()));
        click(&mut v, "Create");
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(sent.iter().any(|r| matches!(r, Request::Command("activate", p) if p["level"] == "2 м")));
        assert!(
            sent.iter()
                .any(|r| matches!(r, Request::Command("add_level", p) if p["name"] == "Variant 1" && p["parent"] == "2 м" && p["part"] == "wall"))
        );
        assert!(sent.iter().any(|r| matches!(r, Request::Command("choose", p) if p["level"] == "Variant 1")), "the new one chosen");
        v.docs[v.active].model.as_mut().unwrap().inspect["level"] = json!("2 м");
        click(&mut v, "Base");
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("activate", p) if p["level"].is_null())), "the base: the root");
        // The product kept as a set, under the name typed.
        v.docs[v.active].new_set = Some("Шкаф 2 м".into());
        click(&mut v, "Save");
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("save_set", p) if p["name"] == "Шкаф 2 м")));
        assert_eq!(v.docs[v.active].new_set, None);
        // In the variant of 2.5 m: its sketch changed (a dot), its length set (the undo arrow by the parameter too).
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/wall_variants.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        session.execute("activate", &json!({"level": "2,5 м"})).unwrap();
        v.docs[v.active].model.as_mut().unwrap().inspect = session.execute("inspect", &json!({})).unwrap();
        let mut h = egui_kittest::Harness::builder().with_size([360.0, 900.0]).build_ui(|ui| v.side(ui));
        h.run();
        assert!(h.query_by_label("outline  ·  sketch").is_some());
        let reverts: Vec<_> = h.get_all_by_label("Back to the parent's").collect();
        assert_eq!(reverts.len(), 3, "the length, the sketch and the notch turned off");
        reverts[1].click();
        h.run();
        drop(h);
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(sent.iter().any(|r| matches!(r, Request::Command("revert", p) if p["feature"] == "outline")), "the sketch back");
    }

    /// A feature's box turns it off (D159): `edit` with `enabled` false.
    #[test]
    fn a_feature_is_turned_off_by_its_box() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        let last =
            v.docs[v.active].model.as_ref().unwrap().inspect["features"].as_array().unwrap().last().unwrap()["name"].as_str().unwrap().to_string();
        let mut h = egui_kittest::Harness::builder().with_size([360.0, 900.0]).build_ui(|ui| v.side(ui));
        h.run();
        h.get_all_by_role(egui::accesskit::Role::CheckBox).last().unwrap().click();
        h.run();
        drop(h);
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(sent.iter().any(|r| matches!(r, Request::Command("edit", p) if p["name"] == last.as_str() && p["enabled"] == false)));
    }

    #[test]
    fn a_stamp_opens_and_edits_its_own_sketches_from_the_tree() {
        let (viewer, inbox) = viewer("stamp-tongue-straight.json");
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/stamp-tongue-straight.json");
        let mut session = Session::default();
        session.execute("open", &json!({"path": path})).unwrap();
        let mut h = egui_kittest::Harness::builder().with_size([440.0, 420.0]).build_ui_state(|ui, v: &mut Viewer| v.features_section(ui), viewer);
        h.run();
        assert!(h.query_by_label("Section · section").is_none());
        h.get_by_label("Stamp sketches").click();
        h.run();
        for (label, name) in [("Section · section", "section"), ("Boundary · boundary", "boundary")] {
            h.get_by_label(label).click();
            h.run();
            let Request::EditingForming { component, sketch } = inbox.try_recv().unwrap() else { panic!("expected a stamp sketch") };
            assert_eq!((component.as_str(), sketch.as_str()), ("stamp", name));
            let v = h.state_mut();
            let i = v.active;
            let context = session.forming_sketch(&component, &sketch).unwrap();
            v.docs[i].model.as_mut().unwrap().forming_edit = Some((component, context));
            v.sync_sketch(i);
            let sk = v.docs[i].sketch.as_mut().unwrap();
            assert_eq!(sk.feature, name);
            assert!(sk.placed.is_ok());
            let patch = if name == "section" {
                let constraints = sk.json["sketch"]["constraints"].as_array().unwrap();
                let angle = constraints.iter().position(|c| c["type"] == "angle").unwrap();
                sk.edit_label(&Pick::Constraint(angle), [0.0, 0.0]);
                let field = sk.field.as_mut().unwrap();
                assert_eq!(field.text, "15");
                field.text = "25".into();
                sk.commit_field().unwrap()
            } else {
                let tip = sk.placed.as_ref().unwrap().solved.points["section_tip"].x;
                assert!(tip < 9.82962913144534, "the cut follows the projected tip after the angle edit");
                let points = json!({"root_left": [0, -6], "root_right": [0, 6], "tip_left": [tip, -6], "tip_right": [tip, 6]});
                sk.apply(json!({"points": points}).as_object().unwrap().clone())
            };
            v.send(Request::Command("edit_sketch", patch));
            let Request::Command("edit_sketch", params) = inbox.try_recv().unwrap() else { panic!("expected a sketch edit") };
            assert_eq!(params["component"], "stamp");
            let reply = session.execute("edit_sketch", &params).unwrap();
            assert_eq!(reply["failed"], json!([]));
        }
        let v = h.state_mut();
        v.leave();
        assert!(v.docs[v.active].forming_owner.is_none());
        assert!(matches!(inbox.try_recv(), Ok(Request::Editing(None))));
    }

    /// The activity bar shows the side bar's sets (D162): the model's sections under one another;
    /// its icon again hides the side bar.
    #[test]
    fn the_activity_bar_shows_and_hides_the_side_bar() {
        let (mut v, _inbox) = viewer("wall_variants.json");
        let mut h = egui_kittest::Harness::builder().with_size([420.0, 700.0]).with_pixels_per_point(1.0).build_ui(|ui| {
            egui::Panel::left("datum_activity").exact_size(44.0).resizable(false).show(ui, |ui| v.activity(ui));
            if v.side_bar.visible {
                egui::Panel::left("datum_side").exact_size(360.0).show(ui, |ui| v.side(ui));
            }
        });
        h.run();
        for title in ["PARTS", "PARAMETERS", "FEATURES"] {
            assert!(h.query_by_label(title).is_some(), "{title}");
        }
        drop(h);
        v.side_bar.click(crate::sidebar::Container::Part);
        assert!(!v.side_bar.visible, "its icon again: hidden");
    }

    /// The activity bar dragged to the window's right half takes the side bar there (D168).
    #[test]
    fn the_activity_bar_dragged_moves_the_side_bar() {
        let (v, _inbox) = viewer("wall_variants.json");
        let mut h = egui_kittest::Harness::builder().with_size([800.0, 400.0]).with_pixels_per_point(1.0).build_ui_state(
            |ui, v: &mut Viewer| {
                egui::Panel::left("datum_activity").exact_size(44.0).resizable(false).show(ui, |ui| v.activity(ui));
            },
            v,
        );
        h.run();
        let (from, to) = (egui::pos2(20.0, 300.0), egui::pos2(700.0, 300.0));
        h.hover_at(from);
        h.event(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
        h.step();
        for k in 1..=10 {
            h.hover_at(from + (to - from) * (k as f32 / 10.0));
            h.step();
        }
        h.event(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
        h.step();
        assert!(h.state().side_bar.right, "on the right");
    }

    /// The flat pattern pane (D164): a body's blank with its side box and DXF button; the box asks
    /// for the other side by `set_flat`; a click in 3D on a body brings its blank forward.
    #[test]
    fn the_flat_pane_shows_a_bodys_blank() {
        let (mut v, inbox) = viewer("wall_variants.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/wall_variants.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        session.execute("activate", &json!({"level": "2,5 м"})).unwrap();
        let m = v.docs[v.active].model.as_mut().unwrap();
        m.flats = session.flats();
        m.inspect = session.execute("inspect", &json!({})).unwrap();
        assert!(matches!(&m.flats[..], [(n, Ok(_))] if n == "notched"), "the part's body, laid flat");
        let mut h = egui_kittest::Harness::builder().with_size([700.0, 300.0]).with_pixels_per_point(1.0).build_ui(|ui| v.flat_pane(ui));
        h.run();
        assert!(h.query_by_label("DXF…").is_some());
        h.get_by_label("Back side").click();
        h.run();
        drop(h);
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(
            sent.iter().any(|r| matches!(r, Request::Command("set_flat", p) if p["feature"] == "notched" && p["back"] == true)),
            "the other side"
        );
        // A flat of a model with no levels: a bent sheet's blank, its bend lines drawn dashed.
        if let Ok(dir) = std::env::var("DATUM_PICTURE") {
            let (mut v, _inbox) = viewer("sheet_panel.json");
            let mut session = Session::default();
            let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/sheet_panel.json");
            session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
            v.docs[v.active].model.as_mut().unwrap().flats = session.flats();
            let mut h = egui_kittest::Harness::builder().with_size([800.0, 360.0]).with_pixels_per_point(1.0).build_ui(|ui| v.flat_pane(ui));
            h.run();
            h.render().unwrap().save(dir).unwrap();
        }
    }

    /// Ctrl+W closes and Ctrl+N gives an empty model (issue #57), with a button focused by Tab
    /// too; while a text field is typed in, they are its own.
    #[test]
    fn keys_close_and_new() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        v.docs[v.active].path = Some("plate.json".into());
        let ctrl = |key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::COMMAND };
        let mut text = String::new();
        let mut h = egui_kittest::Harness::builder().with_size([400.0, 80.0]).build_ui(|ui| {
            ui.text_edit_singleline(&mut text);
            let _ = ui.button("Focused");
            v.shortcuts(ui);
        });
        h.run();
        h.get_by_label("Focused").focus();
        h.run();
        h.event(ctrl(egui::Key::W));
        h.run();
        h.get_by_role(egui::accesskit::Role::TextInput).focus();
        h.run();
        h.event(ctrl(egui::Key::N));
        h.run();
        drop(h);
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(sent.iter().any(|r| matches!(r, Request::Close)), "closed");
        assert!(!sent.iter().any(|r| matches!(r, Request::Command("new", _))), "typing: not a new model");
        // The worker's empty model has come: the tab holds nothing.
        v.docs[v.active].model = None;
        v.docs[v.active].busy = false;
        let mut h = egui_kittest::Harness::builder().with_size([400.0, 80.0]).build_ui(|ui| v.shortcuts(ui));
        h.event(ctrl(egui::Key::N));
        h.run();
        drop(h);
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("new", _))), "a new model");
    }

    /// Open looks where the engineer works: the open model's folder, after Close the last one's;
    /// only with neither does it fall back to `part` (D121).
    #[test]
    fn open_looks_where_working() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        assert_eq!(v.working_folder(), None, "nothing opened yet: the part folder");
        v.set_path(Some("/work/examples/bracket.json".into()));
        assert_eq!(v.working_folder(), Some("/work/examples".into()));
        v.set_path(None);
        assert_eq!(v.working_folder(), Some("/work/examples".into()), "closed: where it was");
    }

    /// A sketch on a face only refers to the plate (D150): the plate stays in view beside it,
    /// and alone, once, while the sketch is edited.
    #[test]
    fn the_face_a_sketch_is_on_stays_in_view() {
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        let faces = session.execute("query_faces", &json!({"name": "plate", "normal": [0, 0, 1]})).unwrap();
        let top = faces["faces"][0]["id"].clone();
        session.execute("add", &json!({"name": "sketch1", "op": "sketch", "inputs": ["plate"], "face": top, "sketch": {"points": {}}})).unwrap();
        let names = |editing: Option<&str>| {
            shown(session.graph(), session.evaluation(), editing)
                .into_iter()
                .map(|(i, _)| session.graph().nodes()[i as usize].name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(None), ["plate", "sketch1"]);
        assert_eq!(names(Some("sketch1")), ["plate"]);
    }

    /// A failed feature leaves the last good state in view, as Inventor does: the body it was to
    /// change, not an empty picture.
    #[test]
    fn a_failed_feature_leaves_the_body_before_it_in_view() {
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        let moved = json!({"name": "moved", "op": "transform", "inputs": ["plate"], "translate": [0, 0, 0], "axis": [0, 0, 1], "angle_deg": "1 / 0"});
        session.execute("add", &moved).unwrap();
        assert!(session.evaluation().results[session.graph().find("moved").unwrap() as usize].is_err());
        let names: Vec<String> =
            shown(session.graph(), session.evaluation(), None).into_iter().map(|(i, _)| session.graph().nodes()[i as usize].name.clone()).collect();
        assert_eq!(names, ["plate"]);
    }

    /// A sheet's pencil opens its form (D217): its width and side as the file has them, a change.
    #[test]
    fn a_sheet_is_changed_from_its_row() {
        let (v, _inbox) = viewer("sheet_panel.json");
        let mut h = egui_kittest::Harness::builder().with_size([360.0, 600.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                egui::Panel::left("datum_side").min_size(340.0).show(ui, |ui| v.side(ui));
            },
            v,
        );
        h.run();
        let sheet = h.state().docs[h.state().active].model.as_ref().unwrap().inspect["features"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["name"] == "panel")
            .unwrap()
            .clone();
        h.get_all_by_label("Change it").next().unwrap().click();
        h.run();
        let x = h.state().docs[h.state().active].extrusion.as_ref().expect("the form");
        let (width, symmetric) = datum_model::sheet_width(&sheet["z0"], &sheet["z1"]);
        assert!(x.editing && x.name == "panel" && matches!(x.kind, Kind::Sheet(..)));
        assert_eq!((x.depth.clone(), x.symmetric), (definition(&width), symmetric));
        assert_eq!(json!(x.side), sheet["side"]);
    }

    /// A work plane's row says what it is offset from; its offset changes in place, Enter.
    #[test]
    fn a_work_plane_offset_changes_in_its_row() {
        let (mut v, inbox) = viewer("work_planes.json");
        let mut h = egui_kittest::Harness::builder().with_size([360.0, 600.0]).build_ui(|ui| {
            egui::Panel::left("datum_side").min_size(340.0).show(ui, |ui| v.side(ui));
        });
        h.run();
        for row in ["front  ·  XZ +", "back  ·  front +", "on_top  ·  a face of block +"] {
            h.get_by_label(row);
        }
        h.get_all_by_value("-gap").next().unwrap().click();
        h.run();
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.get_all_by_value("-gap").next().unwrap().type_text("-gap - 5");
        h.run();
        h.key_press(egui::Key::Enter);
        h.run();
        let sent = inbox.try_recv();
        assert!(
            matches!(&sent, Ok(Request::Command("edit", fields)) if *fields == json!({"name": "back", "offset": "-gap - 5"})),
            "an edit of the offset"
        );
    }
    /// The plate's model with a sketch nothing uses yet, `extra`, and a harness of the side bar
    /// with the keys and the extrusion form.
    fn extruding(second: bool) -> (egui_kittest::Harness<'static, Viewer>, std::sync::mpsc::Receiver<Request>) {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        let features = v.docs[v.active].model.as_mut().unwrap().inspect["features"].as_array_mut().unwrap();
        let drawn = json!({"lines": {"l": {"from": "a", "to": "b"}}});
        features.push(json!({"name": "extra", "op": "sketch", "inputs": [], "sketch": drawn}));
        if second {
            features.push(json!({"name": "other", "op": "sketch", "inputs": [], "sketch": drawn}));
        }
        let h = egui_kittest::Harness::builder().with_size([600.0, 900.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                egui::Panel::left("datum_side").min_size(340.0).show(ui, |ui| v.side(ui));
                v.extrusion_form(ui.ctx());
            },
            v,
        );
        (h, inbox)
    }

    /// E with one sketch unused asks for the depth at once; Enter previews no more and makes
    /// the extrusion, a new body.
    #[test]
    fn e_extrudes_the_sketch_nothing_uses() {
        let (mut h, inbox) = extruding(false);
        h.run();
        h.key_press(egui::Key::E);
        h.run();
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.get_all_by_value("10").next().unwrap().type_text("7");
        h.run();
        let params = json!({"name": "extrude1", "sketch": "extra", "mode": "new", "z1": 7.0});
        // The preview of the depth before is no leave to make this one: Enter waits.
        let reply = Ok(json!({"mode": "new", "body": "extrude1"}));
        h.state_mut().docs[0].model.as_mut().unwrap().preview =
            Some((json!({"name": "extrude1", "sketch": "extra", "mode": "new", "z1": 10.0}), reply.clone()));
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(h.state().docs[h.state().active].extrusion.is_some(), "a preview of 10 does not let 7 be made");
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((params.clone(), reply));
        h.key_press(egui::Key::Enter);
        h.run();
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(matches!(sent.first(), Some(Request::Preview(Some(("extrude", p)))) if p["z1"] == 10.0), "the default depth previewed first");
        assert!(matches!(&sent[sent.len() - 2..], [Request::Preview(None), Request::Command("extrude", p)] if *p == params), "made: {sent:?}");
        assert!(h.state().docs[h.state().active].extrusion.is_none());
    }

    /// The sketch `outline` of `model` open for editing in the extruding harness.
    fn extruding_in_sketch(model: &str) -> (egui_kittest::Harness<'static, Viewer>, std::sync::mpsc::Receiver<Request>) {
        let (mut v, inbox) = viewer(model);
        let mut session = Session::default();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models").join(model);
        session.execute("open", &json!({"path": path.display().to_string()})).unwrap();
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("outline".into(), Context { id: session.graph().nodes()[0].id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.docs[v.active].entering = Some("outline".into());
        v.sync_sketch(v.active);
        let h = egui_kittest::Harness::builder().with_size([600.0, 900.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                v.extrusion_form(ui.ctx());
            },
            v,
        );
        (h, inbox)
    }

    /// E with a curve selected in the open sketch extrudes the contour that curve lies on.
    #[test]
    fn e_extrudes_the_contour_selected() {
        let (mut h, inbox) = extruding_in_sketch("symmetric_plate.json");
        let name = h.state().docs[h.state().active]
            .sketch
            .as_ref()
            .unwrap()
            .placed
            .as_ref()
            .unwrap()
            .lines
            .iter()
            .find(|(_, l)| !l.construction)
            .unwrap()
            .0
            .clone();
        h.state_mut().docs[0].sketch.as_mut().unwrap().selected = vec![Pick::Curve(name.clone())];
        h.run();
        h.key_press(egui::Key::E);
        h.run();
        assert!(h.state().docs[h.state().active].sketch.is_none());
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(
            sent.iter().any(|r| matches!(r, Request::Preview(Some(("extrude", p))) if p["profiles"] == json!([name]))),
            "profiles in the preview: {sent:?}"
        );
    }

    /// The extruding harness on the plate's sketch with an open L beside it (curves `l1`, `l2`),
    /// `curve` selected, and `rule` chosen for the next part.
    fn with_open_chain(curve: &str, rule: Option<&str>) -> (egui_kittest::Harness<'static, Viewer>, std::sync::mpsc::Receiver<Request>) {
        let (mut h, inbox) = extruding_in_sketch("symmetric_plate.json");
        let p = h.state_mut().docs[0].sketch.as_mut().unwrap().placed.as_mut().unwrap();
        for (n, at) in [("q1", [200.0, 0.0]), ("q2", [200.0, 50.0]), ("q3", [250.0, 50.0])] {
            p.solved.points.insert(n.into(), datum_math::Vec2::new(at[0], at[1]));
        }
        for (n, line) in [("l1", json!({"from": "q1", "to": "q2"})), ("l2", json!({"from": "q2", "to": "q3"}))] {
            p.lines.insert(n.into(), serde_json::from_value(line).unwrap());
        }
        h.state_mut().docs[0].sketch.as_mut().unwrap().selected = vec![Pick::Curve(curve.into())];
        h.state_mut().rules = vec![json!({"name": "Лист", "kind": "sheet", "material": "Сталь"})];
        h.state_mut().docs[0].next_rule = rule.map(String::from);
        h.run();
        (h, inbox)
    }

    /// E on a curve of an open chain asks for sheet metal of it: a preview of `sheet`, the side
    /// flipped by its button, Enter on a fresh preview makes it.
    #[test]
    fn e_on_an_open_chain_makes_sheet_metal() {
        let (mut h, inbox) = with_open_chain("l2", Some("Лист"));
        h.key_press(egui::Key::E);
        h.run();
        let previews = |inbox: &std::sync::mpsc::Receiver<Request>| -> Vec<Json> {
            inbox.try_iter().filter_map(|r| if let Request::Preview(Some(("sheet", p))) = r { Some(p) } else { None }).collect()
        };
        let first = previews(&inbox).pop().expect("a sheet preview");
        assert_eq!(
            (&first["path"], &first["rule"], &first["side"], &first["name"]),
            (&json!("l2"), &json!("Лист"), &json!("left"), &json!("sheet1"))
        );
        h.get_by_label("Width");
        h.get_by_label("Side: left").click();
        h.run();
        let flipped = previews(&inbox).pop().expect("a preview of the other side");
        assert_eq!(flipped["side"], "right");
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((flipped.clone(), Ok(json!({"body": "sheet1"}))));
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("sheet", p) if p == flipped)));
    }

    /// The mirror's form: reflected first; Turn asks for the same part about Y, the axis changes it,
    /// Enter on a fresh preview makes it.
    #[test]
    fn the_mirror_form_turns_about_the_axis_chosen() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        v.open_mirror(PartTarget { body: "plate".into(), sources: Vec::new() }, json!({"base": "xz"}), "XZ".into());
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 900.0]).build_ui_state(|ui, v: &mut Viewer| v.mirror_window(ui.ctx()), v);
        h.run();
        let previews = |inbox: &std::sync::mpsc::Receiver<Request>| -> Vec<Json> {
            inbox.try_iter().filter_map(|r| if let Request::Preview(Some(("add", p))) = r { Some(p) } else { None }).collect()
        };
        let first = previews(&inbox).pop().expect("a preview of the reflection");
        assert_eq!(first, json!({"name": "mirror1", "op": "mirror", "inputs": ["plate"], "base": "xz"}));
        h.get_by_label("Turn").click();
        h.run();
        let turned = previews(&inbox).pop().expect("a preview of the turn");
        assert_eq!(turned["turn"], "y");
        h.get_by_label("Normal").click();
        h.run();
        let normal = previews(&inbox).pop().expect("a preview about the normal");
        assert_eq!(normal["turn"], "normal");
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((normal.clone(), Ok(json!({}))));
        h.run();
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("add", p) if p == normal)));
        assert!(h.state().docs[h.state().active].mirror.is_none());
    }

    #[test]
    fn a_cut_and_its_mirror_are_both_selectable_by_the_rim() {
        let file = "mirror_sheet_cuts.json";
        let (mut v, _) = viewer(file);
        let mut session = Session::default();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models").join(file);
        session.execute("open", &json!({"path": path.display().to_string()})).unwrap();
        let pic = picture(&session, None, None, &mut MeshCache::default());
        let model = v.docs[0].model.as_mut().unwrap();
        model.scene = pic.scene;
        model.bodies = pic.bodies;
        model.feature_values = pic.feature_values;
        let face = model.feature_values["sketch3"].sketch().unwrap().face.unwrap();
        let hit = crate::scene::Hit { body: 0, face, normal: datum_math::Vec3::ZERO, distance: 0.0 };
        let owners: std::collections::BTreeSet<_> = model.cut_rims(hit).iter().filter_map(|&(_, wall)| model.face_element(wall)).collect();
        assert_eq!(owners, ["extrude1", "mirror1"].into());
    }

    #[test]
    fn mirroring_a_cut_and_its_mirror_keeps_both_sources_while_picking_the_plane() {
        use datum_math::Vec3;

        let (mut v, inbox) = viewer("mirror_sheet_cuts.json");
        let d = &mut v.docs[0];
        d.selection_mode = SelectionMode::Elements;
        d.camera.set(Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 1.0));
        d.camera.fit(Some(crate::origin::held(None)), 1.0);
        let model = d.model.as_mut().unwrap();
        model.bodies = vec!["mirror1".into()];
        model.begun = vec!["plate1".into()];
        v.select_model_object(Some(ModelSelection::Element("extrude1".into())), false);
        v.select_model_object(Some(ModelSelection::Element("mirror1".into())), true);
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 600.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                v.docs[0].viewport = rect;
                let offset = r.hover_pos().or(r.interact_pointer_pos()).map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.pick_input(ui, rect, &r, offset);
                v.mirror_window(ui.ctx());
            },
            v,
        );
        h.run();
        h.key_press(egui::Key::M);
        h.run();
        assert!(h.state().docs[0].picking == Some(Purpose::Mirror));
        h.state_mut().docs[0].model_selection.clear();
        let doc = &h.state().docs[0];
        let (anchor, radius) = sphere(&doc.model.as_ref().unwrap().scene);
        let (vp, _) = doc.camera.matrices(anchor, f64::from(doc.viewport.width() / doc.viewport.height()), radius);
        let at = on_screen(&vp, Vec3::new(2.0, 0.0, 2.0) - anchor, doc.viewport).unwrap();
        h.hover_at(at);
        h.run();
        let doc = &h.state().docs[0];
        assert!(matches!(doc.under, Some(Under::Origin(1))), "at={at:?}, viewport={:?}, under={:?}", doc.viewport, doc.under);
        click_with(&mut h, at, egui::Modifiers::NONE);

        let expected = json!({"name": "mirror2", "body": "mirror1", "sources": ["extrude1", "mirror1"], "base": "xz"});
        assert_eq!(h.state().docs[0].mirror.as_ref().map(MirrorForm::params), Some(("mirror_cuts", expected.clone())));
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("mirror_cuts", p))) if p == expected)));
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((expected.clone(), Ok(json!({}))));
        h.run();
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("mirror_cuts", p) if p == expected)));
    }

    #[test]
    fn mirror_flange_group_previews_the_ctrl_selection_and_opens_the_manual_picker() {
        let fixture = "sheet_mirror_flange_group.json";
        let (mut v, inbox) = viewer(fixture);
        let mut session = Session::default();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models").join(fixture);
        session.execute("open", &json!({"path": path})).unwrap();
        for name in ["blank", "mirror1"] {
            session.execute("remove", &json!({"name": name})).unwrap();
        }
        let pic = picture(&session, None, None, &mut MeshCache::default());
        let d = &mut v.docs[0];
        d.selection_mode = SelectionMode::Elements;
        let [_, right, up, _] = pic.feature_values["sketch2"].sketch().unwrap().frame;
        d.camera.set(right, up);
        d.fitted = false;
        let m = d.model.as_mut().unwrap();
        m.inspect = pic.inspect;
        m.scene = pic.scene;
        m.bodies = pic.bodies;
        m.feature_values = pic.feature_values;
        assert_eq!(m.bodies, ["pattern1"]);
        v.select_model_object(Some(ModelSelection::Element("pattern1".into())), false);
        assert!(v.mirror_target().is_none());
        v.select_model_object(None, false);
        let mut h = egui_kittest::Harness::builder().with_size([850.0, 650.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                v.mirror_window(ui.ctx());
                v.viewport(ui, None);
            },
            v,
        );
        h.run();
        let names = ["flange1", "extrude1", "pattern1"];
        for (i, name) in names.iter().enumerate() {
            let d = &h.state().docs[0];
            let m = d.model.as_ref().unwrap();
            let rect = d.viewport;
            let (anchor, radius) = sphere(&m.scene);
            let (vp, _) = d.camera.matrices(anchor, f64::from(rect.width() / rect.height()), radius);
            let mesh = &m.scene.bodies[0];
            let at = mesh
                .triangles
                .iter()
                .zip(&mesh.faces)
                .filter(|(_, id)| m.face_element(**id) == Some(*name))
                .filter_map(|(&[a, b, c], _)| on_screen(&vp, (a + b + c) * (1.0 / 3.0) - anchor, rect))
                .flat_map(|at| [0.0, -2.0, 2.0].into_iter().flat_map(move |x| [0.0, -2.0, 2.0].map(|y| at + egui::vec2(x, y))))
                .find(|&at| h.state().model_selection_at(rect, at) == Some(ModelSelection::Element((*name).into())))
                .unwrap_or_else(|| panic!("{name} has a pickable face or rim"));
            click_with(&mut h, at, if i == 0 { egui::Modifiers::NONE } else { egui::Modifiers::CTRL });
        }
        h.key_press(egui::Key::M);
        h.run();
        let expected = json!({"name": "mirror1", "body": "pattern1", "sources": names, "auto": true});
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("mirror_cuts", p))) if p == expected)));
        let trial = session.trial("mirror_cuts", &expected, |_, reply| previewed(reply.clone(), &expected["name"])).unwrap().unwrap();
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((expected.clone(), Err("No unique partner edge".into())));
        h.run();
        h.get_by_label("No unique partner edge");
        h.get_by_label("Choose plane").click();
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(None))));
        assert!(h.state().docs[0].picking == Some(Purpose::Mirror));
        assert_eq!(h.state().docs[0].mirror_target.as_ref().unwrap().sources, names);
        h.key_press(egui::Key::Escape);
        h.run();
        assert!(h.state().docs[0].picking.is_none());
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("mirror_cuts", p))) if p == expected)));
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((expected.clone(), Ok(trial)));
        h.run();
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("mirror_cuts", p) if p == expected)));
    }

    #[test]
    fn g_and_the_toolbar_group_ctrl_selected_model_features() {
        use datum_math::Vec3;

        let (mut v, inbox) = viewer("mirror_sheet_cuts.json");
        let mut session = Session::default();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/mirror_sheet_cuts.json");
        session.execute("open", &json!({"path": path})).unwrap();
        let pic = picture(&session, None, None, &mut MeshCache::default());
        let d = &mut v.docs[0];
        d.selection_mode = SelectionMode::Elements;
        let m = d.model.as_mut().unwrap();
        m.inspect = pic.inspect;
        m.scene = pic.scene;
        m.bodies = pic.bodies;
        m.feature_values = pic.feature_values;
        d.camera.set(Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0));
        d.fitted = false;
        let sketch = m.feature_values["sketch3"].sketch().unwrap();
        let p = sketch.solved.points["p1"];
        let [origin, x, y, _] = sketch.frame;
        let rim = origin + x * (p.x + 3.1) + y * p.y;
        let reflected_rim = Vec3::new(-rim.x, rim.y, rim.z);
        let mut h = egui_kittest::Harness::builder().with_size([1000.0, 600.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                v.toolbar(ui);
                v.viewport(ui, None);
            },
            v,
        );
        h.run();
        let d = &h.state().docs[0];
        let rect = d.viewport;
        let (anchor, radius) = sphere(&d.model.as_ref().unwrap().scene);
        let (vp, _) = d.camera.matrices(anchor, f64::from(rect.width() / rect.height()), radius);
        click_with(&mut h, on_screen(&vp, rim - anchor, rect).unwrap(), egui::Modifiers::NONE);
        click_with(&mut h, on_screen(&vp, reflected_rim - anchor, rect).unwrap(), egui::Modifiers::CTRL);
        let expected = json!({"name": "group1", "members": ["extrude1", "mirror1"], "editing": false});
        h.key_press(egui::Key::G);
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("feature_group", p) if p == expected)));
        h.get_by_label("Group").click();
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("feature_group", p) if p == expected)));
    }

    #[test]
    fn a_opens_a_sheet_pattern_and_ctrl_adds_the_mirror_to_its_source_cut() {
        use datum_math::Vec3;

        let (mut v, inbox) = viewer("mirror_sheet_cuts.json");
        let mut session = Session::default();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/mirror_sheet_cuts.json");
        session.execute("open", &json!({"path": path})).unwrap();
        let pic = picture(&session, None, None, &mut MeshCache::default());
        let d = &mut v.docs[0];
        d.selection_mode = SelectionMode::Bodies;
        let m = d.model.as_mut().unwrap();
        m.scene = pic.scene;
        m.bodies = pic.bodies;
        m.feature_values = pic.feature_values;
        d.camera.set(Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0));
        d.fitted = false;
        let sketch = m.feature_values["sketch3"].sketch().unwrap();
        let p = sketch.solved.points["p1"];
        let [origin, x, y, _] = sketch.frame;
        let rim = origin + x * (p.x + 3.1) + y * p.y;
        let reflected_rim = Vec3::new(-rim.x, rim.y, rim.z);
        let mut h = egui_kittest::Harness::builder().with_size([650.0, 450.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                v.cut_pattern_window(ui.ctx());
                v.viewport(ui, None);
            },
            v,
        );
        h.hover_at(egui::pos2(8.0, 8.0));
        h.run();
        h.key_press(egui::Key::A);
        h.run();
        assert!(h.state().docs[0].model_selection.is_empty());
        assert!(h.state().docs[0].cut_pattern.as_ref().unwrap().target.is_none());
        assert!(!inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("pattern_cuts", _))))));

        h.get_by_label("Select elements").click();
        h.run();
        assert!(h.state().docs[0].cut_pattern.as_ref().unwrap().picking);
        let d = &h.state().docs[0];
        let rect = d.viewport;
        let (anchor, radius) = sphere(&d.model.as_ref().unwrap().scene);
        let (vp, _) = d.camera.matrices(anchor, f64::from(rect.width() / rect.height()), radius);
        for (i, (point, name)) in [(rim, "extrude1"), (reflected_rim, "mirror1")].into_iter().enumerate() {
            let at = on_screen(&vp, point - anchor, rect).unwrap();
            assert!(h.state().model_selection_at(rect, at) == Some(ModelSelection::Element(name.into())), "at {at:?}, wanted {name}");
            click_with(&mut h, at, if i == 0 { egui::Modifiers::NONE } else { egui::Modifiers::CTRL });
        }
        let expected = json!({"name": "pattern1", "body": "mirror1", "sources": ["extrude1", "mirror1"], "count_x": 2, "count_y": 1, "step_x": 10.0, "step_y": 10.0});
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("pattern_cuts", p))) if p == expected)));
        let m = h.state_mut().docs[0].model.as_mut().unwrap();
        m.preview = Some((expected.clone(), Ok(json!({}))));
        m.bodies = vec!["pattern1".into()];
        h.run();
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("pattern_cuts", p) if p == expected)));
        assert!(h.state().docs[0].cut_pattern.is_none());
        assert!(h.state().docs[0].selection_mode == SelectionMode::Bodies);
        assert!(h.state().docs[0].model_selection.is_empty());
    }

    #[test]
    fn a_sheet_pattern_picks_a_growth_operation_on_the_tabs_outer_rim() {
        use datum_math::Vec3;

        let (mut v, _) = viewer("mirror_sheet_cuts.json");
        let mut session = Session::default();
        let rectangle = |[a, b, c, d]: [[f64; 2]; 4]| {
            json!({"points": {"a": a, "b": b, "c": c, "d": d},
                "lines": {"ab": {"from": "a", "to": "b"}, "bc": {"from": "b", "to": "c"}, "cd": {"from": "c", "to": "d"}, "da": {"from": "d", "to": "a"}}})
        };
        for fields in [
            json!({"name": "outline", "op": "sketch", "sketch": rectangle([[0.0, 0.0], [100.0, 0.0], [100.0, 50.0], [0.0, 50.0]])}),
            json!({"name": "plate", "op": "plate", "inputs": ["outline"], "thickness": 2.0}),
            json!({"name": "tab", "op": "sketch", "inputs": ["plate"], "flat": "front", "k_factor": 0.5,
                "sketch": rectangle([[30.0, 50.0], [50.0, 50.0], [50.0, 70.0], [30.0, 70.0]])}),
            json!({"name": "grow", "op": "extrude", "inputs": ["plate", "tab"], "mode": "join", "wall": true, "through": true}),
        ] {
            let result = session.execute("add", &fields).unwrap();
            assert!(result["failed"].as_array().is_none_or(Vec::is_empty), "{result}");
        }
        let pic = picture(&session, None, None, &mut MeshCache::default());
        let d = &mut v.docs[0];
        d.selection_mode = SelectionMode::Bodies;
        let m = d.model.as_mut().unwrap();
        m.inspect = pic.inspect;
        m.scene = pic.scene;
        m.bodies = pic.bodies;
        m.feature_values = pic.feature_values;
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 400.0));
        d.camera.set(Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0));
        d.camera.fit(m.scene.bounds, 2.0);
        let (anchor, radius) = sphere(&m.scene);
        let (vp, _) = d.camera.matrices(anchor, 2.0, radius);
        let at = on_screen(&vp, Vec3::new(40.0, 69.8, 0.0) - anchor, rect).unwrap();
        assert!(v.available(Act::Pattern.action()));
        v.open_cut_pattern(egui::Pos2::ZERO);
        v.docs[0].cut_pattern.as_mut().unwrap().picking = true;
        let hit = v.model_selection_at(rect, at);
        assert!(hit == Some(ModelSelection::Element("grow".into())));
        v.select_model_object(hit, false);
        let target = v.cut_target(is_pattern_source).unwrap();
        assert_eq!((target.body, target.sources), ("grow".into(), vec!["grow".into()]));
    }

    #[test]
    fn sheet_pattern_on_the_bent_test16_tab_preserves_the_old_rim_owner() {
        use datum_math::Vec3;

        let fixture = "sheet_pattern_join_bends.json";
        let (mut v, inbox) = viewer(fixture);
        let mut session = Session::default();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models").join(fixture);
        session.execute("open", &json!({"path": path})).unwrap();
        for name in ["blank", "grid"] {
            session.execute("remove", &json!({"name": name})).unwrap();
        }
        let pic = picture(&session, None, None, &mut MeshCache::default());
        let d = &mut v.docs[0];
        d.selection_mode = SelectionMode::Elements;
        d.camera.set(Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0));
        d.fitted = false;
        let m = d.model.as_mut().unwrap();
        m.inspect = pic.inspect;
        m.scene = pic.scene;
        m.bodies = pic.bodies;
        m.feature_values = pic.feature_values;
        assert_eq!(m.bodies, ["extrude1"]);
        let mesh = &m.scene.bodies[0];
        let tab = mesh
            .triangles
            .iter()
            .zip(&mesh.faces)
            .find_map(|(&[a, b, c], &id)| {
                (a.z.min(b.z).min(c.z) > 20.0 && m.face_element(id) == Some("extrude1")).then_some((a + b + c) * (1.0 / 3.0))
            })
            .expect("the added tab has a pickable face");
        let old_rim: Vec<_> = mesh.triangles.iter().zip(&mesh.faces).filter(|(triangle, _)| triangle.iter().all(|p| p.z == 20.0)).collect();
        assert!(!old_rim.is_empty());
        assert!(old_rim.iter().all(|(_, id)| m.face_element(**id) == Some("sheet1")), "the old rim belongs to the sheet");
        let old_rim: Vec<_> = old_rim.into_iter().map(|(&[a, b, c], _)| (a + b + c) * (1.0 / 3.0)).collect();
        let mut h = egui_kittest::Harness::builder().with_size([760.0, 620.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                v.cut_pattern_window(ui.ctx());
                v.viewport(ui, None);
            },
            v,
        );
        h.hover_at(egui::pos2(8.0, 8.0));
        h.run();
        let d = &h.state().docs[0];
        let rect = d.viewport;
        let (anchor, radius) = sphere(&d.model.as_ref().unwrap().scene);
        let (vp, _) = d.camera.matrices(anchor, f64::from(rect.width() / rect.height()), radius);
        let old = old_rim
            .iter()
            .find_map(|&p| {
                let at = on_screen(&vp, p - anchor, rect)?;
                (h.state().model_selection_at(rect, at) == Some(ModelSelection::Element("sheet1".into()))).then_some(at)
            })
            .expect("the old rim has a pickable face");
        click_with(&mut h, old, egui::Modifiers::NONE);
        h.hover_at(egui::pos2(8.0, 8.0));
        h.run();
        h.key_press(egui::Key::A);
        h.run();
        assert!(h.state().docs[0].cut_pattern.as_ref().unwrap().target.is_none());
        h.get_by_label("Select elements").click();
        h.run();
        let d = &h.state().docs[0];
        let rect = d.viewport;
        let (anchor, radius) = sphere(&d.model.as_ref().unwrap().scene);
        let (vp, _) = d.camera.matrices(anchor, f64::from(rect.width() / rect.height()), radius);
        let at = on_screen(&vp, tab - anchor, rect).unwrap();
        assert!(h.state().model_selection_at(rect, at) == Some(ModelSelection::Element("extrude1".into())));
        click_with(&mut h, at, egui::Modifiers::NONE);
        let f = h.state_mut().docs[0].cut_pattern.as_mut().unwrap();
        f.counts[0] = "4".into();
        f.steps[0] = "12".into();
        h.run();
        let params = inbox
            .try_iter()
            .filter_map(|r| match r {
                Request::Preview(Some(("pattern_cuts", p))) => Some(p),
                _ => None,
            })
            .last()
            .unwrap();
        assert_eq!(params["sources"], json!(["extrude1"]));
        assert_eq!(params["count_x"], 4);
        assert_eq!(params["step_x"], 12.0);
        let result = session.trial("pattern_cuts", &params, |_, reply| previewed(reply.clone(), &params["name"])).unwrap();
        let modeled = result.expect("a copy of the test16 tab builds");
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((params.clone(), Ok(modeled)));
        h.run();
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("pattern_cuts", p) if p == params)));
    }

    #[test]
    fn a_selected_work_axis_starts_the_circular_pattern_with_a() {
        use datum_math::Vec3;

        for tree in [true, false] {
            let (mut v, _) = viewer("sheet_circular_pattern.json");
            let d = &mut v.docs[0];
            d.model.as_mut().unwrap().feature_values.insert(
                "axis1".into(),
                Arc::new(datum_ops::Value::Axis(datum_ops::WorkAxis { origin: Vec3::ZERO, direction: Vec3::new(0.0, 0.0, 1.0) })),
            );
            if tree {
                d.tree.selected = Some("axis1".into());
            } else {
                d.selection_mode = SelectionMode::Auxiliary;
                d.camera.set(Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 1.0));
                let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 450.0));
                let cursor = rect.center();
                let hit = v.model_selection_at(rect, cursor);
                assert!(matches!(&hit, Some(ModelSelection::Axis(name)) if name == "axis1"));
                v.select_model_object(hit, false);
            }
            let mut h = egui_kittest::Harness::builder().with_size([650.0, 450.0]).build_ui_state(
                |ui, v: &mut Viewer| {
                    v.shortcuts(ui);
                    v.cut_pattern_window(ui.ctx());
                },
                v,
            );
            h.key_press(egui::Key::A);
            h.run();
            let form = h.state().docs[0].cut_pattern.as_ref().unwrap();
            assert!(form.circular);
            assert_eq!(form.axis.as_ref().unwrap().feature, "axis1");
            assert!(!form.picking_axis);
        }
    }

    #[test]
    fn a_selected_cylindrical_face_starts_the_circular_pattern_with_a() {
        use datum_math::Vec3;

        let fixture = "sheet_circular_pattern.json";
        let (mut v, _) = viewer(fixture);
        let mut session = Session::default();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models").join(fixture);
        session.execute("open", &json!({"path": path})).unwrap();
        let pic = picture(&session, None, None, &mut MeshCache::default());
        let d = &mut v.docs[0];
        d.selection_mode = SelectionMode::Auxiliary;
        d.camera.set(Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 1.0));
        let m = d.model.as_mut().unwrap();
        m.scene = pic.scene;
        m.bodies = pic.bodies;
        m.feature_values = pic.feature_values;
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 450.0));
        let (anchor, radius) = sphere(&m.scene);
        d.camera.fit(m.scene.bounds, f64::from(rect.width() / rect.height()));
        let (vp, _) = d.camera.matrices(anchor, f64::from(rect.width() / rect.height()), radius);
        let cursor = on_screen(&vp, Vec3::new(24.0, 7.0, 1.0) - anchor, rect).unwrap();
        let hit = v.model_selection_at(rect, cursor);
        let Some(ModelSelection::CylinderFace(body, face)) = &hit else { panic!("expected a cylinder at {cursor:?}") };
        assert_eq!(body, "pattern1");
        let face = format!("{face:?}");
        v.select_model_object(hit, false);
        let mut h = egui_kittest::Harness::builder().build_ui_state(|ui, v: &mut Viewer| v.shortcuts(ui), v);
        h.key_press(egui::Key::A);
        h.run();
        let form = h.state().docs[0].cut_pattern.as_ref().unwrap();
        assert!(form.circular);
        let axis = form.axis.as_ref().unwrap();
        assert_eq!(axis.feature, "pattern1");
        assert_eq!(axis.face.as_deref(), Some(face.as_str()));
    }

    #[test]
    fn a_opens_the_pattern_without_a_source() {
        let (mut v, _) = viewer("sheet_circular_pattern.json");
        let d = &mut v.docs[0];
        d.model.as_mut().unwrap().inspect["features"] = json!([]);
        d.tree.selected = None;
        d.model_selection.clear();
        let mut h = egui_kittest::Harness::builder().build_ui_state(|ui, v: &mut Viewer| v.shortcuts(ui), v);
        h.key_press(egui::Key::A);
        h.run();
        let form = h.state().docs[0].cut_pattern.as_ref().unwrap();
        assert!(form.target.is_none());
        assert!(!form.circular);
    }

    #[test]
    fn the_pattern_axis_picker_reaches_a_cut_wall_in_element_mode() {
        use datum_math::Vec3;

        let fixture = "sheet_circular_pattern.json";
        let (mut v, _) = viewer(fixture);
        let mut session = Session::default();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models").join(fixture);
        session.execute("open", &json!({"path": path})).unwrap();
        let pic = picture(&session, None, None, &mut MeshCache::default());
        let d = &mut v.docs[0];
        d.selection_mode = SelectionMode::Elements;
        d.camera.set(Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 2.0, 1.0));
        let m = d.model.as_mut().unwrap();
        m.scene = pic.scene;
        m.bodies = pic.bodies;
        m.feature_values = pic.feature_values;
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 450.0));
        let (anchor, radius) = sphere(&m.scene);
        let aspect = f64::from(rect.width() / rect.height());
        d.camera.fit(m.scene.bounds, aspect);
        let (vp, _) = d.camera.matrices(anchor, aspect, radius);
        let m = v.docs[0].model.as_ref().unwrap();
        let body_index = m.bodies.iter().position(|name| name == "pattern1").unwrap();
        let datum_ops::Value::Body(body) = m.feature_values["pattern1"].as_ref() else { panic!("a sheet body") };
        let mesh = &m.scene.bodies[body_index];
        assert!(
            mesh.triangles
                .iter()
                .zip(&mesh.faces)
                .filter(|(_, id)| { body.faces().iter().any(|f| f.id == **id && matches!(f.surface, datum_brep::Surface::Cylinder(c) if !c.convex)) })
                .any(|(t, id)| {
                    let cursor = on_screen(&vp, (t[0] + t[1] + t[2]) * (1.0 / 3.0) - anchor, rect);
                    let id = format!("{id:?}");
                    cursor
                        .and_then(|cursor| v.pattern_axis_at(rect, cursor))
                        .is_some_and(|(axis, _)| axis.feature == "pattern1" && axis.face.as_deref() == Some(id.as_str()))
                }),
            "the axis picker must reach a visible inner cylindrical wall"
        );
    }

    #[test]
    fn editing_a_circular_pattern_restores_its_axis_and_sweep() {
        let (mut v, inbox) = viewer("sheet_circular_pattern.json");
        v.reedit("pattern1");
        let mut h = egui_kittest::Harness::builder().with_size([650.0, 450.0]).build_ui_state(|ui, v: &mut Viewer| v.cut_pattern_window(ui.ctx()), v);
        let params = json!({"name": "pattern1", "body": "cut1", "sources": ["cut1"], "editing": true, "axis": "axis1", "count": 4, "angle": 360.0});
        h.get_by_label("Circular pattern");
        h.get_by_label("axis1");
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("pattern_cuts", p))) if p == params)));
        h.get_by_label("Select axis").click();
        h.run();
        assert!(h.state().docs[0].cut_pattern.as_ref().unwrap().picking_axis);
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(None))));
    }

    #[test]
    fn editing_a_sheet_pattern_can_leave_just_the_source_and_needs_both_steps() {
        let (mut v, inbox) = viewer("mirror_sheet_cuts.json");
        let m = v.docs[0].model.as_mut().unwrap();
        m.inspect["features"].as_array_mut().unwrap().push(json!({
            "name": "pattern1", "op": "pattern_cuts", "inputs": ["mirror1", "extrude1", "sketch3"], "sources": ["extrude1"],
            "count_x": 2, "count_y": 1, "step_x": 10.0, "step_y": 10.0
        }));
        v.reedit("pattern1");
        assert!(v.docs[0].model_selection == [ModelSelection::Element("extrude1".into())]);
        let f = v.docs[0].cut_pattern.as_mut().unwrap();
        f.counts[0] = "1".into();
        f.steps[0].clear();
        let mut h = egui_kittest::Harness::builder().with_size([650.0, 450.0]).build_ui_state(|ui, v: &mut Viewer| v.cut_pattern_window(ui.ctx()), v);
        h.get_by_label("Enter the steps for both axes");
        assert!(!inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("pattern_cuts", _))))));
        h.state_mut().docs[0].cut_pattern.as_mut().unwrap().steps[0] = "pitch / 2".into();
        h.run();
        let expected = json!({"name": "pattern1", "editing": true, "body": "mirror1", "sources": ["extrude1"],
            "count_x": 1, "count_y": 1, "step_x": "pitch / 2", "step_y": 10.0});
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("pattern_cuts", p))) if p == expected)));
        h.get_by_label("Select elements").click();
        h.run();
        h.state_mut().select_model_object(Some(ModelSelection::Element("pattern1".into())), false);
        h.run();
        h.get_by_label("Select earlier operations on this body");
        assert!(!inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("pattern_cuts", _))))));
        h.state_mut().select_model_object(Some(ModelSelection::Element("mirror1".into())), false);
        h.state_mut().select_model_object(Some(ModelSelection::Element("extrude1".into())), true);
        h.run();
        let mut expected = expected;
        expected["sources"] = json!(["mirror1", "extrude1"]);
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("pattern_cuts", p))) if p == expected)));
    }

    #[test]
    fn a_sheet_pattern_editor_applies_changes_to_multiple_instances() {
        let (mut v, inbox) = viewer("sheet_pattern_cuts.json");
        v.reedit("grid");
        let mut h = egui_kittest::Harness::builder().with_size([900.0, 650.0]).build_ui_state(|ui, v: &mut Viewer| v.cut_pattern_window(ui.ctx()), v);
        h.get_by_label("Select instances").click();
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::PatternInstances(Some(name)) if name == "grid")));

        let instances = &mut h.state_mut().docs[0].cut_pattern.as_mut().unwrap().instances;
        instances.select([1, 0], false);
        instances.select([2, 0], true);
        instances.offset = ["5".into(), "-2".into()];
        h.run();
        h.get_by_label("Apply offset").click();
        h.run();
        let moved = json!([{"cell": [1, 0], "offset": [5.0, -2.0]}, {"cell": [2, 0], "offset": [5.0, -2.0]}]);
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("pattern_cuts", p))) if p["instances"] == moved)));

        h.get_by_label("Suppress").click();
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("pattern_cuts", p)))
            if p["instances"][0]["suppressed"] == true && p["instances"][1]["suppressed"] == true)));

        h.get_by_label("Restore").click();
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("pattern_cuts", p))) if p["instances"] == moved)));
    }

    #[test]
    fn a_sheet_mirror_restores_sources_and_can_change_its_plane_and_group() {
        let (mut v, inbox) = viewer("sheet_mirror_flange_group.json");
        v.reedit("mirror1");
        let original = json!({"name": "mirror1", "editing": true, "body": "pattern1",
            "sources": ["flange1", "extrude1", "pattern1"], "auto": true});
        let saved = &v.docs[0].mirror.as_ref().unwrap();
        assert_eq!(saved.params(), ("mirror_cuts", original.clone()));
        assert_eq!(v.docs[0].model_selection.len(), 3);
        let mut h = egui_kittest::Harness::builder().with_size([700.0, 500.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.mirror_window(ui.ctx());
                v.show_input_for_selection();
            },
            v,
        );
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("mirror_cuts", p))) if p == original)));
        h.get_by_label("Select elements").click();
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::ShowInput(Some(name)) if name == "mirror1")));
        h.state_mut().select_model_object(Some(ModelSelection::Element("pattern1".into())), true);
        h.run();
        let mut edited = original.clone();
        edited["sources"] = json!(["flange1", "extrude1"]);
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("mirror_cuts", p))) if p == edited)));
        h.state_mut().select_model_object(None, false);
        h.run();
        h.get_by_label("Select at least one source element");
        assert!(h.state().docs[0].mirror.as_ref().unwrap().elements);
        assert!(!inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(_)))));
        for (i, name) in ["flange1", "extrude1"].into_iter().enumerate() {
            h.state_mut().select_model_object(Some(ModelSelection::Element(name.into())), i > 0);
        }
        h.run();
        h.get_by_label("Choose plane").click();
        h.run();
        let target = h.state_mut().docs[0].mirror_target.take().unwrap();
        h.state_mut().open_mirror(target, json!({"inputs": ["plane1"]}), "plane1".into());
        h.run();
        let manual = json!({"name": "mirror1", "editing": true, "body": "pattern1", "sources": ["flange1", "extrude1"], "support": "plane1"});
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("mirror_cuts", p))) if p == manual)));
        h.get_by_label("Use automatic midplane").click();
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("mirror_cuts", p))) if p == edited)));
    }

    #[test]
    fn editing_a_mirror_shows_its_original_body_in_the_picker() {
        let mut session = Session::default();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/sheet_mirror_flange_group.json");
        session.execute("open", &json!({"path": path})).unwrap();
        let pic = picture_at_input(&session, None, None, Some("mirror1"), &mut MeshCache::default());
        assert_eq!(pic.bodies, ["pattern1"]);
    }

    /// A plane given by a work plane or by a face of another part goes into the inputs.
    #[test]
    fn a_mirrors_plane_is_given_as_the_model_takes_it() {
        let form = |plane: Json| MirrorForm {
            name: "m".into(),
            target: PartTarget { body: "a".into(), sources: Vec::new() },
            elements: false,
            plane,
            plane_label: String::new(),
            turn: true,
            axis: datum_ops::TurnAxis::X,
            editing: false,
            picking_sources: false,
            prior_selection: None,
            sent: None,
        };
        assert_eq!(form(json!({"inputs": ["wall"]})).params().1, json!({"name": "m", "op": "mirror", "inputs": ["a", "wall"], "turn": "x"}));
        assert_eq!(
            form(json!({"inputs": ["b"], "face": "f1"})).params().1,
            json!({"name": "m", "op": "mirror", "inputs": ["a", "b"], "face": "f1", "turn": "x"})
        );
        let mut edit = form(Json::Null);
        (edit.editing, edit.turn) = (true, false);
        assert_eq!(edit.params(), ("edit", json!({"name": "m", "inputs": ["a"], "base": null, "face": null, "turn": null})));
    }

    /// The flange feature's fields as the model takes them.
    #[test]
    fn flange_params_are_the_features_fields() {
        let faces = ["ab".to_string(), "cd".to_string()];
        let form = FlangeForm {
            path: None,
            profile_sketch: String::new(),
            picking_profile: false,
            name: "flange1".into(),
            height: "20".into(),
            angle: "h + 5".into(),
            flip: true,
            round: true,
            flush: true,
            corner: "miter",
            along: false,
            level: false,
            extent: "center",
            a: "30".into(),
            b: String::new(),
            from_end: false,
            bend: "round",
            to: [(String::new(), String::new()), ("joint".into(), "1".into()), ("joint".into(), String::new())],
            face: None,
            reaches: false,
            gap: String::new(),
            fresh: false,
            sent: None,
            editing: false,
            edges: None,
        };
        assert_eq!(
            form.params("sheet1", &faces),
            json!({"name": "flange1", "op": "flange", "inputs": ["sheet1", "joint"], "edges": ["ab", "cd"], "height": 20.0, "height_along": false, "level_walls": false, "angle": "h + 5",
                "flip": true, "relief": "round", "corner": "miter", "extent": {"kind": "center", "width": 30.0}, "bend_relief": "round", "bend_position": "flush",
                "to": {"end": {"plane": "joint", "gap": 1.0}, "top": {"plane": "joint", "gap": 0.0}}})
        );
    }

    /// A flange to a face says the body and the face, takes its height (a right angle, no
    /// `height_along`, no `to.top`) and sends the body second (D305); off again, an edit clears
    /// the face.
    #[test]
    fn a_flange_to_a_face_takes_the_face_and_the_height() {
        let face = format!("{:?}", datum_brep::TopoId(0xab));
        let mut form = FlangeForm {
            path: None,
            profile_sketch: String::new(),
            picking_profile: false,
            name: "flange1".into(),
            height: "20".into(),
            angle: "45".into(),
            flip: true,
            round: false,
            flush: false,
            corner: "open",
            along: true,
            level: false,
            extent: "edge",
            a: String::new(),
            b: String::new(),
            from_end: false,
            bend: "none",
            to: [("start".into(), String::new()), (String::new(), String::new()), ("joint".into(), String::new())],
            face: Some(("sheet1".into(), face.clone())),
            reaches: true,
            gap: "0.5".into(),
            fresh: false,
            sent: None,
            editing: false,
            edges: None,
        };
        assert_eq!(
            form.params("sheet2", std::slice::from_ref(&face)),
            json!({"name": "flange1", "op": "flange", "inputs": ["sheet2", "start", "sheet1"], "edges": [face], "height": 20.0, "height_along": false,
                "level_walls": false, "angle": 90.0, "flip": true, "relief": "square", "corner": "open", "extent": {"kind": "edge"}, "bend_relief": "none",
                "bend_position": "outside", "to": {"start": {"plane": "start", "gap": 0.0}}, "to_face": {"face": face, "from": "sheet1", "gap": 0.5}})
        );
        // Back to the height and angle, an edit says the face is gone.
        form.reaches = false;
        form.editing = true;
        assert_eq!(form.fields()["to_face"], Json::Null);
    }

    #[test]
    fn e_picks_the_face_sketch_line_and_previews_a_bend() {
        let (mut v, inbox) = viewer("bend.json");
        let mut session = Session::default();
        session.execute("open", &json!({"path": reference_model("bend.json")})).unwrap();
        session.execute("remove", &json!({"name": "bend1"})).unwrap();
        let p = picture(&session, None, None, &mut MeshCache::default());
        let m = v.docs[0].model.as_mut().unwrap();
        m.scene = p.scene;
        m.bodies = p.bodies;
        m.begun = p.begun;
        m.lines = p.lines;
        m.contours = p.contours;
        m.ends = p.ends;
        m.feature_values = p.feature_values;
        m.inspect = p.inspect;
        v.docs[0].camera.distance = 100.0;
        let line = v.docs[0].model.as_ref().unwrap().lines.iter().find(|l| l.sketch == "sketch2").unwrap();
        let at = screen_of(&v, (line.ends[0] + line.ends[1]) * 0.5);
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                let offset = r.hover_pos().or(r.interact_pointer_pos()).map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.pick_input(ui, rect, &r, offset);
                v.bend_window(ui.ctx());
            },
            v,
        );
        h.key_press(egui::Key::E);
        h.run();
        assert_eq!(h.state().docs[0].picking, Some(Purpose::Flange));
        click_with(&mut h, at, egui::Modifiers::NONE);
        let form = h.state().docs[0].bend.as_ref().unwrap();
        assert_eq!(form.selection.as_ref().unwrap().strips.len(), 2);
        let params = form.params().unwrap();
        assert_eq!(params, json!({"name": "bend1", "op": "bend", "inputs": ["extrude1", "sketch2"], "line": "l1", "angle": "90", "flip": false}));
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("add", p))) if p == params)));
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((params, Ok(json!({}))));
        h.get_by_label("Other side").click();
        h.run();
        let params = h.state().docs[0].bend.as_ref().unwrap().params().unwrap();
        assert_eq!(params["flip"], true);
        h.key_press(egui::Key::Enter);
        h.run();
        let requests: Vec<_> = inbox.try_iter().collect();
        assert!(requests.iter().any(|r| matches!(r, Request::Preview(Some(("add", p))) if p == &params)));
        assert!(!requests.iter().any(|r| matches!(r, Request::Command("add", _))));
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((params.clone(), Ok(json!({}))));
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("add", p) if p == params)));
    }

    /// With edges picked, the flange form previews, and Enter on a fresh preview makes it.
    #[test]
    fn enter_makes_a_flange_on_a_fresh_preview() {
        let (v, inbox) = viewer("symmetric_plate.json");
        let face = datum_brep::TopoId(0xab);
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(|ui, v: &mut Viewer| v.flange_window(ui.ctx()), v);
        h.state_mut().docs[0].flange_edges = vec![("sheet1".into(), face)];
        h.state_mut().open_flange();
        h.run();
        h.get_by_label("Height");
        let params = h.state().docs[h.state().active].flange.as_ref().unwrap().params("sheet1", &[format!("{face:?}")]);
        let previews: Vec<Json> = inbox.try_iter().filter_map(|r| if let Request::Preview(Some(("add", p))) = r { Some(p) } else { None }).collect();
        assert_eq!(previews.last(), Some(&params));
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((params.clone(), Ok(json!({"body": "flange1"}))));
        h.key_press(egui::Key::Enter);
        h.run();
        let sent: Vec<Request> = inbox.try_iter().collect();
        let made = sent.iter().find_map(|r| if let Request::Command("add", p) = r { Some(p) } else { None }).expect("the flange");
        assert_eq!((&made["op"], &made["edges"]), (&json!("flange"), &json!([format!("{face:?}")])));
        assert!(h.state().docs[h.state().active].flange.is_none() && h.state().docs[h.state().active].flange_edges.is_empty());
    }

    /// The face clicked for a flange's `to_face` is the body's and the face's under the cursor;
    /// the edges picked stay (D305).
    #[test]
    fn a_click_picks_the_face_a_flange_reaches() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        // The picture of the plate, the camera on it: the harness's fixture holds no bodies.
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        let p = picture(&session, None, None, &mut MeshCache::default());
        let m = v.docs[v.active].model.as_mut().unwrap();
        (m.scene, m.bodies) = (p.scene, p.bodies);
        v.docs[v.active].camera.target = datum_math::Vec3::new(40.0, 20.0, 0.0);
        v.docs[v.active].camera.distance = 200.0;
        let ends = vec![("plate".to_string(), datum_brep::TopoId(0xab))];
        v.docs[v.active].flange_edges = ends.clone();
        v.open_flange();
        v.docs[v.active].flange.as_mut().unwrap().reaches = true;
        v.pick(Purpose::FlangeFace);
        let at = screen_of(&v, datum_math::Vec3::new(40.0, 20.0, 0.0));
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                let offset = r.hover_pos().or(r.interact_pointer_pos()).map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.pick_input(ui, rect, &r, offset);
            },
            v,
        );
        h.run();
        click_with(&mut h, at, egui::Modifiers::NONE);
        let d = &h.state().docs[h.state().active];
        assert!(d.picking.is_none(), "the pick is done");
        assert_eq!(d.flange.as_ref().and_then(|f| f.face.as_ref()).map(|(b, _)| b.as_str()), Some("plate"));
        assert_eq!(d.flange_edges, ends, "the edges picked stay");
    }

    /// A flange form turned to a face takes the nearest face of another body by itself: the form
    /// shows it and previews at once, the body after the sheet, the angle a right one (D305).
    #[test]
    fn a_flange_to_a_face_takes_the_nearest_face() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        // The picture of the two bodies: the harness's fixture holds none; the sheet is its own
        // (a preview shows its result, not it).
        let m = v.docs[0].model.as_mut().unwrap();
        (m.bodies, m.solids) = (vec!["sheet1".into()], solids_of("flange-to-face.json", &["sheet2", "sheet1"]));
        // The end the model's own flange reaches a face of `sheet1` from.
        let edge = datum_brep::TopoId::parse("17206c597981549f936005f253d53241").unwrap();
        v.docs[v.active].flange_edges = vec![("sheet2".into(), edge)];
        v.open_flange();
        let mut h = form_harness(v);
        h.run();
        inbox.try_iter().for_each(drop);
        h.get_by_label("Reach a face of another body").click();
        h.run();
        let form = h.state().docs[h.state().active].flange.as_ref().unwrap();
        assert!(form.reaches);
        // The face the model's own flange reaches there.
        assert_eq!(form.face, Some(("sheet1".to_string(), "221cb04492bc43285fa46a76f3d3f05a".to_string())), "the nearest face is taken");
        let want = inbox.try_iter().filter_map(|r| if let Request::Preview(Some(("add", p))) = r { Some(p) } else { None }).last();
        let want = want.expect("a preview of the face taken");
        assert_eq!((&want["inputs"], &want["to_face"]["from"], &want["angle"]), (&json!(["sheet2", "sheet1"]), &json!("sheet1"), &json!(90.0)));
    }

    /// A side edge of a flat sheet is a flange's edge like an end's (D311): the click takes it, and
    /// the form takes the nearest face of another body by itself and previews with it.
    #[test]
    fn a_side_edge_reaches_a_face() {
        let (mut v, inbox) = viewer("flange-to-face-side.json");
        // The picture of the model before its flange: the sheet's side edge is still whole there.
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/flange-to-face-side.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        session.execute("remove", &json!({"name": "flange_to_face"})).unwrap();
        let p = picture(&session, None, None, &mut MeshCache::default());
        let m = v.docs[v.active].model.as_mut().unwrap();
        (m.scene, m.bodies, m.solids, m.ends, m.contours) = (p.scene, p.bodies, p.solids, p.ends, p.contours);
        let sheet = m.bodies.iter().position(|n| n == "flat_sheet").unwrap();
        // The long side edge of the sheet along its path, on its outer surface: the one at z = 0.
        let edge = m
            .ends
            .iter()
            .find(|(k, _, [a, b])| *k == sheet && a.z.abs() < 1e-9 && b.z.abs() < 1e-9 && a.y.abs() < 1e-9 && b.y.abs() < 1e-9)
            .map(|(_, id, _)| *id)
            .expect("the side edge is an edge a flange stands on");
        v.docs[v.active].camera.target = datum_math::Vec3::new(-50.0, 0.0, 0.0);
        v.docs[v.active].camera.distance = 800.0;
        v.pick(Purpose::Flange);
        let at = screen_of(&v, datum_math::Vec3::new(-50.0, 0.0, 0.0));
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                let offset = r.hover_pos().or(r.interact_pointer_pos()).map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.pick_input(ui, rect, &r, offset);
                v.flange_window(ui.ctx());
            },
            v,
        );
        h.run();
        click_with(&mut h, at, egui::Modifiers::NONE);
        assert_eq!(h.state().docs[0].flange_edges, vec![("flat_sheet".to_string(), edge)], "the side edge is picked");
        h.state_mut().open_flange();
        h.run();
        inbox.try_iter().for_each(drop);
        h.get_by_label("Reach a face of another body").click();
        h.run();
        let d = &h.state().docs[h.state().active];
        let form = d.flange.as_ref().unwrap();
        assert!(form.reaches);
        // The plate's flat face the bend reaches, taken by itself: the plane through the line of
        // the case's bend.
        let plate = d.model.as_ref().unwrap().solids.iter().find(|(n, _)| n == "target_plate").and_then(|(_, v)| v.body()).unwrap();
        let line = datum_math::Vec3::new(0.0, 0.0, -53.85);
        let face = plate
            .faces()
            .iter()
            .find(|f| {
                f.surface.plane().is_some_and(|p| {
                    let n = p.normal * (1.0 / p.normal.dot(p.normal).sqrt());
                    (line - p.origin).dot(n).abs() < 1e-9
                })
            })
            .unwrap()
            .id;
        assert_eq!(form.face, Some(("target_plate".to_string(), format!("{face:?}"))), "the nearest face is taken");
        let want = inbox.try_iter().filter_map(|r| if let Request::Preview(Some(("add", p))) = r { Some(p) } else { None }).last();
        let want = want.expect("a preview of the face taken");
        assert_eq!(
            (&want["inputs"], &want["to_face"]["from"], &want["to_face"]["face"], &want["angle"]),
            (&json!(["flat_sheet", "target_plate"]), &json!("target_plate"), &json!(format!("{face:?}")), &json!(90.0))
        );
        h.get_by_label("Other side").click();
        h.run();
        let form = h.state().docs[0].flange.as_ref().unwrap();
        assert!(form.flip);
        assert_eq!(form.face, Some(("target_plate".to_string(), format!("{face:?}"))));
        let want = inbox.try_iter().filter_map(|r| if let Request::Preview(Some(("add", p))) = r { Some(p) } else { None }).last().unwrap();
        assert_eq!(want["flip"], true);
        assert_eq!(want["to_face"]["face"], format!("{face:?}"));
    }

    /// With no face of another body to reach, the form waits for one to be picked; then the body
    /// is its second input and the angle a right one (D305).
    #[test]
    fn a_flange_to_a_face_waits_with_no_face_to_reach() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        // The sheet alone: no other body in the picture to reach.
        v.docs[0].model.as_mut().unwrap().solids = solids_of("flange-to-face.json", &["sheet2"]);
        let edge = datum_brep::TopoId::parse("17206c597981549f936005f253d53241").unwrap();
        v.docs[v.active].flange_edges = vec![("sheet2".into(), edge)];
        v.open_flange();
        let mut h = form_harness(v);
        h.run();
        inbox.try_iter().for_each(drop);
        h.get_by_label("Reach a face of another body").click();
        h.run();
        let form = h.state().docs[h.state().active].flange.as_ref().unwrap();
        assert!(form.reaches && form.face.is_none(), "no face is taken by itself");
        assert!(inbox.try_iter().all(|r| !matches!(r, Request::Preview(Some(_)))), "nothing to preview before a face");
        h.get_by_label("no face picked");
        // The face picked, the flange reaches it: the body comes after the sheet.
        h.state_mut().docs[0].flange.as_mut().unwrap().face = Some(("target".into(), format!("{:?}", datum_brep::TopoId(0xcd))));
        h.run();
        let want = inbox.try_iter().filter_map(|r| if let Request::Preview(Some(("add", p))) = r { Some(p) } else { None }).last();
        let want = want.expect("a preview");
        assert_eq!((&want["inputs"], &want["to_face"]["from"], &want["angle"]), (&json!(["sheet2", "target"]), &json!("target"), &json!(90.0)));
    }

    /// Esc while a face is picked for the flange form keeps the form and the edges it stands on
    /// (D305): it only gives up the pick.
    #[test]
    fn escape_keeps_the_flange_whose_face_is_picked() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        v.docs[v.active].flange_edges = vec![("plate".into(), datum_brep::TopoId(0xab))];
        v.open_flange();
        v.docs[v.active].flange.as_mut().unwrap().reaches = true;
        v.pick(Purpose::FlangeFace);
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                v.flange_window(ui.ctx());
                v.pick_input(ui, rect, &r, None);
            },
            v,
        );
        h.run();
        h.key_press(egui::Key::Escape);
        h.run();
        let d = &h.state().docs[h.state().active];
        assert!(d.picking.is_none(), "the pick is given up");
        assert_eq!(d.flange_edges.len(), 1, "the edges picked stay");
        assert!(d.flange.is_some(), "the form stays");
    }

    /// Esc while ends are picked for a flange drops them and stops picking.
    #[test]
    fn escape_drops_the_ends_picked() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        v.pick(Purpose::Flange);
        v.docs[v.active].flange_edges = vec![("sheet1".into(), datum_brep::TopoId(0xab))];
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                v.pick_input(ui, rect, &r, None);
            },
            v,
        );
        h.run();
        h.key_press(egui::Key::Escape);
        h.run();
        assert!(h.state().docs[h.state().active].picking.is_none() && h.state().docs[h.state().active].flange_edges.is_empty());
    }

    /// An arc on the chain (a rolled section, D200): E on it asks for sheet metal along the
    /// chain, not for a face that has no closed contour to take.
    #[test]
    fn e_on_an_arc_of_an_open_chain_makes_sheet_metal() {
        let (mut h, inbox) = with_open_chain("l2", Some("Лист"));
        let p = h.state_mut().docs[0].sketch.as_mut().unwrap().placed.as_mut().unwrap();
        for (n, at) in [("q4", [300.0, 100.0]), ("q5", [250.0, 100.0])] {
            p.solved.points.insert(n.into(), datum_math::Vec2::new(at[0], at[1]));
        }
        p.arcs.insert("a1".into(), serde_json::from_value(json!({"center": "q5", "from": "q3", "to": "q4"})).unwrap());
        h.state_mut().docs[0].sketch.as_mut().unwrap().selected = vec![Pick::Curve("a1".into())];
        h.run();
        inbox.try_iter().for_each(drop);
        h.key_press(egui::Key::E);
        h.run();
        let sheet = inbox.try_iter().find_map(|r| if let Request::Preview(Some(("sheet", p))) = r { Some(p) } else { None });
        assert_eq!(sheet.expect("a sheet preview")["path"], "a1");
    }

    /// E on a curve of a group asks for sheet metal of the group, not of the curve: its name
    /// outlives the elements a rebuild of the group replaces.
    #[test]
    fn e_on_a_curve_of_a_group_makes_sheet_metal_of_the_group() {
        let (mut h, inbox) = with_open_chain("l1", Some("Лист"));
        // The chain's two curves in a group, as the window's polygon leaves its sides.
        h.state_mut().docs[0].sketch.as_mut().unwrap().placed.as_mut().unwrap().groups.insert("polygon1".into(), vec!["l1".into(), "l2".into()]);
        h.run();
        h.key_press(egui::Key::E);
        h.run();
        let sheet = inbox.try_iter().find_map(|r| if let Request::Preview(Some(("sheet", p))) = r { Some(p) } else { None });
        let sheet = sheet.expect("a sheet preview");
        assert_eq!(sheet["path"], "polygon1");
        assert!(matches!(sheet["start"].as_str(), Some("q1" | "q3")), "an end of the group's chain: {sheet}");
    }

    /// A sheet whose path is a group keeps that name when the form opens from its row: a change
    /// of the width sends no path, so a rebuild of the group does not need the sheet edited.
    #[test]
    fn a_sheet_changed_from_its_row_keeps_the_group_of_its_path() {
        let (mut v, _inbox) = viewer("sheet_panel.json");
        let features = v.docs[v.active].model.as_mut().unwrap().inspect["features"].as_array_mut().unwrap();
        features.iter_mut().find(|f| f["name"] == "panel").unwrap()["path"] = json!("polygon1");
        v.reedit("panel");
        let x = v.docs[v.active].extrusion.as_ref().expect("the form");
        assert!(x.editing && matches!(&x.kind, Kind::Sheet(path, _) if path == "polygon1"), "the group kept");
        let (_, params) = x.params("path", false, None);
        assert!(params.get("path").is_none(), "the path is not sent again: {params}");
    }

    /// Without a sheet rule chosen the form refuses: no preview, and Enter makes nothing.
    #[test]
    fn sheet_metal_needs_a_sheet_rule() {
        let (mut h, inbox) = with_open_chain("l1", None);
        h.key_press(egui::Key::E);
        h.run();
        h.get_by_label("Choose a sheet rule in the toolbar (Rule)");
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(!inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(_)) | Request::Command(..))));
    }

    /// With a sheet rule chosen, E on a curve of the closed outline asks for a face of sheet
    /// metal: no depth, the side flipped by its button, Enter on a fresh preview makes it.
    #[test]
    fn e_on_a_closed_contour_with_a_sheet_rule_makes_a_face() {
        let (mut h, inbox) = with_open_chain("bottom", Some("Лист"));
        h.key_press(egui::Key::E);
        h.run();
        let previews = |inbox: &std::sync::mpsc::Receiver<Request>| -> Vec<Json> {
            inbox.try_iter().filter_map(|r| if let Request::Preview(Some(("plate", p))) = r { Some(p) } else { None }).collect()
        };
        let first = previews(&inbox).pop().expect("a plate preview");
        assert_eq!((&first["profiles"], &first["rule"], &first["name"]), (&json!(["bottom"]), &json!("Лист"), &json!("plate1")));
        assert!(first.get("z1").is_none() && first.get("flip").is_none());
        h.get_by_label("Thickness from the rule: Лист");
        h.get_by_label("Other side").click();
        h.run();
        let flipped = previews(&inbox).pop().expect("a preview of the other side");
        assert_eq!(flipped["flip"], true);
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((flipped.clone(), Ok(json!({"body": "plate1"}))));
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("plate", p) if p == flipped)));
    }

    /// `with_open_chain` with the outline's sketch laid on a face of a body that `op` began (a
    /// `plate` is sheet metal), grown by a join first when `grown`.
    fn on_a_face_of(op: &str, grown: bool) -> (egui_kittest::Harness<'static, Viewer>, std::sync::mpsc::Receiver<Request>) {
        let (mut h, inbox) = with_open_chain("bottom", Some("Лист"));
        let features = h.state_mut().docs[0].model.as_mut().unwrap().inspect["features"].as_array_mut().unwrap();
        let base = if grown { "grown" } else { "base" };
        let outline = features.iter_mut().find(|f| f["name"] == "outline").unwrap();
        (outline["inputs"], outline["face"]) = (json!([base]), json!("top"));
        features.push(json!({"name": "base", "op": op}));
        if grown {
            features.push(json!({"name": "grown", "op": "extrude", "mode": "join", "inputs": ["base", "other"]}));
        }
        (h, inbox)
    }

    /// A sketch on a face of an ordinary body is extruded whatever rule the toolbar shows: never a plate.
    #[test]
    fn a_sketch_on_a_face_is_no_new_plate() {
        let (mut h, inbox) = on_a_face_of("extrude", false);
        h.key_press(egui::Key::E);
        h.run();
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(sent.iter().any(|r| matches!(r, Request::Preview(Some(("extrude", p))) if p["mode"] == "join")), "{sent:?}");
        assert!(!sent.iter().any(|r| matches!(r, Request::Preview(Some(("plate", _))))));
        h.get_by_label("Depth");
    }

    /// A sketch on a face of sheet metal, even of a wall grown by a join, cuts through its thickness:
    /// no depth, no modes; Enter on a fresh preview makes the cut.
    #[test]
    fn a_sketch_on_a_face_of_sheet_metal_cuts_through() {
        for grown in [false, true] {
            let (mut h, inbox) = on_a_face_of("plate", grown);
            h.key_press(egui::Key::E);
            h.run();
            h.get_by_label("Cut through the sheet's thickness");
            assert!(h.query_by_label("Depth").is_none() && h.query_by_label("Symmetric").is_none() && h.query_by_label("Through").is_none());
            let want = json!({"name": "extrude1", "sketch": "outline", "mode": "cut"});
            let sent: Vec<Request> = inbox.try_iter().collect();
            assert!(matches!(sent.last(), Some(Request::Preview(Some(("extrude", p)))) if *p == want), "{sent:?}");
            h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((want.clone(), Ok(json!({"mode": "cut", "body": "grown"}))));
            h.run();
            h.get_by_label("Cut · grown");
            h.key_press(egui::Key::Enter);
            h.run();
            assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("extrude", p) if p == want)));
        }
    }

    /// With nothing selected in a sketch of a contour and a chain, E makes neither: it asks.
    #[test]
    fn e_with_a_contour_and_a_chain_asks_which() {
        let (mut h, inbox) = with_open_chain("bottom", Some("Лист"));
        h.state_mut().docs[0].sketch.as_mut().unwrap().selected.clear();
        h.key_press(egui::Key::E);
        h.run();
        assert!(h.state().docs[h.state().active].contour_hint.is_some() && h.state().docs[h.state().active].extrusion.is_none());
        assert!(!inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(_)))));
    }

    /// With a part rule (or none) a curve of the closed outline gives an extrusion.
    #[test]
    fn e_on_a_closed_contour_still_extrudes() {
        let (mut h, inbox) = with_open_chain("bottom", None);
        h.key_press(egui::Key::E);
        h.run();
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(sent.iter().any(|r| matches!(r, Request::Preview(Some(("extrude", _))))), "{sent:?}");
        assert!(!sent.iter().any(|r| matches!(r, Request::Preview(Some(("sheet", _))))));
    }

    /// E with nothing selected, in a sketch of several regions, asks for a contour and starts nothing.
    #[test]
    fn e_in_a_sketch_of_two_regions_asks_for_a_contour() {
        let (mut h, inbox) = extruding_in_sketch("symmetric_plate.json");
        // A circle off by itself beside the plate's outline: two regions.
        let p = h.state_mut().docs[0].sketch.as_mut().unwrap().placed.as_mut().unwrap();
        p.solved.points.insert("far".into(), datum_math::Vec2::new(500.0, 500.0));
        p.circles.insert("far_circle".into(), serde_json::from_value(json!({"center": "far", "diameter": 5})).unwrap());
        h.run();
        h.key_press(egui::Key::E);
        h.run();
        assert!(h.state().docs[h.state().active].sketch.is_some() && h.state().docs[h.state().active].extrusion.is_none());
        assert!(h.state().docs[h.state().active].contour_hint.is_some());
        assert!(!inbox.try_iter().any(|r| matches!(r, Request::Preview(_))));
    }

    /// Esc drops the form and its preview, and makes nothing.
    #[test]
    fn esc_drops_the_extrusion() {
        let (mut h, inbox) = extruding(false);
        h.run();
        h.key_press(egui::Key::E);
        h.run();
        h.key_press(egui::Key::Escape);
        h.run();
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(matches!(sent.last(), Some(Request::Preview(None))));
        assert!(!sent.iter().any(|r| matches!(r, Request::Command(..))));
        assert!(h.state().docs[h.state().active].extrusion.is_none());
    }

    /// A sketch of points alone (for a work plane) is no sketch to extrude: E does not take it, it
    /// waits for a click in the tree or on an edge of the sheet.
    #[test]
    fn e_leaves_a_sketch_of_points_alone() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        let features = v.docs[v.active].model.as_mut().unwrap().inspect["features"].as_array_mut().unwrap();
        features.push(json!({"name": "marks", "op": "sketch", "inputs": [], "sketch": {"points": {"p1": [1, 2]}}}));
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 900.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                egui::Panel::left("datum_side").min_size(340.0).show(ui, |ui| v.side(ui));
                v.extrusion_form(ui.ctx());
            },
            v,
        );
        h.run();
        h.key_press(egui::Key::E);
        h.run();
        assert!(h.state().docs[h.state().active].extrusion.as_ref().is_some_and(|x| x.sketch.is_none()), "waits");
    }

    /// With two sketches unused, E waits for a click in the tree.
    #[test]
    fn with_two_sketches_e_waits_for_the_tree() {
        let (mut h, _inbox) = extruding(true);
        h.run();
        h.key_press(egui::Key::E);
        h.run();
        h.get_by_label("Click a sketch in the tree, or an edge of the sheet for a flange");
        assert!(h.state().docs[h.state().active].extrusion.as_ref().is_some_and(|x| x.sketch.is_none()));
        h.get_by_label("other  ·  sketch").click();
        h.run();
        assert_eq!(h.state().docs[h.state().active].extrusion.as_ref().and_then(|x| x.sketch.as_deref()), Some("other"));
    }

    /// A new sketch opens on what it can project (D220): a skeleton far bigger than the sketch's
    /// own nothing is in the view, the other sketch's elements offered to P.
    #[test]
    fn a_new_sketch_shows_what_it_can_project() {
        let mut s = Session::default();
        let skeleton = json!({"points": {"a": [0, 0], "b": [400, 0], "c": [400, 300]},
            "lines": {"ab": {"from": "a", "to": "b"}, "bc": {"from": "b", "to": "c"}}});
        s.execute("add", &json!({"name": "skeleton", "op": "sketch", "sketch": skeleton})).unwrap();
        s.execute("add", &json!({"name": "s2", "op": "sketch", "sketch": {"points": {}}})).unwrap();
        let p = picture(&s, Some("s2"), None, &mut MeshCache::default());
        let (_, context) = p.editing.clone().unwrap();
        let feature = p.inspect["features"].as_array().unwrap().iter().find(|f| f["name"] == "s2").unwrap().clone();
        let sk = SketchEdit::new("s2".into(), context, feature, BTreeMap::new(), None);
        assert!(sk.draft.projectable.iter().any(|c| c.from == "skeleton" && c.entry.1 == "ab"));
        // The whole skeleton in the view: its middle in the middle, all of it within the height.
        assert_eq!(sk.camera.center, [200.0, 150.0]);
        assert!(sk.camera.half_height >= 200.0, "{}", sk.camera.half_height);
    }

    /// A preview shows what it makes, not the bodies it takes: the picture hands those along too,
    /// for a flange form to look a face up on one (D305).
    #[test]
    fn a_preview_hands_the_bodies_it_takes() {
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/flange-to-face.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        let mut p = picture(&session, None, None, &mut MeshCache::default());
        assert!(!p.bodies.iter().any(|b| b == "sheet2"), "the flange shows the sheet as its result: {:?}", p.bodies);
        preview_bodies(&session, &json!(["sheet2", "sheet1"]), &mut p);
        assert!(p.solids.iter().any(|(n, _)| n == "sheet2"), "the sheet the flange takes comes along");
        assert_eq!(p.solids.iter().filter(|(n, _)| n == "sheet1").count(), 1, "a body shown once is not twice");
    }

    /// Surroundings are listed after the parts, hidden as parts are and kept in sets (D247).
    #[test]
    fn a_turned_copy_hides_and_goes_into_a_set() {
        let mut s = Session::default();
        let square = json!({"points": {"a": [10, 10], "b": [50, 10], "c": [50, 40], "d": [10, 40]},
            "lines": {"ab": {"from": "a", "to": "b"}, "bc": {"from": "b", "to": "c"}, "cd": {"from": "c", "to": "d"}, "da": {"from": "d", "to": "a"}}});
        s.execute("add", &json!({"name": "o", "op": "sketch", "sketch": square})).unwrap();
        s.execute("extrude", &json!({"name": "plate", "sketch": "o", "mode": "new", "z1": 5})).unwrap();
        s.execute("add", &json!({"name": "copy", "op": "mirror", "inputs": ["plate"], "base": "xz", "turn": "y"})).unwrap();
        let p = picture(&s, None, None, &mut MeshCache::default());
        assert_eq!(p.inspect["environment"], json!([{"part": "copy", "name": "copy", "of": "plate", "visible": true}]));
        assert_eq!(p.bodies, ["plate", "copy"]);
        s.execute("save_set", &json!({"name": "all"})).unwrap();
        s.execute("show", &json!({"part": "copy", "visible": false})).unwrap();
        let p = picture(&s, None, None, &mut MeshCache::default());
        assert_eq!(p.bodies, ["plate"]);
        assert!(p.scene.copies.is_empty());
        s.execute("save_set", &json!({"name": "alone"})).unwrap();
        s.execute("apply_set", &json!({"name": "all"})).unwrap();
        assert_eq!(picture(&s, None, None, &mut MeshCache::default()).bodies, ["plate", "copy"]);
        s.execute("apply_set", &json!({"name": "alone"})).unwrap();
        let p = picture(&s, None, None, &mut MeshCache::default());
        assert_eq!((p.bodies.len(), p.inspect["set"].as_str()), (1, Some("alone")));
    }

    /// A turned copy is drawn in its own colour, a reflected part as any part (D247).
    #[test]
    fn a_turned_copy_has_its_own_colour() {
        let mut s = Session::default();
        let square = json!({"points": {"a": [10, 10], "b": [50, 10], "c": [50, 40], "d": [10, 40]},
            "lines": {"ab": {"from": "a", "to": "b"}, "bc": {"from": "b", "to": "c"}, "cd": {"from": "c", "to": "d"}, "da": {"from": "d", "to": "a"}}});
        s.execute("add", &json!({"name": "o", "op": "sketch", "sketch": square})).unwrap();
        s.execute("extrude", &json!({"name": "plate", "sketch": "o", "mode": "new", "z1": 5})).unwrap();
        s.execute("add", &json!({"name": "other", "op": "mirror", "inputs": ["plate"], "base": "yz"})).unwrap();
        s.execute("add", &json!({"name": "copy", "op": "mirror", "inputs": ["plate"], "base": "xz", "turn": "y"})).unwrap();
        let colours = |p: &Picture| -> std::collections::BTreeSet<[u8; 4]> {
            p.geometry.triangles.vertices.chunks(crate::scene::TRIANGLE_VERTEX as usize).map(|v| [v[24], v[25], v[26], v[27]]).collect()
        };
        let p = picture(&s, None, None, &mut MeshCache::default());
        assert_eq!(p.scene.copies.iter().map(|&k| p.bodies[k].as_str()).collect::<Vec<_>>(), ["copy"]);
        assert_eq!(colours(&p).len(), 2);
        s.execute("edit", &json!({"name": "copy", "turn": null})).unwrap();
        let p = picture(&s, None, None, &mut MeshCache::default());
        assert!(p.scene.copies.is_empty());
        assert_eq!(colours(&p).len(), 1, "a reflected part is a part");
    }

    /// A sketch after a turned copy projects from the copy and from the part it copies (D247).
    #[test]
    fn a_sketch_projects_from_a_part_and_from_its_copy() {
        let mut s = Session::default();
        let square = json!({"points": {"a": [10, 10], "b": [50, 10], "c": [50, 40], "d": [10, 40]},
            "lines": {"ab": {"from": "a", "to": "b"}, "bc": {"from": "b", "to": "c"}, "cd": {"from": "c", "to": "d"}, "da": {"from": "d", "to": "a"}}});
        s.execute("add", &json!({"name": "o", "op": "sketch", "sketch": square})).unwrap();
        s.execute("extrude", &json!({"name": "plate", "sketch": "o", "mode": "new", "z1": 5})).unwrap();
        s.execute("add", &json!({"name": "copy", "op": "mirror", "inputs": ["plate"], "base": "xz", "turn": "y"})).unwrap();
        s.execute("add", &json!({"name": "s2", "op": "sketch", "sketch": {"points": {}}})).unwrap();
        let p = picture(&s, Some("s2"), None, &mut MeshCache::default());
        let (_, context) = p.editing.clone().unwrap();
        let names: Vec<&str> = context.sources.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"plate") && names.contains(&"copy"), "{names:?}");
        // Hidden, a copy offers nothing.
        s.execute("show", &json!({"part": "copy", "visible": false})).unwrap();
        let p = picture(&s, Some("s2"), None, &mut MeshCache::default());
        let (_, context) = p.editing.clone().unwrap();
        let names: Vec<&str> = context.sources.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"plate") && !names.contains(&"copy"), "{names:?}");
    }

    /// In the base, a part as the base has it is a body of the scene, not around it: a ray from
    /// above takes its top face, as S needs to put a sketch on it.
    #[test]
    fn the_bases_parts_are_picked() {
        let mut s = Session::default();
        let square = json!({"points": {"a": [0, 0], "b": [40, 0], "c": [40, 30], "d": [0, 30]},
            "lines": {"ab": {"from": "a", "to": "b"}, "bc": {"from": "b", "to": "c"}, "cd": {"from": "c", "to": "d"}, "da": {"from": "d", "to": "a"}}});
        s.execute("add", &json!({"name": "outline", "op": "sketch", "sketch": square})).unwrap();
        s.execute("extrude", &json!({"name": "plate", "sketch": "outline", "mode": "new", "z1": 10})).unwrap();
        let p = picture(&s, None, None, &mut MeshCache::default());
        assert_eq!(p.bodies, ["plate"]);
        let down = datum_math::Vec3::new(0.0, 0.0, -1.0);
        let hit = p.scene.pick(datum_math::Vec3::new(20.0, 15.0, 100.0), down).expect("the top face");
        assert_eq!((hit.distance, p.bodies[hit.body].as_str()), (90.0, "plate"));
        // A body grown by another feature is named by it, its part still by the first.
        s.execute("add", &json!({"name": "moved", "op": "transform", "inputs": ["plate"], "translate": [0, 0, 5]})).unwrap();
        let p = picture(&s, None, None, &mut MeshCache::default());
        assert_eq!((p.bodies.as_slice(), p.begun.as_slice()), (["moved".to_string()].as_slice(), ["plate".to_string()].as_slice()));
        // Hidden, it is neither drawn nor picked.
        s.execute("show", &json!({"part": "plate", "visible": false})).unwrap();
        assert!(picture(&s, None, None, &mut MeshCache::default()).scene.pick(datum_math::Vec3::new(20.0, 15.0, 100.0), down).is_none());
    }

    /// Through, offered in a cut, sends no depth and takes no symmetry.
    #[test]
    fn a_cut_goes_through() {
        let (mut h, inbox) = extruding(false);
        h.run();
        h.key_press(egui::Key::E);
        h.run();
        // A click chooses the mode it is on; Through comes with Cut.
        assert!(h.query_by_label("Through").is_none());
        h.get_by_label("Cut").click();
        h.run();
        h.get_by_label("Through").click();
        h.run();
        let sent: Vec<Request> = inbox.try_iter().collect();
        let through = json!({"name": "extrude1", "sketch": "extra", "mode": "cut", "through": true});
        assert!(matches!(sent.last(), Some(Request::Preview(Some(("extrude", p)))) if *p == through), "{sent:?}");
    }

    /// A preview whose feature fails is refused with its error; others failing do not matter.
    #[test]
    fn a_failing_feature_refuses_its_preview() {
        let reply = json!({"failed": [{"feature": "extrude2", "error": "old"}, {"feature": "extrude3", "error": "crosses"}], "mode": "cut"});
        assert_eq!(previewed(reply.clone(), &json!("extrude3")), Err("crosses".into()));
        assert_eq!(previewed(reply.clone(), &json!("extrude4")), Ok(reply));
    }

    /// One line selected in the open sketch: the plane command opens its form at once, nothing to
    /// pick (D232).
    #[test]
    fn the_plane_command_on_a_selected_line_asks_for_nothing_more() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        if let Some(m) = &mut v.docs[v.active].model {
            m.editing = Some(("outline".into(), Context { id: session.graph().nodes()[0].id, inputs: Vec::new(), sources: Vec::new() }));
        }
        v.docs[v.active].entering = Some("outline".into());
        v.sync_sketch(v.active);
        let name = v.docs[v.active].sketch.as_ref().unwrap().placed.as_ref().unwrap().lines.keys().next().unwrap().clone();
        v.docs[v.active].sketch.as_mut().unwrap().selected = vec![crate::sketch::Pick::Curve(name.clone())];
        let mut h = egui_kittest::Harness::builder().build_ui_state(
            |ui, v: &mut Viewer| {
                if v.docs[v.active].sketch.is_some() {
                    v.run(ui, Act::WorkPlane);
                }
            },
            v,
        );
        h.run();
        let v = h.into_state();
        assert_eq!(v.docs[v.active].picking, None);
        assert_eq!(v.docs[v.active].plane_draft, Some((json!({"inputs": ["outline"], "line": {"input": 0, "line": name}}), "0".to_string())));
    }

    /// Three points picked for a work plane (D204): the features they are of become its inputs,
    /// each once, in order; the origin is of none.
    #[test]
    fn a_plane_through_three_picked_points() {
        let at = datum_math::Vec3::ZERO;
        let spots = [(json!({"of": "box", "vertex": "ab"}), at), (json!({}), at), (json!({"of": "box", "vertex": "cd"}), at)];
        assert_eq!(through_points(&spots), json!({"inputs": ["box"], "points": [{"input": 0, "vertex": "ab"}, {}, {"input": 0, "vertex": "cd"}]}));
        let spots = [(json!({"of": "s", "point": "a"}), at), (json!({"of": "box", "vertex": "ab"}), at), (json!({"of": "s", "point": "b"}), at)];
        assert_eq!(
            through_points(&spots),
            json!({"inputs": ["s", "box"], "points": [{"input": 0, "point": "a"}, {"input": 1, "vertex": "ab"}, {"input": 0, "point": "b"}]})
        );
    }

    /// A sketch on a face of a flange is on the sheet beneath it: E makes a cut of sheet metal.
    #[test]
    fn a_sketch_on_a_flange_is_on_the_sheet() {
        let features = [
            json!({"name": "s", "op": "sheet", "inputs": ["path"]}),
            json!({"name": "f", "op": "flange", "inputs": ["s"]}),
            json!({"name": "k", "op": "sketch", "inputs": ["f"]}),
        ];
        assert!(on_sheet(&features, "k"));
    }

    /// A sketch on the blank is made from the Flat pane at the K-factor the blank is laid at, which
    /// no saved setting need hold: a relief's, here. At another K the relief's cut across the bend
    /// would not lie on the sketch's blank and the sketch would fail. Its outline and bend lines
    /// are projected; E on it cuts through the sheet.
    #[test]
    fn a_sketch_on_the_blank() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/sheet_tray.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        let flat = session.flat_of("relieved").unwrap();
        assert_eq!(flat.k_factor, 0.44);
        let m = v.docs[v.active].model.as_mut().unwrap();
        m.flats = vec![("sheet1".into(), Ok(flat))];
        v.sketch_on_blank("sheet1", true);
        let on_blank =
            json!({"name": "on_blank", "op": "sketch", "inputs": ["relieved"], "flat": "front", "k_factor": 0.44, "sketch": {"points": {}}});
        session.execute("add", &on_blank).unwrap();
        let failed = |s: &mut Session| {
            s.execute("inspect", &json!({})).unwrap()["features"].as_array().unwrap().iter().filter(|f| f.get("error").is_some()).count()
        };
        assert_eq!(failed(&mut session), 0);
        // At another K it can't: what the window once sent for a body with no saved setting.
        let wrong = json!({"name": "wrong", "op": "sketch", "inputs": ["relieved"], "flat": "front", "k_factor": 0.5, "sketch": {"points": {}}});
        session.execute("add", &wrong).unwrap();
        assert_eq!(failed(&mut session), 1);
        let sent: Vec<Request> = inbox.try_iter().collect();
        let want = json!({
            "name": "sketch1", "op": "sketch", "sketch": {"points": {}}, "inputs": ["sheet1"], "flat": "back", "k_factor": 0.44,
            "project": {"blank": {"blank": "outline"}, "bends": {"blank": "bends"}},
        });
        assert!(sent.iter().any(|r| matches!(r, Request::Command("add", p) if *p == want)), "{sent:?}");

        // Edited, it is no sketch of the 3D pane; E makes a cut of sheet metal.
        let m = v.docs[v.active].model.as_mut().unwrap();
        m.inspect["features"] = json!([
            {"name": "sheet1", "op": "sheet", "inputs": ["path"]},
            {"name": "sketch1", "op": "sketch", "inputs": ["sheet1"], "flat": "front"},
        ]);
        assert!(matches!(v.plain_kind(Some("sketch1")), Kind::SheetCut));
        let json = v.docs[v.active].model.as_ref().unwrap().inspect["features"][1].clone();
        let context = Context { id: datum_brep::TopoId(0), inputs: Vec::new(), sources: Vec::new() };
        v.docs[v.active].sketch = Some(SketchEdit::new("sketch1".into(), context, json, BTreeMap::new(), None));
        assert!(v.docs[v.active].sketch.as_ref().is_some_and(SketchEdit::on_blank));
        assert!(v.sketch_in_3d().is_none());
        v.docs[v.active].sketch.as_mut().unwrap().json["flat"] = Json::Null;
        assert!(v.sketch_in_3d().is_some());
    }

    #[test]
    fn e_on_the_blank_after_a_pattern_stays_a_sheet_operation() {
        let (mut v, _) = viewer("symmetric_plate.json");
        let m = v.docs[v.active].model.as_mut().unwrap();
        m.inspect["features"] = json!([
            {"name": "plate1", "op": "plate", "inputs": ["outline"]},
            {"name": "mirror1", "op": "mirror_cuts", "inputs": ["plate1"]},
            {"name": "pattern1", "op": "pattern_cuts", "inputs": ["mirror1"]},
            {"name": "mirror2", "op": "mirror_flange", "inputs": ["pattern1"]},
            {"name": "sketch1", "op": "sketch", "inputs": ["mirror2"], "flat": "front"},
        ]);
        let sketch = m.inspect["features"][4].clone();
        let context = Context { id: datum_brep::TopoId(0), inputs: Vec::new(), sources: Vec::new() };
        v.docs[v.active].sketch = Some(SketchEdit::new("sketch1".into(), context, sketch, BTreeMap::new(), None));
        v.extrude(egui::Pos2::ZERO);
        let form = v.docs[v.active].extrusion.as_mut().unwrap();
        assert!(matches!(form.kind, Kind::SheetCut));
        for mode in ["cut", "join"] {
            form.mode = Some(mode);
            let (_, p) = form.params("sketch1", true, None);
            assert_eq!(p["mode"], mode);
            assert!(p.get("z1").is_none(), "{p}");
        }
    }

    /// A profile off the blank adds metal by default, one within it cuts; a tab meets the edge.
    #[test]
    fn a_profile_off_the_blank_adds() {
        let outline = [Vec2::new(0.0, 0.0), Vec2::new(100.0, 0.0), Vec2::new(100.0, 60.0), Vec2::new(0.0, 60.0)];
        let pts = |v: &[[f64; 2]]| v.iter().map(|p| Vec2::new(p[0], p[1])).collect::<Vec<_>>();
        assert!(adds_to_blank(&outline, &pts(&[[110.0, 10.0], [130.0, 10.0], [130.0, 30.0], [110.0, 30.0]])));
        assert!(!adds_to_blank(&outline, &pts(&[[10.0, 10.0], [20.0, 10.0], [20.0, 20.0], [10.0, 20.0]])));
        assert!(adds_to_blank(&outline, &pts(&[[100.0, 10.0], [120.0, 10.0], [120.0, 30.0], [100.0, 30.0]])));
        assert!(!adds_to_blank(&outline, &[]));
    }

    /// The form of a cut on sheet metal sends the mode chosen: join to add, else cut.
    #[test]
    fn a_sheet_cut_sends_its_mode() {
        let x = |mode| Extrusion {
            sketch: None,
            name: "e".into(),
            profiles: Vec::new(),
            depth: "5".into(),
            symmetric: false,
            through: false,
            mode,
            kind: Kind::SheetCut,
            flip: false,
            side: datum_ops::Side::Left,
            at: egui::Pos2::ZERO,
            sent: None,
            selected: false,
            editing: false,
            picked: None,
            blank_only: false,
        };
        assert_eq!(x(Some("join")).params("s", true, None).1["mode"], "join");
        assert_eq!(x(Some("cut")).params("s", true, None).1["mode"], "cut");
        assert_eq!(x(None).params("s", true, None).1["mode"], "cut");
        let marked = Extrusion { blank_only: true, ..x(None) };
        assert_eq!(marked.params("s", true, None).1["blank_only"], true, "a cut on the blank only");
        assert!(
            Extrusion { blank_only: true, ..x(Some("join")) }.params("s", true, None).1.get("blank_only").is_none(),
            "an addition is in the part"
        );
    }

    /// A warning is said by its code in the window's language; one the window does not know, as
    /// the model says it.
    #[test]
    fn a_warning_is_said_in_the_language() {
        let near = json!({"code": "sheet.cut.near_bend", "profiles": 2, "distance": 3.0, "clearance": 6.0, "message": "m"});
        let ru = crate::i18n::I18n::of("ru");
        assert_eq!(warning_text(&ru, &near), "Вырезов ближе 2t + R = 6 мм к линии гиба: 2 (ближайший — 3.00 мм): отверстие исказится при гибке");
        let en = crate::i18n::I18n::of("en");
        assert!(warning_text(&en, &json!({"code": "sheet.cut.across_bend", "profiles": 1})).starts_with("1 cut(s) across a bend"));
        assert_eq!(warning_text(&ru, &json!({"code": "other", "message": "as said"})), "as said");
    }

    /// A click inside a contour, off its curves, takes the contour; inside a hole, the hole.
    #[test]
    fn a_click_inside_takes_the_contour() {
        let (h, _inbox) = extruding_in_sketch("symmetric_plate.json");
        let sk = h.state().docs[h.state().active].sketch.as_ref().unwrap();
        let picks = |x: f64, y: f64| {
            let (dx, dy) = sk.camera.offset([x, y], 400.0);
            let mut names: Vec<String> =
                sk.contour_picks(dx, dy, 400.0).into_iter().filter_map(|p| if let Pick::Curve(n) = p { Some(n) } else { None }).collect();
            names.sort();
            names
        };
        assert_eq!(picks(40.0, 10.0), ["bottom", "left", "right", "top"]);
        let hole = sk.placed.as_ref().unwrap().solved.points["h1"];
        assert_eq!(picks(hole.x, hole.y), ["left_hole"]);
        assert!(picks(500.0, 500.0).is_empty());
    }

    /// The rules offered: of the material, and of the part's kind.
    #[test]
    fn rules_filter_by_material_and_kind() {
        let rules = [
            json!({"name": "s1", "kind": "sheet", "material": "steel"}),
            json!({"name": "p1", "kind": "part", "material": "steel"}),
            json!({"name": "p2", "kind": "part", "material": "alu"}),
        ];
        assert_eq!(rules_of(&rules, Some("steel"), None), ["s1", "p1"]);
        assert_eq!(rules_of(&rules, Some("steel"), Some("part")), ["p1"]);
        assert_eq!(rules_of(&rules, Some("alu"), Some("sheet")), Vec::<&str>::new());
        assert!(rules_of(&rules, None, None).is_empty());
    }

    /// The toolbar's lists over a model with one part `plate` and the library's records.
    fn toolbar_lists() -> (egui_kittest::Harness<'static, Viewer>, std::sync::mpsc::Receiver<Request>) {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        v.docs[v.active].model.as_mut().unwrap().inspect["parts"] = json!([{"part": "plate", "rule": null}]);
        v.materials = vec![json!({"name": "steel"})];
        v.rules =
            vec![json!({"name": "body", "kind": "part", "material": "steel"}), json!({"name": "plate_s", "kind": "sheet", "material": "steel"})];
        let h = egui_kittest::Harness::builder().with_size([900.0, 200.0]).build_ui_state(|ui, v: &mut Viewer| v.toolbar(ui), v);
        (h, inbox)
    }

    /// With no part active the rule chosen is for the next new body of E: a part's rule only, in
    /// a new body only.
    #[test]
    fn the_rule_of_the_next_part_goes_with_e() {
        let (mut h, _inbox) = toolbar_lists();
        h.run();
        h.state_mut().docs[0].material = Some((None, "steel".into()));
        h.run();
        h.get_all_by_role(egui::accesskit::Role::ComboBox).nth(1).unwrap().click();
        h.run();
        h.get_by_label("body").click();
        h.run();
        assert_eq!(h.state().docs[h.state().active].next_rule.as_deref(), Some("body"));
        let x = |mode| Extrusion {
            sketch: None,
            name: "e".into(),
            profiles: Vec::new(),
            depth: "5".into(),
            symmetric: false,
            through: false,
            mode: Some(mode),
            kind: Kind::Extrusion,
            flip: false,
            side: datum_ops::Side::Left,
            at: egui::Pos2::ZERO,
            sent: None,
            selected: false,
            editing: false,
            picked: None,
            blank_only: false,
        };
        let rule = h.state().part_rule();
        assert_eq!(x("new").params("s", false, rule.as_deref()).1["rule"], "body");
        assert!(x("join").params("s", false, rule.as_deref()).1.get("rule").is_none());
        assert!(x("cut").params("s", false, rule.as_deref()).1.get("rule").is_none());
        h.state_mut().docs[0].next_rule = Some("plate_s".into());
        assert_eq!(h.state().part_rule(), None);
    }

    /// With a part active, the rule chosen is set on it.
    #[test]
    fn the_rule_of_the_active_part_is_set() {
        let (mut h, inbox) = toolbar_lists();
        h.state_mut().docs[0].part = Some("plate".into());
        h.state_mut().docs[0].material = Some((Some("plate".into()), "steel".into()));
        h.run();
        h.get_all_by_role(egui::accesskit::Role::ComboBox).nth(1).unwrap().click();
        h.run();
        h.get_by_label("body").click();
        h.run();
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(matches!(&sent[..], [Request::Command("set_part", p)] if *p == json!({"body": "plate", "rule": "body"})), "{sent:?}");
        assert_eq!(h.state().docs[h.state().active].next_rule, None);
    }

    /// The branch tool: available with two rolled shells; the first click takes the main pipe, a
    /// click on it again or on something else is nothing, the second makes one `branch` command.
    #[test]
    fn two_pipes_clicked_make_a_branch() {
        let (mut v, inbox) = viewer("rolled.json");
        assert!(!v.available(Act::Branch.action()));
        let m = v.docs[v.active].model.as_mut().unwrap();
        m.inspect["features"].as_array_mut().unwrap().push(json!({"name": "pipe", "op": "rolled"}));
        m.bodies = vec!["shell".into(), "pipe".into(), "cut".into()];
        m.begun = vec!["shell".into(), "pipe".into(), "cut".into()];
        assert!(v.available(Act::Branch.action()));
        v.pick(Purpose::Branch);
        v.branch_click(2);
        assert!(v.docs[v.active].branch_main.is_none());
        v.branch_click(0);
        v.branch_click(0);
        assert_eq!(v.docs[v.active].branch_main.as_deref(), Some("shell"));
        assert!(inbox.try_iter().all(|r| !matches!(r, Request::Command(..))));
        v.branch_click(1);
        let sent: Vec<Request> = inbox.try_iter().collect();
        let [Request::Command("branch", p)] = &sent[..] else { panic!("{sent:?}") };
        assert_eq!((&p["main"], &p["branch"]), (&json!("shell"), &json!("pipe")));
        assert!(v.docs[v.active].picking.is_none() && v.docs[v.active].branch_main.is_none());
    }

    /// A harness for the trim form over the rolled sheet `shell` (its body and part) and a work plane `cut`.
    fn trimming() -> (egui_kittest::Harness<'static, Viewer>, std::sync::mpsc::Receiver<Request>) {
        let (mut v, inbox) = viewer("rolled.json");
        let m = v.docs[v.active].model.as_mut().unwrap();
        m.inspect["features"].as_array_mut().unwrap().push(json!({"name": "cut", "op": "plane"}));
        m.bodies = vec!["shell".into()];
        m.begun = vec!["shell".into()];
        let h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(|ui, v: &mut Viewer| v.trim_window(ui.ctx()), v);
        (h, inbox)
    }

    /// The trim form previews the cut, flips the side, makes it on Enter once the preview is Ok.
    #[test]
    fn the_trim_form_previews_flips_and_makes_the_cut() {
        let (mut h, inbox) = trimming();
        assert!(h.state().available(Act::Trim.action()));
        h.state_mut().open_trim("cut".into());
        h.run();
        let want = json!({"name": "trim1", "op": "trim", "inputs": ["shell", "cut"]});
        let previews = |inbox: &std::sync::mpsc::Receiver<Request>| -> Vec<Json> {
            inbox.try_iter().filter_map(|r| if let Request::Preview(Some(("add", p))) = r { Some(p) } else { None }).collect()
        };
        assert_eq!(previews(&inbox).last(), Some(&want));
        h.get_by_label("Other side").click();
        h.run();
        let flipped = json!({"name": "trim1", "op": "trim", "inputs": ["shell", "cut"], "flip": true});
        assert_eq!(previews(&inbox).last(), Some(&flipped));
        // No Enter while the preview of these fields has not come.
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(h.state().docs[h.state().active].trim.is_some() && !inbox.try_iter().any(|r| matches!(r, Request::Command(..))));
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((flipped.clone(), Ok(json!({"body": "trim1"}))));
        h.key_press(egui::Key::Enter);
        h.run();
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(sent.iter().any(|r| matches!(r, Request::Command("add", p) if *p == flipped)), "{sent:?}");
        assert!(h.state().docs[h.state().active].trim.is_none());
    }

    /// A trim opened from the tree keeps its name and values; the other side is an edit of it.
    #[test]
    fn a_trim_is_changed_from_the_tree() {
        let (mut h, inbox) = trimming();
        let trim = json!({"name": "trim1", "op": "trim", "inputs": ["shell", "cut"]});
        h.state_mut().docs[0].model.as_mut().unwrap().inspect["features"].as_array_mut().unwrap().push(trim);
        h.state_mut().reedit("trim1");
        h.run();
        assert!(h.state().docs[h.state().active].trim.as_ref().is_some_and(|t| t.editing && t.body == "shell" && t.plane == "cut" && !t.flip));
        h.get_by_label("Other side").click();
        h.run();
        let want = json!({"name": "trim1", "flip": true});
        let previews: Vec<Request> = inbox.try_iter().collect();
        assert!(matches!(previews.last(), Some(Request::Preview(Some(("edit", p)))) if *p == want), "{previews:?}");
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((want.clone(), Ok(json!({}))));
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("edit", p) if p == want)));
    }

    /// The pencil of an extrusion opens its form with its values (D217): its depth formula, not
    /// symmetric, a body of its own; made symmetric, the form previews and sends an `edit`.
    #[test]
    fn an_extrusion_is_changed_from_the_tree() {
        let (v, inbox) = viewer("symmetric_plate.json");
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(|ui, v: &mut Viewer| v.extrusion_form(ui.ctx()), v);
        h.state_mut().reedit("plate");
        h.run();
        let x = h.state().docs[h.state().active].extrusion.as_ref().unwrap();
        assert!(x.editing && x.depth == "t" && !x.symmetric && x.sketch.as_deref() == Some("outline") && x.mode == Some("new"));
        h.state_mut().docs[0].extrusion.as_mut().unwrap().symmetric = true;
        h.run();
        let want = json!({"name": "plate", "mode": "new", "through": false, "symmetric": true, "z1": "t"});
        let previews: Vec<Request> = inbox.try_iter().collect();
        assert!(matches!(previews.last(), Some(Request::Preview(Some(("edit", p)))) if *p == want), "{previews:?}");
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((want.clone(), Ok(json!({}))));
        h.run();
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("edit", p) if p == want)));
    }

    /// A sheet's width and symmetry come back from its `z0` and `z1`, as the session made them.
    #[test]
    fn a_sheet_width_reads_back() {
        for (w, sym) in [(json!(30.0), true), (json!("w + 2"), true), (json!(12.0), false)] {
            let (z0, z1) = datum_model::sheet_extent(&w, sym).unwrap();
            assert_eq!(datum_model::sheet_width(&z0, &z1), (w.clone(), sym), "{z0} {z1}");
        }
    }

    /// Esc drops the trim form and its preview.
    #[test]
    fn esc_drops_the_trim_form() {
        let (mut h, inbox) = trimming();
        h.state_mut().open_trim("cut".into());
        h.run();
        inbox.try_iter().for_each(drop);
        h.key_press(egui::Key::Escape);
        h.run();
        assert!(h.state().docs[h.state().active].trim.is_none());
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(None))));
    }

    /// Two rolled sheets: the one clicked last is trimmed; none clicked, no body.
    #[test]
    fn the_trim_goes_to_the_sheet_clicked() {
        let (mut v, _inbox) = viewer("rolled.json");
        let m = v.docs[v.active].model.as_mut().unwrap();
        m.bodies = vec!["shell".into(), "cone".into()];
        m.begun = vec!["shell".into(), "cone".into()];
        assert_eq!(v.trim_body(), None);
        v.docs[v.active].part = Some("cone".into());
        assert_eq!(v.trim_body().as_deref(), Some("cone"));
    }

    /// A harness for R on `model`, whose first feature is the sketch and the rest dropped, so the
    /// sketch is the only one not used yet.
    fn revolving(model: &str, rule: Option<&str>) -> (egui_kittest::Harness<'static, Viewer>, std::sync::mpsc::Receiver<Request>) {
        let (mut v, inbox) = viewer(model);
        v.docs[v.active].model.as_mut().unwrap().inspect["features"].as_array_mut().unwrap().truncate(1);
        v.rules = vec![json!({"name": "Лист", "kind": "sheet", "material": "Сталь"})];
        v.docs[v.active].next_rule = rule.map(String::from);
        let h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.shortcuts(ui);
                v.revolve_window(ui.ctx());
            },
            v,
        );
        (h, inbox)
    }

    /// R on a sketch of a profile and a construction line turns the profile about that line.
    #[test]
    fn r_revolves_the_profile_about_the_construction_line() {
        let (mut h, inbox) = revolving("revolve.json", Some("Лист"));
        h.key_press(egui::Key::R);
        h.run();
        let f = h.state().docs[h.state().active].revolve.as_ref().expect("the form");
        assert_eq!((f.axis.as_str(), f.turned == Turned::Revolve), ("axis", true));
        h.get_by_label("Angle");
        let want = json!({"name": "revolve1", "op": "revolve", "inputs": ["profile"], "axis": "axis", "angle": 360.0});
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(matches!(sent.last(), Some(Request::Preview(Some(("add", p)))) if *p == want), "{sent:?}");
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((want.clone(), Ok(json!({"body": "revolve1"}))));
        h.key_press(egui::Key::Enter);
        h.run();
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Command("add", p) if p == want)));
        assert!(h.state().docs[h.state().active].revolve.is_none());
    }

    /// A single line beside the axis: R asks for rolled sheet metal, by the rule chosen.
    #[test]
    fn r_with_a_rule_and_one_line_rolls_sheet_metal() {
        let (mut h, inbox) = revolving("rolled.json", Some("Лист"));
        h.key_press(egui::Key::R);
        h.run();
        assert!(h.state().docs[h.state().active].revolve.as_ref().is_some_and(|f| f.turned == Turned::Rolled && f.axis == "axis"));
        h.get_by_label("Gap, mm");
        let want = json!({"name": "rolled1", "sketch": "shell_profile", "rule": "Лист", "axis": "axis", "side": "left", "gap": 2.0});
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(matches!(sent.last(), Some(Request::Preview(Some(("rolled", p)))) if *p == want), "{sent:?}");
        // Without a rule the form asks for one and previews nothing.
        let (mut h, inbox) = revolving("rolled.json", None);
        h.key_press(egui::Key::R);
        h.run();
        assert!(h.state().docs[h.state().active].revolve.as_ref().is_some_and(|f| f.turned == Turned::Rolled));
        h.get_by_label("First choose the material and the sheet rule on the toolbar: the thickness and K-factor come from the rule");
        assert!(!inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(_)))));
    }

    /// An axis drawn as a plain line beside the profile: the line with a loose end, not one of the
    /// contour's.
    #[test]
    fn r_takes_the_loose_line_for_the_axis() {
        let (mut h, _) = revolving("revolve.json", None);
        // Named last, so the first line in name order is one of the contour's.
        let lines = h.state_mut().docs[0].model.as_mut().unwrap().inspect["features"][0]["sketch"]["lines"].as_object_mut().unwrap();
        let mut axis = lines.remove("axis").unwrap();
        axis["construction"] = json!(false);
        lines.insert("z_axis".into(), axis);
        h.key_press(egui::Key::R);
        h.run();
        assert!(h.state().docs[h.state().active].revolve.as_ref().is_some_and(|f| f.axis == "z_axis" && f.turned == Turned::Revolve));
    }

    /// R with no sketch to take only says to open one.
    #[test]
    fn r_with_no_sketch_to_take_says_to_open_one() {
        let (mut h, _) = revolving("revolve.json", None);
        let used = json!({"name": "b", "op": "revolve", "inputs": ["profile"]});
        h.state_mut().docs[0].model.as_mut().unwrap().inspect["features"].as_array_mut().unwrap().push(used);
        h.key_press(egui::Key::R);
        h.run();
        assert!(h.state().docs[h.state().active].revolve.is_none() && h.state().docs[h.state().active].contour_hint.is_some());
    }

    /// A click in 3D on a body brings its blank forward (D164), as the window runs it: inside the
    /// dock, which is out of the viewer while the panes are drawn.
    #[test]
    fn a_click_on_a_body_shows_its_blank() {
        let (mut v, _inbox) = viewer("branch_tee.json");
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/branch_tee.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        let mut meshes = crate::scene::MeshCache::default();
        let pic = picture(&session, None, None, &mut meshes);
        {
            let m = v.docs[v.active].model.as_mut().unwrap();
            m.scene = pic.scene;
            m.bodies = pic.bodies;
            m.begun = pic.begun;
            m.inspect = pic.inspect;
            m.flats = session.flats();
        }
        v.dock = egui_dock::DockState::new(Vec::new());
        let b = v.docs[v.active].model.as_ref().unwrap().scene.bounds;
        v.docs[v.active].camera.fit(Some(crate::origin::held(b)), 1.5);
        // A point on the branch's side, on screen.
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(600.0, 400.0));
        let m = v.docs[v.active].model.as_ref().unwrap();
        let (anchor, radius) = sphere(&m.scene);
        let (vp, _) = v.docs[v.active].camera.matrices(anchor, 1.5, radius);
        let target = datum_math::Vec3::new(0.0, -19.0, 100.0);
        let at = on_screen(&vp, target - anchor, rect).unwrap();
        let mut h = egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                let offset = r.hover_pos().or(r.interact_pointer_pos()).map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.view_input(ui, rect, &r);
                v.pick_input(ui, rect, &r, offset);
            },
            v,
        );
        h.run();
        h.hover_at(at);
        h.run();
        h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
        h.step();
        h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
        h.step();
        h.run();
        assert_eq!(h.state().docs[h.state().active].flat.chosen.as_deref(), Some("branch_saddle"));
        assert_eq!(h.state().docs[h.state().active].part.as_deref(), Some("branch"));
    }

    /// A sketch on the blank, not used yet, is not drawn in 3D: it lies in the blank's
    /// coordinates (D222). A sketch on a plane is.
    #[test]
    fn a_sketch_on_the_blank_stays_out_of_3d() {
        let mut session = Session::default();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/sheet_panel.json");
        session.execute("open", &json!({"path": model.display().to_string()})).unwrap();
        let body = session.flats().into_iter().find(|(_, f)| f.is_ok()).map(|(n, _)| n).unwrap();
        let circle = json!({"points": {"h": [20, 20]}, "circles": {"c": {"center": "h", "diameter": 8}}});
        session
            .execute("add", &json!({"name": "on_blank", "op": "sketch", "inputs": [body], "flat": "front", "k_factor": 0.5, "sketch": circle}))
            .unwrap();
        let mut meshes = crate::scene::MeshCache::default();
        assert!(picture(&session, None, None, &mut meshes).scene.sketch_lines.is_empty());
        session.execute("add", &json!({"name": "on_plane", "op": "sketch", "sketch": circle})).unwrap();
        assert!(!picture(&session, None, None, &mut meshes).scene.sketch_lines.is_empty());
    }

    /// The requests that say what a form stands on, in order.
    fn usings(inbox: &std::sync::mpsc::Receiver<Request>) -> Vec<Option<String>> {
        inbox.try_iter().filter_map(|r| if let Request::Using(u) = r { Some(u) } else { None }).collect()
    }

    /// A form opened from the tree asks once, however many frames it stays, what it stands on;
    /// closed, it says it needs nothing.
    #[test]
    fn a_form_from_the_tree_asks_what_it_stands_on_once() {
        let (v, inbox) = viewer("sheet_rims.json");
        let mut h = egui_kittest::Harness::builder().with_size([1280.0, 800.0]).build_ui_state(|ui, v: &mut Viewer| v.window(ui, None), v);
        h.run();
        assert!(usings(&inbox).is_empty());
        h.state_mut().reedit("tray");
        h.run();
        h.run();
        h.run();
        assert!(h.state().docs[h.state().active].flange.as_ref().is_some_and(|f| f.editing));
        assert_eq!(usings(&inbox), [Some("tray".to_string())]);
        h.run();
        assert!(usings(&inbox).is_empty());
        h.key_press(egui::Key::Escape);
        h.run();
        h.run();
        assert!(h.state().docs[h.state().active].flange.is_none());
        assert_eq!(usings(&inbox), [None]);
    }

    /// The view of the harness below: what a 600 by 400 window leaves of it.
    const USING_VIEW: [f32; 4] = [8.0, 8.0, 592.0, 392.0];

    /// A harness for a click in the view of a feature changed from the tree: the view alone, with
    /// no form over it to take the pointer.
    fn using_harness(v: Viewer) -> egui_kittest::Harness<'static, Viewer> {
        egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                let (rect, r) = ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
                assert_eq!(rect, egui::Rect::from_min_max(egui::pos2(USING_VIEW[0], USING_VIEW[1]), egui::pos2(USING_VIEW[2], USING_VIEW[3])));
                let offset = r.hover_pos().or(r.interact_pointer_pos()).map(|p| (f64::from(p.x - rect.center().x), f64::from(p.y - rect.center().y)));
                v.toggle_uses(ui, rect, &r, offset, f64::from(rect.width() / rect.height()));
            },
            v,
        )
    }

    /// A harness for the form of a feature changed from the tree, as the window shows it.
    fn form_harness(v: Viewer) -> egui_kittest::Harness<'static, Viewer> {
        egui_kittest::Harness::builder().with_size([600.0, 400.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                v.flange_window(ui.ctx());
                v.extrusion_form(ui.ctx());
            },
            v,
        )
    }

    /// Where world point `q` is in the view of `using_harness` with the camera the viewer holds.
    fn screen_of(v: &Viewer, q: datum_math::Vec3) -> egui::Pos2 {
        let rect = egui::Rect::from_min_max(egui::pos2(USING_VIEW[0], USING_VIEW[1]), egui::pos2(USING_VIEW[2], USING_VIEW[3]));
        let (anchor, radius) = sphere(&v.docs[v.active].model.as_ref().unwrap().scene);
        let (vp, _) = v.docs[v.active].camera.matrices(anchor, f64::from(rect.width() / rect.height()), radius);
        on_screen(&vp, q - anchor, rect).expect("in front of the eye")
    }

    /// A click on `at` with `modifiers` held, as the pointer makes it.
    fn click_with(h: &mut egui_kittest::Harness<'static, Viewer>, at: egui::Pos2, modifiers: egui::Modifiers) {
        h.event(egui::Event::ModifiersChanged(modifiers));
        h.hover_at(at);
        h.run();
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers });
            h.step();
        }
        h.event(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        h.run();
    }

    /// Two segments of the plane z = 0, far from each other on the screen:
    /// the world line, and the middle of it on the screen.
    fn two_lines(v: &Viewer) -> [([datum_math::Vec3; 2], egui::Pos2); 2] {
        let line = |x: f64| {
            let ends = [datum_math::Vec3::new(x, -1.0, 0.0), datum_math::Vec3::new(x, 1.0, 0.0)];
            let (a, b) = (screen_of(v, ends[0]), screen_of(v, ends[1]));
            (ends, a + (b - a) * 0.5)
        };
        [line(-3.0), line(3.0)]
    }

    /// A flange changed from the tree: Ctrl or Shift and a click takes an edge in and out, the
    /// last one stays, a click without them or far from an edge changes nothing; the `edit` sent
    /// holds the edges only once they were changed.
    #[test]
    fn a_click_with_ctrl_or_shift_changes_a_flanges_edges() {
        let (mut v, inbox) = viewer("sheet_rims.json");
        v.reedit("rim_back");
        let [(a, at_a), (b, at_b)] = two_lines(&v);
        let (id_a, id_b) = (datum_brep::TopoId(1), datum_brep::TopoId(2));
        v.docs[v.active].model.as_mut().unwrap().uses = Some(crate::uses::Uses {
            inputs: vec!["rim_back".into()],
            edges: vec![(a, id_a), (b, id_b)],
            used_edges: vec![id_a],
            ..crate::uses::Uses::default()
        });
        let mut h = using_harness(v);
        h.run();
        assert!(h.state().docs[h.state().active].flange.as_ref().is_some_and(|f| f.editing && f.edges.is_none()));
        let edges = |h: &egui_kittest::Harness<'static, Viewer>| h.state().docs[h.state().active].flange.as_ref().unwrap().edges.clone();
        let (name_a, name_b) = (format!("{id_a:?}"), format!("{id_b:?}"));
        // Nothing held, a click far from every edge, a modifier with a click far away: no change.
        click_with(&mut h, at_b, egui::Modifiers::NONE);
        assert_eq!(edges(&h), None);
        click_with(&mut h, egui::pos2(300.0, 390.0), egui::Modifiers::CTRL);
        assert_eq!(edges(&h), None);
        assert_eq!(h.state().docs[h.state().active].toggling, None);
        // Ctrl adds, the edge under the cursor was lit before the click.
        h.event(egui::Event::ModifiersChanged(egui::Modifiers::CTRL));
        h.hover_at(at_b);
        h.run();
        assert_eq!(h.state().docs[h.state().active].toggling, Some(crate::uses::Toggle::Edge(id_b)));
        h.event(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        h.run();
        click_with(&mut h, at_b, egui::Modifiers::CTRL);
        assert_eq!(edges(&h), Some(vec![name_a.clone(), name_b.clone()]));
        // A second click takes it out, Shift as well as Ctrl; the last one stays.
        click_with(&mut h, at_b, egui::Modifiers::SHIFT);
        assert_eq!(edges(&h), Some(vec![name_a.clone()]));
        click_with(&mut h, at_a, egui::Modifiers::CTRL);
        assert_eq!(edges(&h), Some(vec![name_a.clone()]));
        click_with(&mut h, at_b, egui::Modifiers::SHIFT);
        assert_eq!(edges(&h), Some(vec![name_a.clone(), name_b.clone()]));
        // The edit holds them, once its preview came.
        let mut h = form_harness(h.into_state());
        h.run();
        let sent: Vec<Request> = inbox.try_iter().collect();
        let Some(Request::Preview(Some(("edit", want)))) = sent.iter().rev().find(|r| matches!(r, Request::Preview(Some(_)))) else {
            panic!("{sent:?}")
        };
        assert_eq!(want["edges"], json!([name_a, name_b]));
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((want.clone(), Ok(json!({}))));
        h.key_press(egui::Key::Enter);
        h.run();
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(sent.iter().any(|r| matches!(r, Request::Command("edit", p) if p == want)), "{sent:?}");
    }

    /// A flange form nothing was clicked on sends an `edit` without `edges`, and keeps its own.
    #[test]
    fn a_flange_form_never_toggled_sends_no_edges() {
        let (mut v, inbox) = viewer("sheet_rims.json");
        v.reedit("rim_back");
        v.docs[v.active].model.as_mut().unwrap().uses = Some(crate::uses::Uses::default());
        let mut h = form_harness(v);
        h.run();
        let sent: Vec<Request> = inbox.try_iter().collect();
        let Some(Request::Preview(Some(("edit", want)))) = sent.iter().rev().find(|r| matches!(r, Request::Preview(Some(_)))) else {
            panic!("{sent:?}")
        };
        assert!(want.get("edges").is_none(), "{want}");
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((want.clone(), Ok(json!({}))));
        h.key_press(egui::Key::Enter);
        h.run();
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(sent.iter().any(|r| matches!(r, Request::Command("edit", p) if p == want)), "{sent:?}");
    }

    /// An extrusion changed from the tree: a click with Ctrl on a profile takes it out, and the
    /// `edit` holds the profiles left; one never toggled sends no `profiles`.
    #[test]
    fn a_click_with_ctrl_changes_an_extrusions_profiles() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        v.reedit("plate");
        v.docs[v.active].extrusion.as_mut().unwrap().at = egui::pos2(10.0, 10.0);
        let [(a, _), (b, at_b)] = two_lines(&v);
        let profile = |name: &str, line| crate::uses::Profile { curves: vec![name.into()], lines: vec![line], used: true };
        v.docs[v.active].model.as_mut().unwrap().uses = Some(crate::uses::Uses {
            inputs: vec!["outline".into()],
            profiles: vec![profile("p", a), profile("q", b)],
            ..crate::uses::Uses::default()
        });
        let mut h = form_harness(v);
        h.run();
        let changes = |inbox: &std::sync::mpsc::Receiver<Request>| -> Json {
            let sent: Vec<Request> = inbox.try_iter().collect();
            match sent.iter().rev().find(|r| matches!(r, Request::Preview(Some(_)))) {
                Some(Request::Preview(Some(("edit", p)))) => p.clone(),
                _ => panic!("{sent:?}"),
            }
        };
        assert!(h.state().docs[h.state().active].extrusion.as_ref().is_some_and(|x| x.editing && x.picked.is_none()));
        let first = changes(&inbox);
        assert!(first.get("profiles").is_none(), "{first}");
        let mut h = using_harness(h.into_state());
        // A click without a modifier changes nothing.
        click_with(&mut h, at_b, egui::Modifiers::NONE);
        assert_eq!(h.state().docs[h.state().active].extrusion.as_ref().unwrap().picked, None);
        click_with(&mut h, at_b, egui::Modifiers::CTRL);
        assert_eq!(h.state().docs[h.state().active].extrusion.as_ref().unwrap().picked, Some(vec!["p".to_string()]));
        let mut h = form_harness(h.into_state());
        h.run();
        let want = changes(&inbox);
        assert_eq!(want["profiles"], json!(["p"]));
        h.state_mut().docs[0].model.as_mut().unwrap().preview = Some((want.clone(), Ok(json!({}))));
        h.run();
        h.key_press(egui::Key::Enter);
        h.run();
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(sent.iter().any(|r| matches!(r, Request::Command("edit", p) if *p == want)), "{sent:?}");
    }

    /// E in an open sketch on a face of sheet metal, with a contour and a chain in it: the form of a cut
    /// opens at once, nothing is asked and no profile is chosen, selected curves or not (D235).
    #[test]
    fn e_on_a_sheet_takes_every_contour_and_line() {
        for selected in [false, true] {
            let (mut h, inbox) = on_a_face_of("plate", false);
            if !selected {
                h.state_mut().docs[0].sketch.as_mut().unwrap().selected.clear();
            }
            h.key_press(egui::Key::E);
            h.run();
            assert!(h.state().docs[h.state().active].contour_hint.is_none(), "selected {selected}");
            let x = h.state().docs[h.state().active].extrusion.as_ref().unwrap_or_else(|| panic!("selected {selected}: no form"));
            assert!(x.profiles.is_empty() && matches!(x.kind, Kind::SheetCut), "selected {selected}: {:?}", x.profiles);
            let sent: Vec<Request> = inbox.try_iter().collect();
            assert!(
                sent.iter().any(|r| matches!(r, Request::Preview(Some(("extrude", p))) if p["mode"] == "cut" && p.get("profiles").is_none())),
                "selected {selected}: {sent:?}"
            );
        }
    }

    /// One open chain alone on a sheet's face is a cut along it, no new sheet from it.
    #[test]
    fn e_on_a_lone_chain_on_a_sheet_cuts_along_it() {
        let (mut h, inbox) = on_a_face_of("plate", false);
        let sk = h.state_mut().docs[0].sketch.as_mut().unwrap();
        sk.selected.clear();
        let p = sk.placed.as_mut().unwrap();
        p.lines.retain(|n, _| n == "l1" || n == "l2");
        p.arcs.clear();
        p.circles.clear();
        h.run();
        h.key_press(egui::Key::E);
        h.run();
        let x = h.state().docs[h.state().active].extrusion.as_ref().expect("a form");
        assert!(matches!(x.kind, Kind::SheetCut), "a cut, not a sheet");
        let sent: Vec<Request> = inbox.try_iter().collect();
        assert!(!sent.iter().any(|r| matches!(r, Request::Preview(Some(("sheet", _))))), "{sent:?}");
        assert!(sent.iter().any(|r| matches!(r, Request::Preview(Some(("extrude", _))))), "{sent:?}");
    }

    #[test]
    fn e_on_an_open_chain_on_a_stamped_blank_uses_the_existing_sheet() {
        let (mut h, inbox) = on_a_face_of("plate", false);
        let doc = &mut h.state_mut().docs[0];
        let features = doc.model.as_mut().unwrap().inspect["features"].as_array_mut().unwrap();
        let outline = features.iter_mut().find(|f| f["name"] == "outline").unwrap();
        outline["inputs"] = json!(["stamped"]);
        outline["face"] = Json::Null;
        outline["flat"] = json!("front");
        features.push(json!({"name": "stamped", "op": "component", "inputs": ["base", "placement"]}));
        let sketch = doc.sketch.as_mut().unwrap();
        sketch.selected.clear();
        let placed = sketch.placed.as_mut().unwrap();
        placed.lines.retain(|n, _| n == "l1" || n == "l2");
        placed.arcs.clear();
        placed.circles.clear();
        h.key_press(egui::Key::E);
        h.run();
        assert!(matches!(h.state().docs[0].extrusion.as_ref().unwrap().kind, Kind::SheetCut));
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Preview(Some(("extrude", p))) if p["mode"] == "cut")));
    }

    /// On a face of an ordinary body, as off any face, E in a sketch of two regions with nothing selected
    /// still asks which: only sheet metal takes them all.
    #[test]
    fn e_on_an_ordinary_face_with_two_regions_still_asks() {
        let (mut h, inbox) = on_a_face_of("extrude", false);
        let sk = h.state_mut().docs[0].sketch.as_mut().unwrap();
        sk.selected.clear();
        let p = sk.placed.as_mut().unwrap();
        p.solved.points.insert("far".into(), datum_math::Vec2::new(500.0, 500.0));
        p.circles.insert("far_circle".into(), serde_json::from_value(json!({"center": "far", "diameter": 5})).unwrap());
        h.run();
        h.key_press(egui::Key::E);
        h.run();
        assert!(h.state().docs[h.state().active].contour_hint.is_some() && h.state().docs[h.state().active].extrusion.is_none());
        assert!(!inbox.try_iter().any(|r| matches!(r, Request::Preview(_))));
    }

    fn reference_model(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models").join(name)
    }

    /// A tab with nothing made in it and nothing in flight.
    fn make_pristine(v: &mut Viewer) {
        v.docs[v.active].path = None;
        v.docs[v.active].busy = false;
        if let Some(m) = v.docs[v.active].model.as_mut() {
            m.inspect["features"] = json!([]);
            m.inspect["modified"] = json!(false);
        }
    }

    /// The rule of a second Open of the same path (D134): a new tab, the tab shown, reloaded, or
    /// a question; nothing to compare, the tab is shown as it is.
    #[test]
    fn a_second_open_follows_the_file_on_disk() {
        let before = (SystemTime::now(), 1);
        let after = (SystemTime::now(), 2);
        assert_eq!(reopen(false, None, None, true), Reopen::New);
        assert_eq!(reopen(true, Some(after), Some(after), true), Reopen::Focus);
        assert_eq!(reopen(true, Some(after), Some(before), false), Reopen::FocusAndReload);
        assert_eq!(reopen(true, Some(after), Some(before), true), Reopen::FocusAndAsk);
        assert_eq!(reopen(true, None, Some(before), true), Reopen::Focus);
        assert_eq!(reopen(true, Some(after), None, true), Reopen::Focus);
    }

    /// Opening the file a tab shows chooses that tab, and reloads it there when the file changed
    /// while the tab is clean.
    #[test]
    fn opening_the_same_file_shows_its_tab() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        let path = reference_model("symmetric_plate.json");
        v.docs[0].path = Some(path.clone());
        assert_eq!(v.tab_name(0), "symmetric_plate");
        let ctx = egui::Context::default();
        v.open_path(&ctx, path.clone());
        assert_eq!((v.docs.len(), v.active), (1, 0), "the tab that has it is shown");
        v.docs[0].file_state = Some((SystemTime::now(), 0));
        v.open_path(&ctx, path);
        assert_eq!((v.docs.len(), v.active), (1, 0));
        assert!(v.docs[0].busy, "reloaded in place");
    }

    /// Opening another file while the active tab has something in it opens a tab; an intact tab
    /// is used instead, by Open and by New.
    #[test]
    fn opening_another_file_opens_a_tab() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        let ctx = egui::Context::default();
        v.open_path(&ctx, reference_model("parametric.json"));
        assert_eq!((v.docs.len(), v.active), (2, 1));
        assert_eq!(v.docs[1].path.as_deref().and_then(Path::file_name).map(|n| n.to_string_lossy().to_string()).as_deref(), Some("parametric.json"));
        make_pristine(&mut v);
        v.open_path(&ctx, reference_model("symmetric_plate.json"));
        assert_eq!(v.docs.len(), 2, "the intact tab is used");
        make_pristine(&mut v);
        v.new_model(&ctx);
        assert_eq!(v.docs.len(), 2, "New keeps the intact tab");
    }

    /// The strip's keys: Ctrl+Tab and Ctrl+Shift+Tab go round the tabs.
    #[test]
    fn the_tabs_go_round() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        v.docs.push(document("parametric.json").0);
        v.active = 0;
        v.cycle_tab(1);
        assert_eq!(v.active, 1);
        v.cycle_tab(1);
        assert_eq!(v.active, 0, "round");
        v.cycle_tab(-1);
        assert_eq!(v.active, 1, "back round");
    }

    /// The settings window (D376): its action opens it, a second press closes it; it is the
    /// window's own, drawn beside the documents.
    #[test]
    fn the_settings_window_opens_and_closes() {
        let (v, _inbox) = viewer("parametric.json");
        let step = std::rc::Rc::new(std::cell::Cell::new(0u8));
        let reads = step.clone();
        let mut h = egui_kittest::Harness::builder().with_size([900.0, 700.0]).build_ui_state(
            move |ui, v: &mut Viewer| {
                if reads.replace(0) > 0 {
                    v.run(ui, Act::Settings);
                }
                v.settings_window(ui.ctx(), None);
            },
            v,
        );
        step.set(1);
        h.run();
        assert!(h.state().settings_editor.is_some(), "the action opens the window");
        assert_eq!(h.state().native_windows.openings(), 1);
        assert!(h.query_by_role(egui::accesskit::Role::TextInput).is_some(), "the table is drawn");
        step.set(1);
        h.run();
        assert!(h.state().settings_editor.is_none(), "the action again closes it");
    }

    /// The settings window edits at once (D376): a key typed in its cell applies and is written
    /// into the file, a bad one changes nothing and is said, and the zoom applies too.
    #[test]
    fn a_settings_edit_applies_and_is_written() {
        let (v, _inbox) = viewer("parametric.json");
        let dir = std::env::temp_dir().join(format!("datum-settings-window-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("folder").join("settings.json");
        let save = ACTIONS.iter().position(|a| a.act == Act::Save).unwrap() + 1;
        let edits = std::cell::RefCell::new(Vec::new());
        let mut h = egui_kittest::Harness::builder().with_size([1000.0, 700.0]).build_ui_state(
            |ui, v: &mut Viewer| {
                let table = crate::table::settings(ui.ctx(), &v.keys, &v.settings_state(Some(&path)), v.settings_tab, &v.i18n);
                let ed = v.settings_editor.get_or_insert_with(Default::default);
                let editable = |r, c| crate::table::editable_settings(v.settings_tab, r, c);
                edits.borrow_mut().extend(ed.show(ui, &table, &editable, v.table_zoom, &v.i18n, &Default::default()).edits);
            },
            v,
        );
        h.run();
        for _ in 0..save {
            h.key_press(egui::Key::ArrowDown);
            h.run();
        }
        h.key_press(egui::Key::ArrowRight);
        h.run();
        h.event(egui::Event::Text("Ctrl+Shift+Z".into()));
        h.run();
        h.key_press(egui::Key::Enter);
        h.run();
        let edits = edits.borrow().clone();
        assert_eq!(edits, [(save, 1, "Ctrl+Shift+Z".to_string())]);
        let ctx = h.ctx.clone();
        assert_eq!(h.state_mut().settings_apply(&ctx, Some(&path), crate::table::SettingsSection::Keys, &edits), None);
        let ctrl_shift_z = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT, egui::Key::Z);
        assert_eq!(h.state().keys.get(Act::Save), Some(&ctrl_shift_z));
        let read = crate::settings::load(Some(&path));
        assert_eq!(read.keys.get(Act::Save), Some(&ctrl_shift_z), "read back from the file");
        assert!(read.problems.is_empty(), "{:?}", read.problems);
        // A value the file cannot take changes nothing and is said.
        let error = h.state_mut().settings_apply(&ctx, Some(&path), crate::table::SettingsSection::Keys, &[(save, 1, "Hyper+Q".into())]);
        assert!(error.unwrap().contains("is not a key"));
        assert_eq!(h.state().keys.get(Act::Save), Some(&ctrl_shift_z), "nothing changed");
        // The zoom: one cell, so a comma is a point.
        let zoom = 3;
        assert_eq!(h.state_mut().settings_apply(&ctx, Some(&path), crate::table::SettingsSection::Interface, &[(zoom, 1, "2,5".into())]), None);
        assert_eq!(h.state().table_zoom, 2.5);
        let read = crate::settings::load(Some(&path));
        assert_eq!(read.table_zoom, 2.5, "written");
        assert_eq!(read.keys.get(Act::Save), Some(&ctrl_shift_z), "the keys section kept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The settings window has two tabs (D377): the action keys and the interface; the file buttons
    /// are the interface's, and the chosen tab outlives the window's reopening in the session.
    #[test]
    fn the_settings_window_has_its_two_tabs() {
        use crate::table::SettingsSection;
        let (mut v, _inbox) = viewer("parametric.json");
        let dir = std::env::temp_dir().join(format!("datum-settings-tabs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("settings.json");
        v.settings_editor = Some(Default::default());
        let mut h = egui_kittest::Harness::builder()
            .with_size([1100.0, 700.0])
            .build_ui_state(|ui, v: &mut Viewer| v.settings_window_at(ui.ctx(), None, Some(&path)), v);
        h.run();
        assert_eq!(h.state().settings_tab, SettingsSection::Keys);
        assert!(h.query_by_label("Create file").is_none(), "the file buttons are the interface's");
        h.get_by_label("Interface").click();
        h.run();
        assert_eq!(h.state().settings_tab, SettingsSection::Interface);
        assert!(h.query_by_label("Create file").is_some(), "the interface has them");
        h.get_by_label("Hotkeys").click();
        h.run();
        assert_eq!(h.state().settings_tab, SettingsSection::Keys);
        assert!(h.query_by_label("Create file").is_none());
        // The tab stays chosen when the window is opened again in the session.
        h.get_by_label("Interface").click();
        h.run();
        h.state_mut().settings_editor = None;
        h.run();
        h.state_mut().settings_editor = Some(Default::default());
        h.run();
        assert_eq!(h.state().settings_tab, SettingsSection::Interface, "the tab outlives the window");
        assert!(h.query_by_label("Create file").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A theme cell on the interface tab offers the file's words; a pick applies, is written and
    /// read back, like typed text (D377).
    #[test]
    fn a_settings_theme_is_chosen_from_its_values() {
        use crate::table::SettingsSection;
        let (mut v, _inbox) = viewer("parametric.json");
        let dir = std::env::temp_dir().join(format!("datum-settings-choices-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("settings.json");
        v.settings_editor = Some(Default::default());
        v.settings_tab = SettingsSection::Interface;
        let mut h = egui_kittest::Harness::builder()
            .with_size([1100.0, 700.0])
            .with_step_dt(1.0 / 60.0)
            .build_ui_state(|ui, v: &mut Viewer| v.settings_window_at(ui.ctx(), None, Some(&path)), v);
        h.run();
        let at = settings_cell(&h, &path, SettingsSection::Interface, 2);
        settings_double_click(&mut h, at);
        assert!(h.query_by_label("system").is_some() && h.query_by_label("dark").is_some(), "the words are offered");
        h.get_by_label("dark").click();
        h.run();
        assert_eq!(h.state().theme, egui::ThemePreference::Dark);
        assert!(h.state().theme_chosen, "as the menu would");
        let read = crate::settings::load(Some(&path));
        assert_eq!(read.theme, Some(egui::ThemePreference::Dark), "written and read back");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The settings window's button makes the file when there is none (D376): an empty object.
    #[test]
    fn the_settings_file_is_made_by_its_button() {
        let (mut v, _inbox) = viewer("parametric.json");
        let dir = std::env::temp_dir().join(format!("datum-settings-create-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("folder").join("settings.json");
        let ctx = egui::Context::default();
        assert_eq!(v.settings_commands(&ctx, Some(&path), crate::table::SettingsSection::Interface, &[], false, true), None);
        assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "{}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Where a cell of the settings table of `section` is on screen, as the window draws it (D377).
    fn settings_cell(h: &egui_kittest::Harness<'_, Viewer>, path: &Path, section: crate::table::SettingsSection, row: usize) -> egui::Pos2 {
        let v = h.state();
        let table = crate::table::settings(&h.ctx, &v.keys, &v.settings_state(Some(path)), section, &v.i18n);
        let lay = datum_table::layout(&table);
        let button = h.get_by_label("Fraction").rect();
        let origin = egui::pos2(button.min.x, button.max.y + h.ctx.style_of(h.ctx.theme()).spacing.item_spacing.y);
        let cell = lay.cell(row, 1).unwrap();
        origin + egui::vec2((cell.x + cell.w / 2.0) as f32, (cell.y + cell.h / 2.0) as f32) * crate::table::SCALE
    }

    /// A double click at `at`, as the window sees it.
    fn settings_double_click(h: &mut egui_kittest::Harness<'_, Viewer>, at: egui::Pos2) {
        h.hover_at(at);
        for pressed in [true, false, true, false] {
            h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
            h.step();
        }
        h.run();
    }

    /// A key cell captured by a double click takes the next combination, applies it and writes
    /// the keys section (D376).
    #[test]
    fn a_captured_key_applies_and_is_written() {
        let (mut v, _inbox) = viewer("parametric.json");
        let dir = std::env::temp_dir().join(format!("datum-settings-capture-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("settings.json");
        v.settings_editor = Some(Default::default());
        let mut h = egui_kittest::Harness::builder()
            .with_size([1100.0, 700.0])
            .with_step_dt(1.0 / 60.0)
            .build_ui_state(|ui, v: &mut Viewer| v.settings_window_at(ui.ctx(), None, Some(&path)), v);
        h.run();
        let save = ACTIONS.iter().position(|a| a.act == Act::Save).unwrap() + 1;
        let at = settings_cell(&h, &path, crate::table::SettingsSection::Keys, save);
        settings_double_click(&mut h, at);
        assert_eq!(h.state().settings_capture, Some(save), "the cell waits for a key");
        let z = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT, egui::Key::Z);
        h.event(egui::Event::Key {
            key: egui::Key::Z,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        });
        h.run();
        assert_eq!(h.state().settings_capture, None, "one capture, one combination");
        assert_eq!(h.state().keys.get(Act::Save), Some(&z));
        let read = crate::settings::load(Some(&path));
        assert_eq!(read.keys.get(Act::Save), Some(&z), "written, and the file reads back");
        assert!(read.problems.is_empty(), "{:?}", read.problems);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Esc cancels a capture and leaves the key as it was (D376).
    #[test]
    fn escape_cancels_a_settings_capture() {
        let (mut v, _inbox) = viewer("parametric.json");
        let dir = std::env::temp_dir().join(format!("datum-settings-escape-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("settings.json");
        v.settings_editor = Some(Default::default());
        let mut h = egui_kittest::Harness::builder()
            .with_size([1100.0, 700.0])
            .with_step_dt(1.0 / 60.0)
            .build_ui_state(|ui, v: &mut Viewer| v.settings_window_at(ui.ctx(), None, Some(&path)), v);
        h.run();
        let save = ACTIONS.iter().position(|a| a.act == Act::Save).unwrap() + 1;
        let at = settings_cell(&h, &path, crate::table::SettingsSection::Keys, save);
        settings_double_click(&mut h, at);
        assert!(h.state().settings_capture.is_some(), "the cell waits for a key");
        let before = h.state().keys.get(Act::Save).copied();
        h.event(egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        h.run();
        assert_eq!(h.state().settings_capture, None, "Esc cancels the capture");
        assert_eq!(h.state().keys.get(Act::Save), before.as_ref(), "the key stands");
        assert!(!path.exists(), "nothing was written");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A captured key another action had is taken from it (D132) and the window says whose it was
    /// (D376).
    #[test]
    fn a_captured_key_taken_is_said_whose_it_was() {
        let (mut v, _inbox) = viewer("parametric.json");
        let dir = std::env::temp_dir().join(format!("datum-settings-taken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("settings.json");
        v.settings_editor = Some(Default::default());
        let mut h = egui_kittest::Harness::builder()
            .with_size([1100.0, 700.0])
            .with_step_dt(1.0 / 60.0)
            .build_ui_state(|ui, v: &mut Viewer| v.settings_window_at(ui.ctx(), None, Some(&path)), v);
        h.run();
        let new = ACTIONS.iter().position(|a| a.act == Act::New).unwrap() + 1;
        let at = settings_cell(&h, &path, crate::table::SettingsSection::Keys, new);
        settings_double_click(&mut h, at);
        let ctrl_s = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::S);
        h.event(egui::Event::Key { key: egui::Key::S, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::COMMAND });
        h.run();
        assert_eq!(h.state().keys.get(Act::New), Some(&ctrl_s));
        assert_eq!(h.state().keys.get(Act::Save), None, "taken from the save");
        let said = h.state().settings_editor.as_ref().unwrap().error.clone().unwrap();
        assert!(said.contains("file.save") && said.contains("is taken from"), "{said}");
        let read = crate::settings::load(Some(&path));
        assert_eq!(read.keys.get(Act::New), Some(&ctrl_s), "written");
        assert_eq!(read.keys.get(Act::Save), None, "the file has the loss too");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Tables belong to their tabs (D134): both windows stay when another tab is shown, and an
    /// edit in the background tab's table goes to its own session.
    #[test]
    fn tables_belong_to_their_tabs() {
        use crate::table::Source;
        let (mut v, _inbox0) = viewer("parametric.json");
        let (doc1, _inbox1) = document("parametric.json");
        v.docs.push(doc1);
        v.docs[0].table = Some((Source::Parameters, Default::default()));
        v.docs[1].table = Some((Source::Parameters, Default::default()));
        v.active = 0;
        let mut h = egui_kittest::Harness::builder().with_size([500.0, 500.0]).build_ui_state(|ui, v: &mut Viewer| v.table_window(ui.ctx(), None), v);
        h.run();
        assert!(h.state().docs[0].table.is_some() && h.state().docs[1].table.is_some(), "both windows open");
        h.state_mut().activate(1);
        h.run();
        assert!(h.state().docs[0].table.is_some() && h.state().docs[1].table.is_some(), "showing another tab keeps both");
    }

    /// An edit in the table of a background tab is a command of that tab's session.
    #[test]
    fn a_background_table_edits_its_own_session() {
        use crate::table::Source;
        let (mut v, inbox0) = viewer("parametric.json");
        let (doc1, inbox1) = document("parametric.json");
        v.docs.push(doc1);
        v.docs[1].table = Some((Source::Parameters, Default::default()));
        v.active = 0;
        let mut h = egui_kittest::Harness::builder().with_size([500.0, 500.0]).build_ui_state(|ui, v: &mut Viewer| v.table_window(ui.ctx(), None), v);
        h.run();
        for key in [egui::Key::ArrowDown, egui::Key::ArrowRight] {
            h.key_press(key);
            h.run();
        }
        h.event(egui::Event::Text("9".into()));
        h.run();
        h.key_press(egui::Key::Enter);
        h.run();
        drop(h);
        let sent0: Vec<Request> = inbox0.try_iter().collect();
        let sent1: Vec<Request> = inbox1.try_iter().collect();
        assert!(
            sent1.iter().any(|r| matches!(r, Request::SetParameter(n, v) if n == "floor_count" && *v == json!(9.0))),
            "the background tab's own session: {sent1:?}"
        );
        assert!(!sent0.iter().any(|r| matches!(r, Request::SetParameter(..))), "not the other tab's: {sent0:?}");
    }

    /// Closing a tab takes its table window with it; the other tab's table stays.
    #[test]
    fn closing_a_tab_closes_its_table() {
        use crate::table::Source;
        let (mut v, _inbox) = viewer("parametric.json");
        let (doc1, _inbox1) = document("parametric.json");
        v.docs.push(doc1);
        v.docs[0].table = Some((Source::Parameters, Default::default()));
        v.docs[1].table = Some((Source::Parameters, Default::default()));
        v.active = 0;
        let mut h = egui_kittest::Harness::builder().with_size([500.0, 500.0]).build_ui_state(|ui, v: &mut Viewer| v.table_window(ui.ctx(), None), v);
        h.run();
        h.state_mut().native_windows.finish_frame();
        assert_eq!(h.state().native_windows.openings(), 2);
        h.state_mut().close_tab(1);
        h.run();
        h.state_mut().native_windows.finish_frame();
        assert_eq!(h.state().docs.len(), 1);
        assert!(h.state().docs[0].table.is_some(), "the other tab's table");
        assert_eq!(h.state().native_windows.openings(), 1, "the closed tab's window is gone");
    }

    /// A lesson plays on its tab: another tab ends it.
    #[test]
    fn another_tab_ends_the_lesson() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        v.docs.push(document("parametric.json").0);
        v.active = 0;
        v.playing = Some(Playing { lesson: 0, draft: None, step: 0, showing: None, lost: None });
        v.activate(0);
        assert!(v.playing.is_some(), "showing the same tab keeps it");
        v.activate(1);
        assert!(v.playing.is_none(), "another tab ends the lesson");
    }

    /// A model that wrote library records brings them again, on any tab; a preview's model does
    /// not (its `modified` is a trial's).
    #[test]
    fn a_background_answer_brings_the_library_records() {
        use crate::table::Source;
        let (mut v, _inbox) = viewer("parametric.json");
        v.docs.push(document("parametric.json").0);
        v.docs[1].table = Some((Source::Materials, Default::default()));
        let mut m = v.docs[1].model.take().unwrap();
        m.preview = Some((json!({"name": "x"}), Ok(json!({}))));
        m.error = Some("refused".into());
        v.took(1, m);
        assert!(v.docs[1].table.as_ref().unwrap().1.error.is_none(), "a preview is no record answer");
        let mut m = v.docs[1].model.take().unwrap();
        m.preview = None;
        m.records = true;
        m.error = Some("refused".into());
        v.took(1, m);
        assert_eq!(v.docs[1].table.as_ref().unwrap().1.error.as_deref(), Some("refused"), "the answer is the tab's");
    }

    /// The stamp is the state of the file the model itself opened or saved: a parameter edit's
    /// model leaves it alone, the save's model sets it; a second Open then has nothing to reload.
    #[test]
    fn a_model_records_its_files_state() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        let path = std::env::temp_dir().join(format!("datum-stamp-{}.json", std::process::id()));
        std::fs::write(&path, "{}").unwrap();
        v.docs[0].path = Some(path.clone());
        let m = v.docs[0].model.take().unwrap();
        v.took(0, m);
        assert_eq!(v.docs[0].file_state, None, "a rebuild that wrote no file stamps nothing");
        let mut m = v.docs[0].model.take().unwrap();
        m.wrote = Some(path.clone());
        v.took(0, m);
        let stamp = file_stamp(&path);
        assert_eq!(v.docs[0].file_state, stamp);
        // Reopening the same path with that stamp: the tab is shown, not reloaded or asked about.
        v.open_path(&egui::Context::default(), path.clone());
        assert_eq!((v.docs.len(), v.active), (1, 0), "the tab that has it");
        assert!(!v.docs[0].busy, "nothing in flight");
        assert_eq!(v.docs[0].file_state, stamp);
    }

    /// A trial's `modified` is not the engineer's change: the dot and the exit dialog wait for it.
    #[test]
    fn a_preview_is_not_a_change() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        let mut m = v.docs[0].model.take().unwrap();
        m.inspect["modified"] = json!(true);
        m.preview = Some((json!({"name": "x"}), Ok(json!({}))));
        v.docs[0].model = Some(m);
        assert!(!v.dirty(0) && !v.modified(), "a preview is no unsaved change");
    }

    /// A sketch of a tab shown again follows its model, which may have come while it was hidden.
    #[test]
    fn a_background_sketch_follows_its_model() {
        let (mut v, inbox) = viewer_in_sketch();
        v.docs.push(document("parametric.json").0);
        // The parameter edited from the tab's own table.
        v.send_to(0, Request::SetParameter("w".into(), json!(42.0)));
        assert!(inbox.try_iter().any(|r| matches!(r, Request::SetParameter(n, _) if n == "w")));
        let mut m = v.docs[0].model.take().unwrap();
        m.inspect["parameters"]["w"]["value"] = json!(42.0);
        v.activate(1);
        v.took(0, m);
        v.activate(0);
        let sk = v.docs[0].sketch.as_ref().expect("the sketch is back");
        assert_eq!(sk.params.get("w"), Some(&42.0), "the sketch took the new value");
    }

    /// A library table of a background tab sends its edits to that tab's session.
    #[test]
    fn a_background_library_table_edits_its_own_session() {
        use crate::table::Source;
        let (mut v, inbox0) = viewer("parametric.json");
        let (doc1, inbox1) = document("parametric.json");
        v.docs.push(doc1);
        v.docs[1].table = Some((Source::Materials, Default::default()));
        v.active = 0;
        let mut h = egui_kittest::Harness::builder().with_size([500.0, 500.0]).build_ui_state(|ui, v: &mut Viewer| v.table_window(ui.ctx(), None), v);
        h.run();
        h.key_press(egui::Key::ArrowDown);
        h.run();
        h.event(egui::Event::Text("9".into()));
        h.run();
        h.key_press(egui::Key::Enter);
        h.run();
        drop(h);
        let sent0: Vec<Request> = inbox0.try_iter().collect();
        let sent1: Vec<Request> = inbox1.try_iter().collect();
        assert!(sent1.iter().any(|r| matches!(r, Request::Command("put_library", _))), "the library in its own session: {sent1:?}");
        assert!(!sent0.iter().any(|r| matches!(r, Request::Command("put_library", _))), "not the other tab's: {sent0:?}");
    }

    /// The strip shows every tab and a click on one shows it.
    #[test]
    fn the_tab_strip_shows_and_chooses_tabs() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        v.docs.push(document("parametric.json").0);
        v.docs[0].path = Some(reference_model("symmetric_plate.json"));
        v.docs[1].path = Some(reference_model("parametric.json"));
        v.active = 0;
        let mut h = egui_kittest::Harness::builder().with_size([800.0, 600.0]).build_ui_state(|ui, v: &mut Viewer| v.window(ui, None), v);
        h.run();
        h.get_by_label("parametric").click();
        h.run();
        assert_eq!(h.state().active, 1);
    }

    /// A new tab starts in the view the active one has.
    #[test]
    fn a_new_tab_keeps_the_perspective() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        v.docs[0].camera.perspective = true;
        v.new_tab(&egui::Context::default());
        assert!(v.docs[1].camera.perspective, "the new tab looks the way the active one does");
    }

    /// A clean tab goes when closed; the last tab is emptied the way Close always did, and the
    /// vector is never empty.
    #[test]
    fn closing_a_clean_tab_leaves_one_and_the_last_is_emptied() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        v.docs.push(document("parametric.json").0);
        v.active = 0;
        v.close_tab(1);
        assert_eq!((v.docs.len(), v.active), (1, 0), "the neighbour, its index and the tab vector kept");
        v.close_tab(0);
        assert_eq!(v.docs.len(), 1);
        assert!(v.docs[0].path.is_none(), "unnamed");
        assert!(inbox.try_iter().any(|r| matches!(r, Request::Close)), "the model asked to close");
    }

    #[test]
    fn discarding_changes_allows_the_next_close_request() {
        let (mut v, _inbox) = viewer("symmetric_plate.json");
        v.docs.push(document("parametric.json").0);
        for doc in &mut v.docs {
            doc.model.as_mut().unwrap().inspect["modified"] = json!(true);
        }
        let mut h = egui_kittest::Harness::builder().with_size([800.0, 600.0]).build_ui_state(|ui, v: &mut Viewer| v.window(ui, None), v);
        let root = egui::ViewportId::ROOT;
        h.input_mut().viewports.get_mut(&root).unwrap().events.push(egui::ViewportEvent::Close);
        h.step();
        assert!(h.state().quitting_dialog);
        assert!(h.output().viewport_output[&root].commands.contains(&egui::ViewportCommand::CancelClose));

        h.input_mut().viewports.get_mut(&root).unwrap().events.clear();
        h.state_mut().quit(Quit::Discard);
        h.step();
        assert!(h.output().viewport_output[&root].commands.contains(&egui::ViewportCommand::Close));

        h.input_mut().viewports.get_mut(&root).unwrap().events.push(egui::ViewportEvent::Close);
        h.step();
        let commands = &h.output().viewport_output[&root].commands;
        assert!(!commands.contains(&egui::ViewportCommand::CancelClose));
        assert!(!commands.contains(&egui::ViewportCommand::Close));
    }

    /// The unsaved tabs dialog's choices: leave at once dropping the changes, stay, or save every
    /// changed tab and leave once it is written.
    #[test]
    fn leaving_with_changes_takes_one_choice() {
        let (mut v, inbox) = viewer("symmetric_plate.json");
        v.docs[0].model.as_mut().unwrap().inspect["modified"] = json!(true);
        v.quitting_dialog = true;
        v.quit(Quit::Discard);
        assert!(!v.quitting_dialog);
        assert_eq!(v.quitting, Some(false));
        v.quitting = None;
        v.quitting_dialog = true;
        v.quit(Quit::Cancel);
        assert!(!v.quitting_dialog);
        assert_eq!(v.quitting, None, "the window stays");
        v.quitting_dialog = true;
        v.docs[0].path = Some(std::env::temp_dir().join(format!("datum-tab-save-{}.json", std::process::id())));
        v.quit(Quit::SaveAll);
        assert!(!v.quitting_dialog);
        assert_eq!(v.quitting, Some(true));
        assert!(v.docs[0].file_state.is_none(), "nothing written back yet");
        assert!(sent(&inbox).iter().any(|(c, _)| *c == "save"));
    }
}
