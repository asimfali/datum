//! Lessons (D173, D230): files in the `lessons` folder beside the program, not code. A lesson
//! opens with no model and leads through steps: what to do, why, where it is on screen. A step is
//! done when the window and the model look as it says, however the engineer got there (a key, a
//! menu, a button), so nothing listens to how.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::actions::ACTIONS;

const FORMAT: &str = "datum-lesson/1";

/// What a lesson may point at besides an action: the menus and the window's own places.
const PLACES: [&str; 15] = [
    "menu.file",
    "menu.edit",
    "menu.view",
    "menu.sketch",
    "menu.help",
    "toolbar.material",
    "toolbar.material.sheet",
    "toolbar.rule",
    "toolbar.rule.sheet",
    "view",
    "sketch.done",
    "form.ok",
    "pattern.count",
    "pattern.select",
    "pattern.done",
];

/// What of the window a step's `done` may ask about; [`matches`] compares with these.
const WINDOW: [&str; 15] = [
    "model",
    "sketch",
    "tool",
    "picking",
    "form",
    "sheet_rule",
    "saved",
    "table",
    "project",
    "project_safe",
    "own_materials",
    "own_rules",
    "selected",
    "pattern_menu",
    "pattern_picked",
];

/// The keys a lesson may press by name, not being an action's.
const KEYS: [&str; 3] = ["enter", "escape", "select_all"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lesson {
    format: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub about: String,
    /// Optional starter model file (relative to the lesson file, e.g. `.models/flange.json`)
    /// opened as an unsaved copy when the lesson starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    /// What to do.
    pub what: String,
    /// Why: the designer's thought behind it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    /// For one who is stuck.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hint: String,
    /// Where it is: the first of these on screen is marked, so an action in a closed menu can
    /// name the menu next.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub at: Vec<String>,
    /// What the window does to show the step, or to do it for the engineer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub show: Vec<Move>,
    /// The choice is the engineer's and made in a system dialog (a folder, a file): the window
    /// shows where, and cannot do it for them.
    #[serde(default, skip_serializing_if = "is_false")]
    pub own: bool,
    /// What the window (`window`) and the model's `inspect` (`model`) must look like, by
    /// [`matches`]. Neither: a step to read, done by its button.
    #[serde(default, skip_serializing_if = "Done::is_empty")]
    pub done: Done,
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// One move of the window's hand (D230).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Move {
    /// The cursor goes to this place and stays.
    Point(String),
    /// The cursor goes to this place and clicks.
    Click(String),
    /// The key of this action, as it is now; or `enter`, `escape`, `select_all`.
    Key(String),
    /// Types this into the field that has the keyboard.
    Type(String),
    /// The cursor goes to this point of the sketch's view and clicks: from its middle, a share of
    /// its half width and half height, up positive. The zoom depends on the window: millimetres
    /// might be off screen, and an empty sketch has nothing to place by.
    Sketch([f32; 2]),
    /// The cursor goes to this point in sketch coordinates (millimetres) and clicks, independent of
    /// pan/zoom (the camera follows the point if it lies off screen).
    SketchMm([f64; 2]),
    /// The cursor goes to the sketch's first curve of this kind (`line`, `circle`) and clicks,
    /// wherever the engineer drew it.
    Curve(String),
    /// Writes a library element: what is typed in a table window, which the hand cannot reach.
    Put { level: String, element: Json },
}

impl Move {
    /// Whether the window can take this back: what it writes to a library stays.
    fn undoable(&self) -> bool {
        !matches!(self, Self::Put { .. })
    }
}

impl Step {
    /// Whether the window can show this step and take it back.
    pub fn can_show(&self) -> bool {
        !self.show.is_empty() && self.show.iter().all(Move::undoable)
    }

    /// Whether the window can do this step for the engineer.
    pub fn can_do(&self) -> bool {
        !self.show.is_empty() && !self.own
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Done {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<Json>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<Json>,
}

impl Done {
    /// Whether this step has no completion condition (a step to read, advanced by its button).
    pub fn is_empty(&self) -> bool {
        self.window.is_none() && self.model.is_none()
    }
}

impl Lesson {
    /// Creates a new lesson in the current `datum-lesson/1` format.
    pub fn new(title: impl Into<String>, about: impl Into<String>, steps: Vec<Step>) -> Self {
        Self { format: FORMAT.to_string(), title: title.into(), about: about.into(), model: None, steps }
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let lesson: Self = serde_json::from_str(text).map_err(|e| e.to_string())?;
        lesson.check()?;
        Ok(lesson)
    }

    /// Validates and serializes the lesson as pretty-printed `datum-lesson/1` JSON.
    pub fn to_json(&self) -> Result<String, String> {
        self.check()?;
        serde_json::to_string_pretty(self).map_err(|e| e.to_string())
    }

    /// What in the lesson the window would lead nowhere with, in its author's words: a lesson
    /// gone stale says so instead of leading into nothing.
    pub fn check(&self) -> Result<(), String> {
        if self.format != FORMAT {
            return Err(format!("format {:?}, this Datum reads {FORMAT:?}", self.format));
        }
        if self.steps.is_empty() {
            return Err("no steps".into());
        }
        if let Some(model) = &self.model {
            let p = Path::new(model);
            if model.trim().is_empty() || p.is_absolute() || p.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
                return Err(format!("invalid starter model path {model:?}"));
            }
        }
        for (k, step) in self.steps.iter().enumerate() {
            let n = k + 1;
            if let Some(name) = step.at.iter().find(|a| !known_place(a)) {
                return Err(format!("step {n}: no action or place {name:?}"));
            }
            for m in &step.show {
                match m {
                    Move::Point(name) | Move::Click(name) if !known_place(name) => return Err(format!("step {n}: no action or place {name:?}")),
                    Move::Key(name) if !KEYS.contains(&name.as_str()) && !ACTIONS.iter().any(|a| a.name == name) => {
                        return Err(format!("step {n}: no action or key {name:?}"));
                    }
                    Move::Curve(kind) if !matches!(kind.as_str(), "line" | "circle") => {
                        return Err(format!("step {n}: `curve` is a line or a circle, not {kind:?}"));
                    }
                    Move::Put { level, .. } if !matches!(level.as_str(), "material" | "rule") => {
                        return Err(format!("step {n}: `put` writes a material or a rule, not {level:?}"));
                    }
                    _ => {}
                }
            }
            if let Some(window) = &step.done.window {
                let keys = window.as_object().ok_or_else(|| format!("step {n}: `window` is not an object"))?;
                if let Some(key) = keys.keys().find(|key| !WINDOW.contains(&key.as_str())) {
                    return Err(format!("step {n}: the window has no {key:?}"));
                }
            }
        }
        Ok(())
    }
}

fn known_place(name: &str) -> bool {
    PLACES.contains(&name) || ACTIONS.iter().any(|a| a.name == name)
}

/// Whether `value` is as `pattern` says: an object's keys each match (others are free), each item
/// of an array matches some item, `{"at_least": n}` asks an array or object for n entries, anything
/// else is equal.
pub fn matches(pattern: &Json, value: &Json) -> bool {
    match pattern {
        Json::Object(p) => {
            if let Some(n) = p.get("at_least").and_then(Json::as_u64) {
                let len = value.as_array().map(Vec::len).or_else(|| value.as_object().map(serde_json::Map::len));
                return len.is_some_and(|len| len as u64 >= n);
            }
            p.iter().all(|(key, want)| value.get(key).is_some_and(|got| matches(want, got)))
        }
        Json::Array(p) => value.as_array().is_some_and(|items| p.iter().all(|want| items.iter().any(|got| matches(want, got)))),
        _ => pattern == value,
    }
}

/// Seconds the hand takes to reach a place, and to rest after a move so the eye can follow.
const TRAVEL: f32 = 0.7;
const REST: f32 = 0.5;
/// Seconds it waits for a place to appear before saying it is not there.
const PATIENCE: f32 = 5.0;

/// What a move comes to in the window now.
pub enum Aim {
    Spot(egui::Pos2),
    Keys(egui::Key, egui::Modifiers, String),
    Text(String),
    Put(String, Json),
}

enum Phase {
    Next,
    Travel { from: egui::Pos2, to: egui::Pos2, t: f32, press: bool },
    Release(egui::Event),
    Rest(f32),
}

/// What became of a tick of the hand.
pub enum Tick {
    Going,
    /// A library element to write, level and element.
    Put(String, Json),
    Finished,
    /// A place that did not appear.
    Lost(String),
}

/// The window's hand: plays a step's moves as input a person would give, one event a frame, so
/// the moves go the same way as the engineer's (D230).
pub struct Hand {
    moves: Vec<Move>,
    at: usize,
    phase: Phase,
    waited: f32,
    pub cursor: egui::Pos2,
    /// The key last pressed, for the eye, until the next move.
    pub pressed: Option<String>,
}

impl Hand {
    pub fn new(moves: Vec<Move>, cursor: egui::Pos2) -> Self {
        Self { moves, at: 0, phase: Phase::Next, waited: 0.0, cursor, pressed: None }
    }

    /// One frame of `dt` seconds. It waits while `busy`, as a person looks before going on; `aim`
    /// says what a move comes to now, none while its place is not on screen. Input goes to `out`.
    pub fn tick(&mut self, dt: f32, busy: bool, mut aim: impl FnMut(&Move) -> Option<Aim>, out: &mut Vec<egui::Event>) -> Tick {
        let click =
            |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        match std::mem::replace(&mut self.phase, Phase::Next) {
            Phase::Next => {
                if busy {
                    return Tick::Going;
                }
                let Some(m) = self.moves.get(self.at) else { return Tick::Finished };
                self.pressed = None;
                match aim(m) {
                    None => {
                        self.waited += dt;
                        if self.waited > PATIENCE {
                            return Tick::Lost(format!("{m:?}"));
                        }
                    }
                    Some(Aim::Spot(to)) => {
                        self.waited = 0.0;
                        self.phase = Phase::Travel { from: self.cursor, to, t: 0.0, press: !matches!(m, Move::Point(_)) };
                    }
                    Some(Aim::Keys(key, modifiers, label)) => {
                        self.waited = 0.0;
                        let event = |pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
                        out.push(event(true));
                        self.pressed = Some(label);
                        self.phase = Phase::Release(event(false));
                    }
                    Some(Aim::Text(text)) => {
                        self.waited = 0.0;
                        out.push(egui::Event::Text(text.clone()));
                        self.pressed = Some(text);
                        self.phase = Phase::Rest(REST);
                    }
                    Some(Aim::Put(level, element)) => {
                        self.waited = 0.0;
                        self.phase = Phase::Rest(REST);
                        return Tick::Put(level, element);
                    }
                }
            }
            Phase::Travel { from, to, t, press } => {
                let t = (t + dt / TRAVEL).min(1.0);
                // Eased, as a hand moves.
                self.cursor = from + (to - from) * (t * t * (3.0 - 2.0 * t));
                out.push(egui::Event::PointerMoved(self.cursor));
                self.phase = if t < 1.0 {
                    Phase::Travel { from, to, t, press }
                } else if press {
                    out.push(click(to, true));
                    Phase::Release(click(to, false))
                } else {
                    Phase::Rest(REST)
                };
            }
            Phase::Release(event) => {
                out.push(event);
                self.phase = Phase::Rest(REST);
            }
            Phase::Rest(left) => {
                if left > dt {
                    self.phase = Phase::Rest(left - dt);
                } else {
                    self.at += 1;
                }
            }
        }
        Tick::Going
    }
}

/// The folder of lessons: beside the program, as the starter library.
pub fn folder() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(|d| d.join("lessons"))
}

/// A lesson file read: its chapter path (`group`, joined by `/`), file path, and parsed lesson or error.
pub struct Read {
    pub group: Option<String>,
    pub path: PathBuf,
    pub lesson: Result<Lesson, String>,
}

/// Resolves the directory to read lessons from for language `lang`:
/// prefers `base/<lang>` if it exists and has lessons, then `base/en`, falling back to `base`.
pub fn read_dir_for(base: &Path, lang: &str) -> PathBuf {
    let lang_dir = base.join(lang);
    if !datum_model::library::json_files_in(&lang_dir).is_empty() {
        return lang_dir;
    }
    if lang != "en" {
        let en_dir = base.join("en");
        if !datum_model::library::json_files_in(&en_dir).is_empty() {
            return en_dir;
        }
    }
    base.to_path_buf()
}

/// Resolves the directory to save lessons into for language `lang`: `base/<lang>`.
pub fn save_dir_for(base: &Path, lang: &str) -> PathBuf {
    base.join(lang)
}

/// The lessons of `dir`, including nested chapters, in deterministic order (D259).
pub fn read(dir: &Path) -> Vec<Read> {
    datum_model::library::json_files_in(dir)
        .into_iter()
        .map(|(group, path)| {
            let lesson = std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| Lesson::parse(&t));
            Read { group, path, lesson }
        })
        .collect()
}

/// Resolves the path of a lesson file in `dir`, optionally under a nested chapter `group`
/// (`/`-separated). Rejects empty/dot/hidden chapter segments and invalid file names.
pub fn path_for(dir: &Path, group: Option<&str>, name: &str) -> Result<PathBuf, String> {
    let stem = name.trim();
    let stem = stem.strip_suffix(".json").unwrap_or(stem).trim();
    if stem.is_empty() || stem == "." || stem == ".." || stem.contains('/') || stem.contains('\\') {
        return Err(format!("`{name}` is not a lesson file name"));
    }
    let file = datum_model::library::file_name(stem);
    let folder = match group.map(str::trim).filter(|g| !g.is_empty()) {
        Some(g) => {
            if g.split('/').any(|s| s.starts_with('.')) {
                return Err(format!("`{g}` has a hidden chapter folder starting with `.`"));
            }
            dir.join(datum_model::library::group_path(g)?)
        }
        None => dir.to_path_buf(),
    };
    Ok(folder.join(file))
}

/// Validates, serializes, and saves `lesson` to `dir/<group>/<name>.json`, creating any missing
/// chapter subfolders.
pub fn save(dir: &Path, group: Option<&str>, name: &str, lesson: &Lesson) -> Result<PathBuf, String> {
    let path = path_for(dir, group, name)?;
    let json = lesson.to_json()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    std::fs::write(&path, format!("{json}\n")).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// The direct child groups under `prefix` (none: top-level groups), sorted deterministically:
/// `(display_name, full_path)`.
pub fn subgroups<'a>(groups: impl IntoIterator<Item = &'a str>, prefix: Option<&str>) -> Vec<(String, String)> {
    let mut paths: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for group in groups {
        let rest = match prefix {
            Some(p) => match group.strip_prefix(p).and_then(|r| r.strip_prefix('/')) {
                Some(r) => r,
                None => continue,
            },
            None => group,
        };
        let name = rest.split('/').next().unwrap_or_default();
        paths.insert(match prefix {
            Some(p) => format!("{p}/{name}"),
            None => name.to_string(),
        });
    }
    paths.into_iter().map(|p| (p.rsplit('/').next().unwrap_or_default().to_string(), p)).collect()
}

/// Converts a pointer position inside `rect` to [`Move::Sketch`] normalized coordinates:
/// relative to the center in shares of half width and half height, up positive, rounded to 0.001.
pub fn sketch_pos(rect: egui::Rect, pos: egui::Pos2) -> Option<[f32; 2]> {
    let half = rect.size() * 0.5;
    if half.x <= 0.0 || half.y <= 0.0 || !rect.contains(pos) {
        return None;
    }
    let d = pos - rect.center();
    let round = |v: f32| (v * 1000.0).round() / 1000.0;
    Some([round(d.x / half.x), round(-d.y / half.y)])
}

/// Picks the most specific spot containing `pos`: prefers any non-`"view"` spot (smallest area
/// first), falling back to `"view"`.
pub fn pick_spot(spots: &BTreeMap<&'static str, egui::Rect>, pos: egui::Pos2) -> Option<&'static str> {
    let mut best: Option<(&'static str, f32)> = None;
    let mut view = false;
    for (&name, rect) in spots {
        if !rect.contains(pos) {
            continue;
        }
        if name == "view" {
            view = true;
            continue;
        }
        let area = rect.width() * rect.height();
        if best.is_none_or(|(_, best_area)| area < best_area) {
            best = Some((name, area));
        }
    }
    best.map(|(name, _)| name).or(view.then_some("view"))
}

/// Checks whether `pos` is within `tol` pixels of the first non-construction `line` segment or
/// `circle` rim, returning `"line"` or `"circle"` for [`Move::Curve`].
pub fn hit_curve(pos: egui::Pos2, line: Option<(egui::Pos2, egui::Pos2)>, circle: Option<(egui::Pos2, f32)>, tol: f32) -> Option<&'static str> {
    let line_dist = line.map(|(a, b)| {
        let ab = b - a;
        let len_sq = ab.length_sq();
        let t = if len_sq > 0.0 { ((pos - a).dot(ab) / len_sq).clamp(0.0, 1.0) } else { 0.0 };
        (pos - (a + ab * t)).length()
    });
    let circle_dist = circle.map(|(c, r)| ((pos - c).length() - r).abs());
    match (line_dist.filter(|&d| d <= tol), circle_dist.filter(|&d| d <= tol)) {
        (Some(ld), Some(cd)) => Some(if ld <= cd { "line" } else { "circle" }),
        (Some(_), None) => Some("line"),
        (None, Some(_)) => Some("circle"),
        (None, None) => None,
    }
}

/// Maps a pressed key event to a [`Move::Key`] name: built-in `enter`/`escape`/`select_all`, or
/// an active action shortcut via `action_for` (plain keys are skipped while a text field has focus).
pub fn match_key(
    key: egui::Key,
    modifiers: egui::Modifiers,
    wants_text: bool,
    action_for: impl Fn(egui::Key, egui::Modifiers) -> Option<&'static str>,
) -> Option<String> {
    let cmd = modifiers.command || modifiers.ctrl;
    if !cmd && !modifiers.alt {
        if key == egui::Key::Enter {
            return Some("enter".into());
        }
        if key == egui::Key::Escape {
            return Some("escape".into());
        }
    }
    if cmd && !modifiers.alt && !modifiers.shift && key == egui::Key::A {
        return Some("select_all".into());
    }
    if wants_text && !cmd && !modifiers.alt {
        return None;
    }
    action_for(key, modifiers).map(str::to_string)
}

/// Whether `name` is always on screen (menu bar, toolbar, or viewport) and can act as an `at`
/// fallback when menus or popups are closed.
fn is_always_shown(name: &str) -> bool {
    name.starts_with("menu.") || matches!(name, "toolbar.material" | "toolbar.rule" | "view")
}

/// Parent menu or always-shown container for an action or popup place.
pub fn parent_menu(name: &str) -> Option<&'static str> {
    if name.starts_with("file.") {
        Some("menu.file")
    } else if name.starts_with("edit.") || name.starts_with("feature.") {
        Some("menu.edit")
    } else if name.starts_with("view.") || name.starts_with("tools.") {
        Some("menu.view")
    } else if name.starts_with("sketch.") || name.starts_with("model.") || name.starts_with("part.") || name.starts_with("sheet.") {
        Some("menu.sketch")
    } else if name == "toolbar.material.sheet" {
        Some("toolbar.material")
    } else if name == "toolbar.rule.sheet" {
        Some("toolbar.rule")
    } else if matches!(name, "form.ok" | "pattern.count" | "pattern.select" | "pattern.done") {
        Some("view")
    } else {
        None
    }
}

/// Suggests `Step::at` places from recorded `moves`, putting specific targets before always-shown
/// fallbacks (`menu.*`, `toolbar.*`, `view`).
pub fn suggest_at(moves: &[Move]) -> Vec<String> {
    let mut specific: Vec<String> = Vec::new();
    let mut fallback: Vec<String> = Vec::new();
    let push_unique = |list: &mut Vec<String>, item: &str| {
        if !list.iter().any(|s| s == item) {
            list.push(item.to_string());
        }
    };
    for m in moves {
        match m {
            Move::Click(name) | Move::Point(name) => {
                if is_always_shown(name) {
                    push_unique(&mut fallback, name);
                } else {
                    push_unique(&mut specific, name);
                    if let Some(parent) = parent_menu(name) {
                        push_unique(&mut fallback, parent);
                    }
                }
            }
            Move::Key(name) if ACTIONS.iter().any(|a| a.name == name) => {
                push_unique(&mut specific, name);
                if let Some(parent) = parent_menu(name) {
                    push_unique(&mut fallback, parent);
                }
            }
            Move::Sketch(_) | Move::SketchMm(_) | Move::Curve(_) => {
                push_unique(&mut fallback, "view");
            }
            Move::Key(_) | Move::Type(_) | Move::Put { .. } => {}
        }
    }
    for item in fallback {
        if !specific.iter().any(|s| s == &item) {
            specific.push(item);
        }
    }
    specific
}

/// Suggests a minimal [`Done`] condition from the diff between `before` and `after` window/model
/// snapshots. Prefers model feature or sketch changes when present, otherwise picks the most
/// meaningful changed key of `lesson_window()`.
pub fn suggest_done(before_win: &Json, after_win: &Json, before_model: Option<&Json>, after_model: Option<&Json>) -> Done {
    if let Some(model) = suggest_model_done(before_model, after_model) {
        return Done { window: None, model: Some(model) };
    }
    Done { window: suggest_window_done(before_win, after_win), model: None }
}

fn collection_len(v: Option<&Json>) -> usize {
    v.and_then(|v| v.as_array().map(Vec::len).or_else(|| v.as_object().map(serde_json::Map::len))).unwrap_or(0)
}

fn suggest_model_done(before: Option<&Json>, after: Option<&Json>) -> Option<Json> {
    let after_features = after?.get("features")?.as_array()?;
    let before_features = before.and_then(|m| m.get("features")).and_then(Json::as_array);

    fn count_ops(features: &[Json]) -> BTreeMap<&str, usize> {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for f in features {
            if let Some(op) = f.get("op").and_then(Json::as_str) {
                *counts.entry(op).or_default() += 1;
            }
        }
        counts
    }

    let before_ops = before_features.map(|f| count_ops(f)).unwrap_or_default();
    let after_ops = count_ops(after_features);
    // Prefer a newly added non-sketch feature (e.g. plate, extrude, flange).
    for f in after_features.iter().rev() {
        let Some(op) = f.get("op").and_then(Json::as_str) else { continue };
        if op == "sketch" {
            continue;
        }
        if after_ops.get(op).copied().unwrap_or(0) > before_ops.get(op).copied().unwrap_or(0) {
            return Some(json!({"features": [{"op": op}]}));
        }
    }

    // Otherwise check whether any sketch gained curves, patterns, dimensions, or constraints.
    const SKETCH_KEYS: [&str; 7] = ["patterns", "dimensions", "circles", "arcs", "lines", "constraints", "groups"];
    let before_sketches: BTreeMap<&str, &Json> = before_features
        .into_iter()
        .flatten()
        .filter(|f| f.get("op").and_then(Json::as_str) == Some("sketch"))
        .filter_map(|f| Some((f.get("name").and_then(Json::as_str)?, f.get("sketch")?)))
        .collect();

    for f in after_features.iter().rev() {
        if f.get("op").and_then(Json::as_str) != Some("sketch") {
            continue;
        }
        let Some(after_sk) = f.get("sketch") else { continue };
        let before_sk = f.get("name").and_then(Json::as_str).and_then(|n| before_sketches.get(n).copied());
        let mut diff = serde_json::Map::new();
        for key in SKETCH_KEYS {
            let b = collection_len(before_sk.and_then(|s| s.get(key)));
            let a = collection_len(after_sk.get(key));
            if a > b {
                diff.insert(key.to_string(), json!({"at_least": a}));
            }
        }
        if !diff.is_empty() {
            return Some(json!({"features": [{"op": "sketch", "sketch": Json::Object(diff)}]}));
        }
    }
    None
}

fn suggest_window_done(before: &Json, after: &Json) -> Option<Json> {
    let b_obj = before.as_object()?;
    let a_obj = after.as_object()?;

    // 1. New library rules/materials created by the user.
    let before_rules = b_obj.get("own_rules").and_then(Json::as_array).map_or(0, Vec::len);
    if let Some(after_rules) = a_obj.get("own_rules").and_then(Json::as_array)
        && after_rules.len() > before_rules
    {
        if after_rules[before_rules..].iter().any(|r| r.get("kind").and_then(Json::as_str) == Some("sheet")) {
            return Some(json!({"own_rules": [{"kind": "sheet"}]}));
        }
        return Some(json!({"own_rules": {"at_least": after_rules.len()}}));
    }
    let before_mats = b_obj.get("own_materials").and_then(Json::as_array).map_or(0, Vec::len);
    if let Some(after_mats) = a_obj.get("own_materials").and_then(Json::as_array)
        && after_mats.len() > before_mats
    {
        return Some(json!({"own_materials": {"at_least": after_mats.len()}}));
    }

    // 2. Positive boolean transitions, in order of specificity.
    for key in ["project_safe", "project", "saved", "model", "sheet_rule", "form", "pattern_picked", "pattern_menu", "sketch"] {
        if a_obj.get(key) == Some(&Json::Bool(true)) && b_obj.get(key) != Some(&Json::Bool(true)) {
            return Some(json!({key: true}));
        }
    }

    // 3. Active mode/table/tool changes to a non-null string.
    for key in ["table", "picking", "tool"] {
        if let Some(val) = a_obj.get(key)
            && val.is_string()
            && b_obj.get(key) != Some(val)
        {
            return Some(json!({key: val}));
        }
    }

    // 4. Sketch selection became non-empty / changed.
    if let Some(after_sel) = a_obj.get("selected").and_then(Json::as_array)
        && !after_sel.is_empty()
        && b_obj.get("selected") != a_obj.get("selected")
    {
        return Some(json!({"selected": {"at_least": after_sel.len()}}));
    }

    // 5. Fallback: any key of WINDOW that changed (e.g. closing a sketch, form, or table).
    for key in WINDOW {
        if let Some(val) = a_obj.get(key)
            && b_obj.get(key) != Some(val)
        {
            return Some(json!({key: val}));
        }
    }
    None
}

/// Result of finishing a step recording session.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordedStep {
    pub show: Vec<Move>,
    pub at: Vec<String>,
    pub done: Done,
}

/// Captures user actions during lesson step recording into [`Move`]s, coalescing consecutive typed
/// characters into a single [`Move::Type`].
#[derive(Clone, Debug, Default)]
pub struct Recorder {
    pub moves: Vec<Move>,
}

impl Recorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a move, coalescing consecutive [`Move::Type`] entries.
    pub fn push(&mut self, m: Move) {
        if let Move::Type(text) = m {
            if let Some(Move::Type(prev)) = self.moves.last_mut() {
                prev.push_str(&text);
            } else if !text.is_empty() {
                self.moves.push(Move::Type(text));
            }
        } else {
            self.moves.push(m);
        }
    }

    /// Records typed text (ignoring empty strings and control characters).
    pub fn record_text(&mut self, text: &str) {
        let clean: String = text.chars().filter(|c| !c.is_control()).collect();
        if !clean.is_empty() {
            self.push(Move::Type(clean));
        }
    }

    /// Records a library write (`material` or `rule`) as [`Move::Put`].
    pub fn record_put(&mut self, level: &str, element: Json) {
        if matches!(level, "material" | "rule") {
            self.push(Move::Put { level: level.to_string(), element });
        }
    }

    /// Finalizes the recording, proposing `at` from the recorded moves and `done` from the
    /// before/after state snapshots.
    pub fn finish(self, before_win: &Json, after_win: &Json, before_model: Option<&Json>, after_model: Option<&Json>) -> RecordedStep {
        let at = suggest_at(&self.moves);
        let done = suggest_done(before_win, after_win, before_model, after_model);
        RecordedStep { show: self.moves, at, done }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn lesson(step: &Json) -> String {
        json!({"format": FORMAT, "title": "t", "steps": [step]}).to_string()
    }

    fn refused(text: &str) -> String {
        Lesson::parse(text).expect_err("must be refused")
    }

    const OK_STEP: &str = r#"{"what": "w", "done": {"window": {"model": true}}}"#;

    #[test]
    fn matches_objects_by_subset() {
        let value = json!({"a": 1, "b": {"c": 2, "d": 3}});
        assert!(matches(&json!({"a": 1}), &value));
        assert!(matches(&json!({"b": {"d": 3}}), &value));
        assert!(matches(&json!({}), &value));
        assert!(!matches(&json!({"z": 1}), &value));
        assert!(!matches(&json!({"b": {"z": 1}}), &value));
        assert!(!matches(&json!({"a": 2}), &value));
    }

    #[test]
    fn matches_array_items_against_some_item() {
        let value = json!([{"op": "sketch"}, {"op": "plate", "n": 1}]);
        assert!(matches(&json!([{"op": "plate"}]), &value));
        assert!(matches(&json!([{"op": "plate"}, {"op": "sketch"}]), &value));
        assert!(!matches(&json!([{"op": "revolve"}]), &value));
        assert!(!matches(&json!([{"op": "plate"}, {"op": "revolve"}]), &value));
        assert!(!matches(&json!([{"op": "plate"}]), &json!({"op": "plate"})));
    }

    #[test]
    fn matches_at_least_on_collections() {
        let at_least = |n: u64| json!({"at_least": n});
        let array = json!([1, 2, 3]);
        assert!(matches(&at_least(3), &array));
        assert!(!matches(&at_least(4), &array));
        assert!(matches(&at_least(0), &json!([])));
        let object = json!({"a": 1, "b": 2});
        assert!(matches(&at_least(2), &object));
        assert!(!matches(&at_least(3), &object));
        assert!(!matches(&at_least(1), &json!(5)));
        assert!(!matches(&at_least(0), &json!("text")));
        assert!(!matches(&at_least(0), &Json::Null));
        assert!(matches(&json!({"lines": at_least(2)}), &json!({"lines": {"a": 1, "b": 2}})));
    }

    #[test]
    fn matches_scalars_by_equality() {
        assert!(matches(&json!(true), &json!(true)));
        assert!(!matches(&json!(true), &json!(false)));
        assert!(matches(&json!("sketch"), &json!("sketch")));
        assert!(!matches(&json!("sketch"), &json!("look")));
        assert!(matches(&json!(null), &Json::Null));
        assert!(!matches(&json!({"picking": "sketch"}), &json!({"picking": null})));
        assert!(!matches(&json!({"picking": "sketch"}), &json!({})));
    }

    #[test]
    fn a_good_lesson_parses() {
        assert!(Lesson::parse(&lesson(&serde_json::from_str(OK_STEP).unwrap())).is_ok());
    }

    #[test]
    fn parse_refuses_stale_lessons_naming_the_step() {
        let step = |s: &str| lesson(&serde_json::from_str(s).unwrap());
        let two = |bad: &str| format!(r#"{{"format": "{FORMAT}", "title": "t", "steps": [{OK_STEP}, {bad}]}}"#);
        let e = refused(&two(r#"{"what": "w", "at": ["no.such.thing"], "done": {"window": {"model": true}}}"#));
        assert!(e.contains("step 2") && e.contains("no.such.thing"), "{e}");
        // A step without `done` is one to read, advanced by a button.
        assert!(Lesson::parse(&two(r#"{"what": "w", "done": {}}"#)).is_ok());
        assert!(Lesson::parse(&two(r#"{"what": "w"}"#)).is_ok());
        let e = refused(&two(r#"{"what": "w", "done": {"window": {"bogus": true}}}"#));
        assert!(e.contains("step 2") && e.contains("bogus"), "{e}");
        let e = refused(&step(r#"{"what": "w", "done": {"window": {"bogus": true}}}"#));
        assert!(e.contains("step 1"), "{e}");
        let e = refused(&step(r#"{"what": "w", "done": {"window": true}}"#));
        assert!(e.contains("step 1"), "{e}");
        let e = refused(&two(r#"{"what": "w", "surprise": 1, "done": {"window": {"model": true}}}"#));
        assert!(e.contains("surprise"), "{e}");
        let e = refused(&format!(r#"{{"format": "datum-lesson/0", "title": "t", "steps": [{OK_STEP}]}}"#));
        assert!(e.contains("format"), "{e}");
        let e = refused(&format!(r#"{{"format": "{FORMAT}", "title": "t", "steps": []}}"#));
        assert!(e.contains("no steps"), "{e}");
    }

    fn repo_lessons() -> PathBuf {
        PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../lessons"))
    }

    #[test]
    fn every_lesson_of_the_repo_parses() {
        let all = read(&repo_lessons());
        assert!(!all.is_empty(), "the repo has no lessons");
        for item in &all {
            assert!(item.lesson.is_ok(), "{}: {:?}", item.path.display(), item.lesson.as_ref().err());
        }
    }

    #[test]
    fn read_sorts_by_name_and_reports_a_broken_file() {
        let dir = std::env::temp_dir().join(format!("datum-lessons-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let good = lesson(&serde_json::from_str(OK_STEP).unwrap());
        std::fs::write(dir.join("20-b.json"), &good).unwrap();
        std::fs::write(dir.join("10-a.json"), "{not json").unwrap();
        std::fs::write(dir.join("05-first.json"), &good).unwrap();
        std::fs::write(dir.join("notes.txt"), "ignored").unwrap();
        let all = read(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        let names: Vec<_> = all.iter().map(|r| r.path.file_name().unwrap().to_string_lossy().to_string()).collect();
        assert_eq!(names, ["05-first.json", "10-a.json", "20-b.json"]);
        assert!(all[0].lesson.is_ok() && all[1].lesson.is_err() && all[2].lesson.is_ok());
    }

    #[test]
    fn read_nested_chapters_and_skips_hidden() {
        let dir = std::env::temp_dir().join(format!("datum-lessons-nested-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("01-basics/sub")).unwrap();
        std::fs::create_dir_all(dir.join(".draft")).unwrap();
        let good = lesson(&serde_json::from_str(OK_STEP).unwrap());
        std::fs::write(dir.join("00-top.json"), &good).unwrap();
        std::fs::write(dir.join("01-basics/01-intro.json"), &good).unwrap();
        std::fs::write(dir.join("01-basics/sub/02-next.json"), &good).unwrap();
        std::fs::write(dir.join(".draft/x.json"), &good).unwrap();
        let all = read(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        let summary: Vec<(Option<String>, String)> =
            all.iter().map(|r| (r.group.clone(), r.path.file_name().unwrap().to_string_lossy().to_string())).collect();
        assert_eq!(
            summary,
            [
                (None, "00-top.json".to_string()),
                (Some("01-basics".to_string()), "01-intro.json".to_string()),
                (Some("01-basics/sub".to_string()), "02-next.json".to_string()),
            ]
        );
        assert!(all.iter().all(|r| r.lesson.is_ok()));
    }

    #[test]
    fn subgroups_returns_direct_children_sorted() {
        let groups = ["02-advanced", "01-basics/sub/deep", "01-basics/alpha", "01-basics", "01-basics/sub"];
        assert_eq!(
            subgroups(groups, None),
            [("01-basics".to_string(), "01-basics".to_string()), ("02-advanced".to_string(), "02-advanced".to_string()),]
        );
        assert_eq!(
            subgroups(groups, Some("01-basics")),
            [("alpha".to_string(), "01-basics/alpha".to_string()), ("sub".to_string(), "01-basics/sub".to_string()),]
        );
        assert_eq!(subgroups(groups, Some("01-basics/sub")), [("deep".to_string(), "01-basics/sub/deep".to_string())]);
        assert!(subgroups(groups, Some("02-advanced")).is_empty());
    }

    /// The fallback of the mark: a step that names places has some name of a place the window fills
    /// every frame (the menu bar, the view), so the mark is never lost with a menu closed.
    /// Checked by names; that the window fills them is `lesson_card`'s `spots`. Steps without `at`
    /// happen in a window of their own (a table) and have no mark.
    #[test]
    fn every_step_with_places_names_an_always_shown_one() {
        for item in read(&repo_lessons()) {
            let lesson = item.lesson.unwrap();
            for (k, step) in lesson.steps.iter().enumerate().filter(|(_, s)| !s.at.is_empty()) {
                let shown = step.at.iter().any(|a| a.starts_with("menu.") || a.starts_with("toolbar.") || a == "view");
                assert!(shown, "{} step {}: {:?} has no always-shown place", item.path.display(), k + 1, step.at);
            }
        }
    }

    fn moves(text: &str) -> Vec<Move> {
        let step: Step = serde_json::from_str(text).unwrap();
        step.show
    }

    fn step(text: &str) -> Step {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn parse_checks_the_moves_naming_the_step() {
        let two = |bad: &str| format!(r#"{{"format": "{FORMAT}", "title": "t", "steps": [{OK_STEP}, {bad}]}}"#);
        for (show, word) in [
            (r#"[{"click": "no.such.place"}]"#, "no.such.place"),
            (r#"[{"point": "nowhere"}]"#, "nowhere"),
            (r#"[{"key": "no_such_key"}]"#, "no_such_key"),
            (r#"[{"put": {"level": "sketch", "element": {}}}]"#, "sketch"),
        ] {
            let e = refused(&two(&format!(r#"{{"what": "w", "show": {show}}}"#)));
            assert!(e.contains("step 2") && e.contains(word), "{e}");
        }
        let ok = r#"[{"click": "menu.file"}, {"point": "view"}, {"key": "enter"}, {"key": "escape"}, {"key": "file.new"}, {"sketch": [0.5, -0.3]},
                {"put": {"level": "material", "element": {"name": "x"}}}, {"put": {"level": "rule", "element": {}}}]"#;
        let lesson = Lesson::parse(&two(&format!(r#"{{"what": "w", "show": {ok}}}"#))).unwrap();
        let shown = &lesson.steps[1].show;
        assert_eq!(shown.len(), 8);
        assert!(matches!(shown[5], Move::Sketch([x, y]) if x == 0.5 && y == -0.3));
        assert!(matches!(&shown[2], Move::Key(k) if k == "enter"));
    }

    #[test]
    fn can_show_and_can_do() {
        let none = step(r#"{"what": "w"}"#);
        assert!(!none.can_show() && !none.can_do());
        let clicks = step(r#"{"what": "w", "show": [{"click": "menu.file"}, {"key": "enter"}]}"#);
        assert!(clicks.can_show() && clicks.can_do());
        let own = step(r#"{"what": "w", "own": true, "show": [{"click": "menu.file"}]}"#);
        assert!(own.can_show() && !own.can_do());
        let put = step(r#"{"what": "w", "show": [{"click": "menu.file"}, {"put": {"level": "material", "element": {}}}]}"#);
        assert!(!put.can_show() && put.can_do());
    }

    #[test]
    fn a_put_step_of_the_repo_is_not_own() {
        for item in read(&repo_lessons()) {
            for (k, step) in item.lesson.unwrap().steps.iter().enumerate() {
                if step.show.iter().any(|m| matches!(m, Move::Put { .. })) {
                    assert!(!step.own, "{} step {}: a put step is done by the window", item.path.display(), k + 1);
                }
            }
        }
    }

    const DT: f32 = 1.0 / 60.0;

    fn pos(x: f32, y: f32) -> egui::Pos2 {
        egui::pos2(x, y)
    }

    /// Plays frames until the hand stops going; each frame's events and the final tick.
    fn play(hand: &mut Hand, aim: impl Fn(&Move) -> Option<Aim>) -> (Vec<Vec<egui::Event>>, Tick) {
        let mut frames = Vec::new();
        for _ in 0..10_000 {
            let mut out = Vec::new();
            let tick = hand.tick(DT, false, &aim, &mut out);
            frames.push(out);
            if !matches!(tick, Tick::Going) {
                return (frames, tick);
            }
        }
        panic!("the hand never stopped");
    }

    fn spot_at(target: egui::Pos2) -> impl Fn(&Move) -> Option<Aim> {
        move |_| Some(Aim::Spot(target))
    }

    fn presses(frames: &[Vec<egui::Event>]) -> Vec<(usize, egui::Pos2, bool)> {
        let mut found = Vec::new();
        for (k, frame) in frames.iter().enumerate() {
            for e in frame {
                if let egui::Event::PointerButton { pos, pressed, .. } = e {
                    found.push((k, *pos, *pressed));
                }
            }
        }
        found
    }

    #[test]
    fn a_click_moves_presses_at_the_target_releases_and_finishes() {
        let target = pos(321.5, 87.25);
        let mut hand = Hand::new(moves(r#"{"what": "w", "show": [{"click": "view"}]}"#), pos(10.0, 10.0));
        let (frames, tick) = play(&mut hand, spot_at(target));
        assert!(matches!(tick, Tick::Finished));
        let found = presses(&frames);
        assert_eq!(found.len(), 2, "one press and one release: {found:?}");
        let (pressed_at, pos_down, down) = found[0];
        assert!(down && pos_down == target);
        assert_eq!((found[1].0, found[1].1, found[1].2), (pressed_at + 1, target, false));
        // The press shares its frame with the last move, which is exactly the target.
        let last_move = frames[pressed_at].iter().rev().find_map(|e| if let egui::Event::PointerMoved(p) = e { Some(*p) } else { None });
        assert_eq!(last_move, Some(target));
        assert!(matches!(frames[pressed_at].last(), Some(egui::Event::PointerButton { .. })));
        // Moves only before the press, in one run of frames, none after.
        let moved: Vec<usize> = (0..frames.len()).filter(|&k| frames[k].iter().any(|e| matches!(e, egui::Event::PointerMoved(_)))).collect();
        assert_eq!(*moved.last().unwrap(), pressed_at);
        assert!(moved.windows(2).all(|w| w[1] == w[0] + 1));
        assert!(moved.len() > 10, "a hand takes its time");
        // The rest follows the release before it finishes.
        assert!(frames.len() > pressed_at + 2 + 10);
        assert_eq!(hand.cursor, target);
    }

    #[test]
    fn a_point_moves_and_does_not_click() {
        let target = pos(200.0, 40.0);
        let mut hand = Hand::new(moves(r#"{"what": "w", "show": [{"point": "view"}]}"#), pos(0.0, 0.0));
        let (frames, tick) = play(&mut hand, spot_at(target));
        assert!(matches!(tick, Tick::Finished));
        assert!(presses(&frames).is_empty());
        let last = frames.iter().flatten().filter_map(|e| if let egui::Event::PointerMoved(p) = e { Some(*p) } else { None }).next_back();
        assert_eq!(last, Some(target));
    }

    #[test]
    fn a_key_is_pressed_then_released_with_its_modifiers() {
        let mods = egui::Modifiers::COMMAND;
        let aim = move |_: &Move| Some(Aim::Keys(egui::Key::S, mods, "Ctrl+S".to_string()));
        let mut hand = Hand::new(moves(r#"{"what": "w", "show": [{"key": "file.save"}, {"point": "view"}]}"#), pos(0.0, 0.0));
        let mut frames = Vec::new();
        let mut pressed_seen = Vec::new();
        // Up to the second move: the label holds until it starts.
        for _ in 0..200 {
            let mut out = Vec::new();
            let tick = hand.tick(DT, false, |m| if matches!(m, Move::Key(_)) { aim(m) } else { None }, &mut out);
            assert!(matches!(tick, Tick::Going));
            pressed_seen.push(hand.pressed.clone());
            frames.push(out);
        }
        let keys: Vec<(usize, bool, egui::Modifiers, egui::Key)> = frames
            .iter()
            .enumerate()
            .flat_map(|(k, f)| {
                f.iter().filter_map(move |e| match e {
                    egui::Event::Key { key, pressed, modifiers, repeat: false, .. } => Some((k, *pressed, *modifiers, *key)),
                    _ => None,
                })
            })
            .collect();
        assert_eq!(keys.len(), 2, "{keys:?}");
        assert_eq!((keys[0].1, keys[0].2, keys[0].3), (true, mods, egui::Key::S));
        assert_eq!((keys[1].0, keys[1].1, keys[1].2, keys[1].3), (keys[0].0 + 1, false, mods, egui::Key::S));
        // The label is there from the press on, through the rest, and until the next move starts
        // (here the second move has no place yet: the label is cleared as it is looked at).
        assert_eq!(pressed_seen[keys[0].0].as_deref(), Some("Ctrl+S"));
        assert_eq!(pressed_seen[keys[1].0].as_deref(), Some("Ctrl+S"));
        assert!(pressed_seen[keys[1].0 + 1..keys[1].0 + 20].iter().all(|p| p.as_deref() == Some("Ctrl+S")));
        assert_eq!(pressed_seen.last().unwrap(), &None, "cleared when the next move starts");
    }

    #[test]
    fn busy_emits_nothing_and_does_not_count_as_waiting() {
        let target = pos(50.0, 50.0);
        let mut hand = Hand::new(moves(r#"{"what": "w", "show": [{"click": "view"}]}"#), pos(0.0, 0.0));
        for _ in 0..1000 {
            let mut out = Vec::new();
            assert!(matches!(hand.tick(DT, true, |_| None, &mut out), Tick::Going));
            assert!(out.is_empty());
        }
        // Not Lost after all that: a place that now exists is gone to and clicked.
        let (frames, tick) = play(&mut hand, spot_at(target));
        assert!(matches!(tick, Tick::Finished));
        assert_eq!(presses(&frames).len(), 2);
        // Busy with nothing to do does not finish either.
        let mut done = Hand::new(Vec::new(), pos(0.0, 0.0));
        let mut out = Vec::new();
        assert!(matches!(done.tick(DT, true, |_| None, &mut out), Tick::Going));
        assert!(matches!(done.tick(DT, false, |_| None, &mut out), Tick::Finished));
    }

    #[test]
    fn busy_in_the_middle_of_a_move_pauses_nothing_but_the_next_one() {
        let mut hand = Hand::new(moves(r#"{"what": "w", "show": [{"click": "view"}, {"click": "view"}]}"#), pos(0.0, 0.0));
        // Run until the rest after the first click, then be busy: nothing starts or finishes.
        let aim = spot_at(pos(5.0, 5.0));
        let mut out = Vec::new();
        for _ in 0..200 {
            hand.tick(DT, false, &aim, &mut out);
        }
        for _ in 0..1000 {
            let mut frame = Vec::new();
            let tick = hand.tick(DT, true, &aim, &mut frame);
            assert!(matches!(tick, Tick::Going));
            assert!(frame.is_empty());
        }
    }

    #[test]
    fn a_place_that_never_appears_is_lost_after_five_seconds() {
        let mut hand = Hand::new(moves(r#"{"what": "w", "show": [{"click": "view"}]}"#), pos(0.0, 0.0));
        let mut out = Vec::new();
        for k in 0..290 {
            assert!(matches!(hand.tick(DT, false, |_| None, &mut out), Tick::Going), "frame {k}");
        }
        let mut lost = false;
        for _ in 0..20 {
            if matches!(hand.tick(DT, false, |_| None, &mut out), Tick::Lost(_)) {
                lost = true;
                break;
            }
        }
        assert!(lost);
        assert!(out.is_empty());
    }

    #[test]
    fn a_place_that_appears_in_time_is_gone_to() {
        let target = pos(70.0, 30.0);
        let mut hand = Hand::new(moves(r#"{"what": "w", "show": [{"click": "view"}]}"#), pos(0.0, 0.0));
        let mut out = Vec::new();
        for _ in 0..250 {
            assert!(matches!(hand.tick(DT, false, |_| None, &mut out), Tick::Going));
        }
        let (frames, tick) = play(&mut hand, spot_at(target));
        assert!(matches!(tick, Tick::Finished));
        assert_eq!(presses(&frames)[0].1, target);
    }

    #[test]
    fn waiting_starts_over_with_each_move() {
        // 4 s of waiting for the first move, found, then 4 s for the second: not lost.
        let mut hand = Hand::new(moves(r#"{"what": "w", "show": [{"point": "view"}, {"click": "menu.file"}]}"#), pos(0.0, 0.0));
        let mut out = Vec::new();
        for _ in 0..240 {
            assert!(matches!(hand.tick(DT, false, |_| None, &mut out), Tick::Going));
        }
        let first = |m: &Move| matches!(m, Move::Point(_)).then(|| Aim::Spot(pos(1.0, 1.0)));
        let mut waited_second = 0;
        for _ in 0..400 {
            let tick = hand.tick(DT, false, first, &mut out);
            assert!(matches!(tick, Tick::Going | Tick::Lost(_)));
            if matches!(tick, Tick::Lost(_)) {
                break;
            }
            waited_second += 1;
        }
        // The second move waited the full patience from its own start, and then was lost.
        assert!(waited_second > 240, "{waited_second}");
    }

    #[test]
    fn a_put_comes_out_once_with_level_and_element() {
        let mut hand =
            Hand::new(moves(r#"{"what": "w", "show": [{"put": {"level": "material", "element": {"name": "x", "density": 1}}}]}"#), pos(0.0, 0.0));
        let aim = |m: &Move| match m {
            Move::Put { level, element } => Some(Aim::Put(level.clone(), element.clone())),
            _ => None,
        };
        let mut puts = Vec::new();
        let mut finished = false;
        for _ in 0..1000 {
            let mut out = Vec::new();
            match hand.tick(DT, false, aim, &mut out) {
                Tick::Put(level, element) => puts.push((level, element)),
                Tick::Finished => {
                    finished = true;
                    break;
                }
                Tick::Going => {}
                Tick::Lost(m) => panic!("lost {m}"),
            }
            assert!(out.is_empty());
        }
        assert!(finished);
        assert_eq!(puts, [("material".to_string(), json!({"name": "x", "density": 1}))]);
    }

    #[test]
    fn typed_text_comes_out_once_and_the_hand_goes_on() {
        let mut hand = Hand::new(moves(r#"{"what": "w", "show": [{"type": "5"}, {"key": "enter"}]}"#), pos(0.0, 0.0));
        let aim = |m: &Move| match m {
            Move::Type(t) => Some(Aim::Text(t.clone())),
            Move::Key(_) => Some(Aim::Keys(egui::Key::Enter, egui::Modifiers::NONE, "Enter".into())),
            _ => None,
        };
        let mut out = Vec::new();
        assert!(matches!(hand.tick(DT, false, aim, &mut out), Tick::Going));
        assert!(matches!(out.as_slice(), [egui::Event::Text(t)] if t == "5"), "{out:?}");
        assert_eq!(hand.pressed.as_deref(), Some("5"));
        // The rest, then the next move: the key.
        let mut frames = 0;
        loop {
            out.clear();
            frames += 1;
            assert!(matches!(hand.tick(DT, false, aim, &mut out), Tick::Going));
            assert!(!out.iter().any(|e| matches!(e, egui::Event::Text(_))), "typed twice");
            if out.iter().any(|e| matches!(e, egui::Event::Key { pressed: true, .. })) {
                break;
            }
            assert!(frames < 1000);
        }
        assert!(frames >= 20, "it rested first: {frames}");
        assert_eq!(hand.pressed.as_deref(), Some("Enter"));
    }

    #[test]
    fn select_all_and_typing_parse() {
        assert!(Lesson::parse(&lesson(&json!({"what": "w", "show": [{"key": "select_all"}]}))).is_ok());
        let l = Lesson::parse(&lesson(&json!({"what": "w", "show": [{"type": "5"}]}))).unwrap();
        assert!(matches!(l.steps[0].show.as_slice(), [Move::Type(t)] if t == "5"));
    }

    #[test]
    fn moves_play_in_order() {
        let mut hand = Hand::new(moves(r#"{"what": "w", "show": [{"click": "menu.file"}, {"click": "menu.edit"}]}"#), pos(0.0, 0.0));
        let aim = |m: &Move| match m {
            Move::Click(name) if name == "menu.file" => Some(Aim::Spot(pos(10.0, 20.0))),
            Move::Click(name) if name == "menu.edit" => Some(Aim::Spot(pos(90.0, 20.0))),
            _ => None,
        };
        let (frames, tick) = play(&mut hand, aim);
        assert!(matches!(tick, Tick::Finished));
        let found = presses(&frames);
        let positions: Vec<_> = found.iter().map(|(_, p, down)| (*p, *down)).collect();
        assert_eq!(positions, [(pos(10.0, 20.0), true), (pos(10.0, 20.0), false), (pos(90.0, 20.0), true), (pos(90.0, 20.0), false)]);
    }

    #[test]
    fn every_lesson_of_the_repo_round_trips() {
        let all = read(&repo_lessons());
        assert!(!all.is_empty(), "the repo has no lessons");
        for item in &all {
            let lesson = item.lesson.as_ref().unwrap_or_else(|e| panic!("{}: {e}", item.path.display()));
            let json = lesson.to_json().unwrap_or_else(|e| panic!("{}: {e}", item.path.display()));
            let reparsed = Lesson::parse(&json).unwrap_or_else(|e| panic!("{}: {e}", item.path.display()));
            assert_eq!(&reparsed, lesson, "{}", item.path.display());
        }
    }

    #[test]
    fn synthetic_lesson_round_trips_and_omits_default_fields() {
        let lesson = Lesson::new(
            "Synthetic",
            "",
            vec![
                Step { what: "Read this.".into(), ..Default::default() },
                Step {
                    what: "Do everything.".into(),
                    why: "To exercise every field.".into(),
                    hint: "Follow the hand.".into(),
                    at: vec!["file.new".into(), "menu.file".into()],
                    show: vec![
                        Move::Point("view".into()),
                        Move::Click("menu.file".into()),
                        Move::Key("file.new".into()),
                        Move::Key("enter".into()),
                        Move::Type("42".into()),
                        Move::Sketch([0.25, -0.5]),
                        Move::SketchMm([0.0, 15.5]),
                        Move::Curve("line".into()),
                        Move::Put { level: "material".into(), element: json!({"name": "Steel", "density": 7850.0}) },
                    ],
                    own: true,
                    done: Done { window: Some(json!({"model": true, "sketch": false})), model: Some(json!({"nodes": [{"op": "sketch"}]})) },
                },
                Step { what: "Only window done.".into(), done: Done { window: Some(json!({"saved": true})), model: None }, ..Default::default() },
            ],
        );

        let text = lesson.to_json().unwrap();
        let raw: Json = serde_json::from_str(&text).unwrap();
        assert!(raw.get("about").is_none(), "empty about must be omitted: {text}");
        let step0 = raw["steps"][0].as_object().unwrap();
        for key in ["why", "hint", "at", "show", "own", "done"] {
            assert!(!step0.contains_key(key), "default {key} must be omitted: {text}");
        }
        let step2_done = raw["steps"][2]["done"].as_object().unwrap();
        assert!(!step2_done.contains_key("model"), "empty model must be omitted: {text}");

        let reparsed = Lesson::parse(&text).unwrap();
        assert_eq!(reparsed, lesson);
    }

    #[test]
    fn to_json_refuses_invalid_lesson() {
        let empty = Lesson::new("Empty", "", vec![]);
        assert!(empty.to_json().is_err());

        let bad_place = Lesson::new("Bad", "", vec![Step { what: "w".into(), at: vec!["no.such.place".into()], ..Default::default() }]);
        let err = bad_place.to_json().unwrap_err();
        assert!(err.contains("step 1") && err.contains("no.such.place"), "{err}");
    }

    #[test]
    fn save_creates_nested_chapters_and_reads_back() {
        let dir = std::env::temp_dir().join(format!("datum-lessons-save-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let top = Lesson::new("Top", "Intro", vec![Step { what: "Read".into(), ..Default::default() }]);
        let nested = Lesson::new(
            "Nested",
            "",
            vec![Step {
                what: "New model".into(),
                at: vec!["file.new".into(), "menu.file".into()],
                done: Done { window: Some(json!({"model": true})), model: None },
                ..Default::default()
            }],
        );

        let top_path = save(&dir, None, "00-top", &top).unwrap();
        let nested_path = save(&dir, Some("01-basics/sub"), "02-part.json", &nested).unwrap();
        assert_eq!(top_path, dir.join("00-top.json"));
        assert_eq!(nested_path, dir.join("01-basics/sub/02-part.json"));

        // Invalid names, chapters, or lessons are rejected without writing.
        assert!(save(&dir, Some("../escape"), "x", &top).is_err());
        assert!(save(&dir, Some(".hidden"), "x", &top).is_err());
        assert!(save(&dir, Some("01-basics/.sub"), "x", &top).is_err());
        assert!(save(&dir, Some("a//b"), "x", &top).is_err());
        assert!(save(&dir, None, "", &top).is_err());
        assert!(save(&dir, None, "..", &top).is_err());
        assert!(save(&dir, None, "a/b", &top).is_err());
        assert!(save(&dir, Some("02-bad"), "empty", &Lesson::new("Empty", "", vec![])).is_err());
        assert!(!dir.join("02-bad").exists());

        let all = read(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].group, None);
        assert_eq!(all[0].lesson.as_ref().unwrap(), &top);
        assert_eq!(all[1].group.as_deref(), Some("01-basics/sub"));
        assert_eq!(all[1].lesson.as_ref().unwrap(), &nested);
    }

    #[test]
    fn sketch_pos_converts_and_round_trips_with_aim_formula() {
        let rect = egui::Rect::from_min_max(pos(100.0, 50.0), pos(500.0, 250.0));
        // Center -> [0, 0]
        assert_eq!(sketch_pos(rect, pos(300.0, 150.0)), Some([0.0, 0.0]));
        // Right and up (smaller screen y) -> positive x and positive y
        let xy = sketch_pos(rect, pos(400.0, 100.0)).unwrap();
        assert_eq!(xy, [0.5, 0.5]);
        // Left and down -> negative x and negative y
        let xy = sketch_pos(rect, pos(200.0, 200.0)).unwrap();
        assert_eq!(xy, [-0.5, -0.5]);
        // Outside rect -> None
        assert_eq!(sketch_pos(rect, pos(50.0, 150.0)), None);
        // Zero-sized rect -> None
        assert_eq!(sketch_pos(egui::Rect::from_min_size(pos(0.0, 0.0), egui::vec2(0.0, 10.0)), pos(0.0, 5.0)), None);
        // Round-trip back to pixel coordinates matches within 1 px
        let p = pos(373.4, 118.6);
        let [nx, ny] = sketch_pos(rect, p).unwrap();
        let half = rect.size() * 0.5;
        let back = rect.center() + egui::vec2(nx * half.x, -ny * half.y);
        assert!((back - p).length() < 0.5, "back={back:?}, p={p:?}");
    }

    #[test]
    fn pick_spot_prefers_specific_smallest_over_view() {
        let mut spots = BTreeMap::new();
        spots.insert("view", egui::Rect::from_min_max(pos(0.0, 0.0), pos(800.0, 600.0)));
        spots.insert("menu.file", egui::Rect::from_min_max(pos(0.0, 0.0), pos(60.0, 24.0)));
        spots.insert("sketch.done", egui::Rect::from_min_max(pos(10.0, 10.0), pos(90.0, 40.0)));
        spots.insert("form.ok", egui::Rect::from_min_max(pos(20.0, 15.0), pos(50.0, 35.0)));

        assert_eq!(pick_spot(&spots, pos(400.0, 300.0)), Some("view"));
        assert_eq!(pick_spot(&spots, pos(70.0, 20.0)), Some("sketch.done"));
        assert_eq!(pick_spot(&spots, pos(30.0, 20.0)), Some("form.ok"));
        assert_eq!(pick_spot(&spots, pos(900.0, 900.0)), None);
    }

    #[test]
    fn hit_curve_picks_closest_within_tolerance() {
        let line = Some((pos(0.0, 0.0), pos(100.0, 0.0)));
        let circle = Some((pos(50.0, 50.0), 30.0));
        assert_eq!(hit_curve(pos(50.0, 4.0), line, circle, 10.0), Some("line"));
        assert_eq!(hit_curve(pos(80.0, 50.0), line, circle, 10.0), Some("circle"));
        // Inside circle center is 30 px from rim -> miss
        assert_eq!(hit_curve(pos(50.0, 50.0), line, circle, 10.0), None);
    }

    #[test]
    fn match_key_handles_builtins_actions_and_text_focus() {
        let lookup = |k: egui::Key, m: egui::Modifiers| match (k, m.command) {
            (egui::Key::L, false) => Some("sketch.line"),
            (egui::Key::N, true) => Some("file.new"),
            _ => None,
        };
        assert_eq!(match_key(egui::Key::Enter, egui::Modifiers::NONE, true, lookup).as_deref(), Some("enter"));
        assert_eq!(match_key(egui::Key::Escape, egui::Modifiers::NONE, true, lookup).as_deref(), Some("escape"));
        assert_eq!(match_key(egui::Key::A, egui::Modifiers::COMMAND, true, lookup).as_deref(), Some("select_all"));
        assert_eq!(match_key(egui::Key::L, egui::Modifiers::NONE, false, lookup).as_deref(), Some("sketch.line"));
        // Plain letter while typing in a text field is ignored so Event::Text records it.
        assert_eq!(match_key(egui::Key::L, egui::Modifiers::NONE, true, lookup), None);
        // Command shortcuts still work even when a text field has focus.
        assert_eq!(match_key(egui::Key::N, egui::Modifiers::COMMAND, true, lookup).as_deref(), Some("file.new"));
    }

    #[test]
    fn recorder_coalesces_typed_text_and_records_puts() {
        let mut rec = Recorder::new();
        rec.push(Move::Key("select_all".into()));
        rec.record_text("5");
        rec.record_text("0");
        rec.record_text("\n\t");
        rec.record_text("0");
        rec.push(Move::Key("enter".into()));
        rec.record_text("1");
        rec.record_put("material", json!({"name": "Steel", "density": 7850}));
        rec.record_put("unknown", json!({}));

        assert_eq!(
            rec.moves,
            vec![
                Move::Key("select_all".into()),
                Move::Type("500".into()),
                Move::Key("enter".into()),
                Move::Type("1".into()),
                Move::Put { level: "material".into(), element: json!({"name": "Steel", "density": 7850}) },
            ]
        );
    }

    #[test]
    fn suggest_at_orders_specific_before_parent_menu() {
        assert_eq!(suggest_at(&[Move::Click("menu.file".into()), Move::Click("file.new".into())]), vec!["file.new", "menu.file"]);
        assert_eq!(suggest_at(&[Move::Key("sketch.new".into())]), vec!["sketch.new", "menu.sketch"]);
        assert_eq!(suggest_at(&[Move::Key("view.material_table".into())]), vec!["view.material_table", "menu.view"]);
        assert_eq!(suggest_at(&[Move::Key("edit.undo".into())]), vec!["edit.undo", "menu.edit"]);
        assert_eq!(
            suggest_at(&[Move::Click("toolbar.material".into()), Move::Click("toolbar.material.sheet".into())]),
            vec!["toolbar.material.sheet", "toolbar.material"]
        );
        assert_eq!(suggest_at(&[Move::Sketch([0.1, 0.2]), Move::Curve("line".into())]), vec!["view"]);
        assert!(suggest_at(&[Move::Put { level: "material".into(), element: json!({}) }]).is_empty());
    }

    #[test]
    fn suggest_done_covers_window_and_model_transitions() {
        let base_win = json!({
            "model": false,
            "sketch": false,
            "tool": null,
            "picking": null,
            "form": false,
            "sheet_rule": false,
            "table": null,
            "project": false,
            "project_safe": false,
            "own_materials": [],
            "own_rules": [],
            "selected": [],
            "pattern_menu": false,
            "pattern_picked": false,
            "saved": false,
        });

        // No change -> empty Done
        assert!(suggest_done(&base_win, &base_win, None, None).is_empty());

        // New project (safe)
        let mut w = base_win.clone();
        w["project"] = json!(true);
        w["project_safe"] = json!(true);
        assert_eq!(suggest_done(&base_win, &w, None, None), Done { window: Some(json!({"project_safe": true})), model: None });

        // New model
        let mut w = base_win.clone();
        w["model"] = json!(true);
        assert_eq!(suggest_done(&base_win, &w, None, None), Done { window: Some(json!({"model": true})), model: None });

        // Open materials table
        let mut w2 = w.clone();
        w2["table"] = json!("materials");
        assert_eq!(suggest_done(&w, &w2, None, None), Done { window: Some(json!({"table": "materials"})), model: None });

        // Add material
        let mut w3 = w2.clone();
        w3["own_materials"] = json!([{"name": "08ps", "density": 7850}]);
        assert_eq!(suggest_done(&w2, &w3, None, None), Done { window: Some(json!({"own_materials": {"at_least": 1}})), model: None });

        // Add sheet rule
        let mut w4 = w3.clone();
        w4["own_rules"] = json!([{"name": "2mm", "kind": "sheet"}]);
        assert_eq!(suggest_done(&w3, &w4, None, None), Done { window: Some(json!({"own_rules": [{"kind": "sheet"}]})), model: None });

        // Start picking sketch plane
        let mut w5 = w4.clone();
        w5["picking"] = json!("sketch");
        assert_eq!(suggest_done(&w4, &w5, None, None), Done { window: Some(json!({"picking": "sketch"})), model: None });

        // Enter empty sketch -> window.sketch = true (empty sketch does not emit model diff)
        let mut w6 = w5.clone();
        w6["picking"] = json!(null);
        w6["sketch"] = json!(true);
        let empty_sketch = json!({"features": [{"name": "sk1", "op": "sketch", "sketch": {"lines": {}, "circles": {}, "patterns": {}}}]});
        assert_eq!(
            suggest_done(&w5, &w6, Some(&json!({"features": []})), Some(&empty_sketch)),
            Done { window: Some(json!({"sketch": true})), model: None }
        );

        // Draw 4 lines in sketch -> model sketch lines at_least 4
        let rect_sketch = json!({"features": [{"name": "sk1", "op": "sketch", "sketch": {"lines": {"l1": {}, "l2": {}, "l3": {}, "l4": {}}, "circles": {}, "patterns": {}}}]});
        assert_eq!(
            suggest_done(&w6, &w6, Some(&empty_sketch), Some(&rect_sketch)),
            Done { window: None, model: Some(json!({"features": [{"op": "sketch", "sketch": {"lines": {"at_least": 4}}}]})) }
        );

        // Finish sketch into plate -> model features [{"op": "plate"}]
        let with_plate = json!({"features": [
            {"name": "sk1", "op": "sketch", "sketch": {"lines": {"l1": {}, "l2": {}, "l3": {}, "l4": {}}}},
            {"name": "p1", "op": "plate"}
        ]});
        let mut w7 = w6.clone();
        w7["sketch"] = json!(false);
        assert_eq!(
            suggest_done(&w6, &w7, Some(&rect_sketch), Some(&with_plate)),
            Done { window: None, model: Some(json!({"features": [{"op": "plate"}]})) }
        );

        // Save model
        let mut w8 = w7.clone();
        w8["saved"] = json!(true);
        assert_eq!(suggest_done(&w7, &w8, Some(&with_plate), Some(&with_plate)), Done { window: Some(json!({"saved": true})), model: None });
    }

    #[test]
    fn read_dir_for_prefers_lang_then_en_then_root() {
        let dir = std::env::temp_dir().join(format!("datum-lessons-lang-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let top = Lesson::new("Root", "", vec![Step { what: "Read".into(), ..Default::default() }]);
        save(&dir, None, "01-root", &top).unwrap();
        // Neither ru nor en exists -> falls back to root.
        assert_eq!(read_dir_for(&dir, "ru"), dir);
        assert_eq!(save_dir_for(&dir, "ru"), dir.join("ru"));

        // Add en -> unknown language falls back to en.
        save(&save_dir_for(&dir, "en"), None, "01-en", &top).unwrap();
        assert_eq!(read_dir_for(&dir, "de"), dir.join("en"));

        // Add ru -> ru picks ru directly.
        save(&save_dir_for(&dir, "ru"), None, "01-ru", &top).unwrap();
        assert_eq!(read_dir_for(&dir, "ru"), dir.join("ru"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
