//! The engineer's settings (D132): one `settings.json`, as in VS Code; they never change a model.
//! Beside the program if it is there (a portable copy takes its settings along), else in the
//! user's folder: `%APPDATA%\Datum` on Windows, `$XDG_CONFIG_HOME/datum` or `~/.config/datum`
//! elsewhere. Section `keys` holds only what differs from the defaults, so a new version brings
//! its new keys:
//!
//! ```json
//! {"keys": [
//!     {"key": "Ctrl+Shift+Z", "action": "edit.redo"},
//!     {"key": "Ctrl+Y", "action": null}
//! ]}
//! ```
//!
//! An action gets the key given instead of its own, and the key leaves an action it would run
//! with too; `null` takes the key from whoever has it. Section `language` (`system`, `en`, `ru`)
//! is the interface language; not given, the system's. Section `theme` (`system`, `light`, `dark`)
//! is the panels' colours; not given, the system's. Section `table` holds `zoom`, how large
//! the table editor draws (1 by default, 1.5 half as large again). What cannot be applied is
//! said, never dropped silently. Section `metadata_presets` (D277) is read by the presets'
//! command, not here: it only names sets of properties the metadata editor offers. Sections
//! `fillet_presets` and `chamfer_presets` (D283) are the sizes the fillet tool offers: radiuses,
//! and chamfers (one length, two lengths, or a length and an angle).

use std::collections::BTreeMap;
use std::path::PathBuf;

use datum_drawing::sheet::{LayerAssignments, format_hex_color, parse_hex_color};

use egui::{Key, KeyboardShortcut, Modifiers};
use serde_json::{Value as Json, json};

use crate::actions::{ACTIONS, Keys};

/// The settings file: beside the program if there, else in the user's folder (there or not).
pub fn path() -> Option<PathBuf> {
    datum_model::workspace::settings_path()
}

/// The themes the window has, by the word the settings file and the kept choice use.
pub const THEMES: [(&str, egui::ThemePreference); 3] =
    [("system", egui::ThemePreference::System), ("light", egui::ThemePreference::Light), ("dark", egui::ThemePreference::Dark)];

/// The theme `word` names.
pub fn theme(word: &str) -> Option<egui::ThemePreference> {
    THEMES.iter().find(|(w, _)| *w == word).map(|(_, pref)| *pref)
}

/// The word a theme is written with in the settings file: the reverse of [`theme`].
pub fn word(pref: egui::ThemePreference) -> &'static str {
    THEMES.iter().find(|(_, p)| *p == pref).map_or("system", |(w, _)| *w)
}

/// Why `text` is not a key, as the settings file says it.
pub(crate) fn key_problem(text: &str) -> String {
    format!("`{text}` is not a key; keys are written as the menu shows them, e.g. Ctrl+Shift+S, F2, Delete")
}

/// Why the language is not one the window has, as the settings file says it.
pub(crate) fn language_problem() -> String {
    format!("`language`: one of {} (the system's language stands)", crate::i18n::codes())
}

pub(crate) const THEME_PROBLEM: &str = "`theme`: system, light or dark (the system's stands)";
pub(crate) const ZOOM_PROBLEM: &str = "`table`: `zoom` from 0.5 to 4 (1 stands)";
pub(crate) const UI_FONT_SIZE_PROBLEM: &str = "`ui`: `font_size` from 10 to 28 (14 stands)";
pub const DEFAULT_VIEW_MM: f64 = 100.0;
pub(crate) const DEFAULT_VIEW_PROBLEM: &str = "`ui`: `default_view_mm` from 1 to 1000000 (100 stands)";

/// Why the `i`th fillet preset is not one, as the settings file says it.
pub(crate) fn fillet_problem(i: usize) -> String {
    format!("`fillet_presets`: positive numbers (the {i}th is not; it stands not)")
}

pub(crate) const FILLET_LIST_PROBLEM: &str = "`fillet_presets`: a list of numbers (the defaults stand)";

/// Why the `i`th chamfer preset is not one, as the settings file says it.
pub(crate) fn chamfer_problem(i: usize) -> String {
    format!("`chamfer_presets`: a number or a pair of two (the {i}th is not; it stands not)")
}

pub(crate) const CHAMFER_LIST_PROBLEM: &str = "`chamfer_presets`: a list of numbers or pairs (the defaults stand)";

const SCREEN_COLORS: &str = "drawing_screen_colors";

pub(crate) fn save_screen_colors(path: &std::path::Path, colors: &BTreeMap<String, [u8; 3]>) -> Result<(), String> {
    let entries = colors.iter().map(|(name, &rgb)| (name.clone(), Json::String(format_hex_color(rgb)))).collect();
    save(path, &[(SCREEN_COLORS.into(), Json::Object(entries))])
}

/// What the file says, and what could not be applied.
pub struct Settings {
    pub keys: Keys,
    /// The interface language's code, or `system`; none: the file says nothing.
    pub language: Option<String>,
    /// The panels' theme; none: the file says nothing.
    pub theme: Option<egui::ThemePreference>,
    /// The table editor's zoom.
    pub table_zoom: f32,
    /// Optional UI font file name in `fonts/` (`None` = first slanted font).
    pub ui_font: Option<String>,
    /// Interface text height (capital height in points/pixels).
    pub ui_font_size: f32,
    /// Default empty-document / sketch view span in millimetres.
    pub default_view_mm: f64,
    /// Personal drawing colors by element. Missing entries follow each sheet's standard.
    pub screen_colors: BTreeMap<String, [u8; 3]>,
    /// The fillet tool's presets (D283): the radiuses, sorted, without repeats; empty: none.
    pub fillet_presets: Vec<f64>,
    /// The chamfers' presets of the same tool (D283): the sizes, sorted, without repeats. A pair
    /// (D420) specifies two lengths or a length and an angle.
    pub chamfer_presets: Vec<crate::presets::ChamferPreset>,
    pub problems: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            keys: Keys::default(),
            language: None,
            theme: None,
            table_zoom: 1.0,
            ui_font: None,
            ui_font_size: crate::fonts::DEFAULT_UI_FONT_SIZE,
            default_view_mm: DEFAULT_VIEW_MM,
            screen_colors: BTreeMap::new(),
            fillet_presets: vec![2.0, 5.0],
            chamfer_presets: vec![(2.0, None), (4.0, None)],
            problems: Vec::new(),
        }
    }
}

/// The settings read from `path` (none there: the defaults).
pub fn load(path: Option<&std::path::Path>) -> Settings {
    let Some(text) = path.and_then(|p| std::fs::read_to_string(p).ok()) else { return Settings::default() };
    parse(&text)
}

pub(crate) fn parse(text: &str) -> Settings {
    let mut settings = Settings::default();
    let json: Json = match serde_json::from_str(text) {
        Ok(s) => s,
        Err(e) => return Settings { problems: vec![format!("not read, the defaults stand: {e}")], ..settings },
    };
    let Some(sections) = json.as_object() else {
        return Settings { problems: vec!["not read, the defaults stand: not a JSON object".into()], ..settings };
    };
    settings.problems = sections
        .keys()
        .filter(|k| {
            !["keys", "language", "theme", "table", "ui", SCREEN_COLORS, "metadata_presets", "fillet_presets", "chamfer_presets"]
                .contains(&k.as_str())
        })
        .map(|k| format!("`{k}`: no such section"))
        .collect();
    if let Some(colors) = sections.get(SCREEN_COLORS) {
        if let Some(entries) = colors.as_object() {
            for (name, value) in entries {
                if LayerAssignments::ALL_ELEMENTS.iter().any(|&el| LayerAssignments::field_key(el) == name)
                    && let Some(rgb) = value.as_str().and_then(parse_hex_color)
                {
                    settings.screen_colors.insert(name.clone(), rgb);
                } else {
                    settings.problems.push(format!("`{SCREEN_COLORS}`: expected a drawing element and #RRGGBB for `{name}`"));
                }
            }
        } else {
            settings.problems.push(format!("`{SCREEN_COLORS}`: expected an object"));
        }
    }
    match sections.get("language").map(|l| l.as_str().filter(|c| crate::i18n::known(c))) {
        None => {}
        Some(Some(code)) => settings.language = Some(code.to_string()),
        Some(None) => settings.problems.push(language_problem()),
    }
    match sections.get("theme").map(|t| t.as_str().and_then(theme)) {
        None => {}
        Some(Some(pref)) => settings.theme = Some(pref),
        Some(None) => settings.problems.push(THEME_PROBLEM.into()),
    }
    match sections.get("table").map(|t| t["zoom"].as_f64().filter(|z| (0.5..=4.0).contains(z))) {
        None => {}
        Some(Some(zoom)) => settings.table_zoom = zoom as f32,
        Some(None) => settings.problems.push(ZOOM_PROBLEM.into()),
    }
    if let Some(ui_sec) = sections.get("ui") {
        if let Some(font_val) = ui_sec.get("font")
            && !font_val.is_null()
        {
            match font_val.as_str().map(str::trim) {
                Some("" | "auto") => settings.ui_font = None,
                Some(name) => settings.ui_font = Some(name.to_string()),
                None => settings.problems.push("`ui`: `font` must be a font file name or `auto`".into()),
            }
        }
        if let Some(size_val) = ui_sec.get("font_size")
            && !size_val.is_null()
        {
            match size_val.as_f64().filter(|s| s.is_finite() && (10.0..=28.0).contains(s)) {
                Some(size) => settings.ui_font_size = size as f32,
                None => settings.problems.push(UI_FONT_SIZE_PROBLEM.into()),
            }
        }
        if let Some(view_val) = ui_sec.get("default_view_mm")
            && !view_val.is_null()
        {
            match view_val.as_f64().filter(|v| v.is_finite() && (1.0..=1_000_000.0).contains(v)) {
                Some(v) => settings.default_view_mm = v,
                None => settings.problems.push(DEFAULT_VIEW_PROBLEM.into()),
            }
        }
    }
    // The fillet tool's presets (D283): positive numbers; what is not one is said, what is, stays.
    match sections.get("fillet_presets") {
        None | Some(Json::Null) => {}
        Some(Json::Array(v)) => {
            settings.fillet_presets.clear();
            for (i, size) in v.iter().enumerate() {
                match size.as_f64().filter(|r| r.is_finite() && *r > 0.0) {
                    Some(r) => settings.fillet_presets.push(r),
                    None => settings.problems.push(fillet_problem(i)),
                }
            }
            settings.fillet_presets = sorted_fillet(settings.fillet_presets);
        }
        Some(_) => settings.problems.push(FILLET_LIST_PROBLEM.into()),
    }
    match sections.get("chamfer_presets") {
        None | Some(Json::Null) => {}
        Some(Json::Array(v)) => {
            settings.chamfer_presets.clear();
            for (i, size) in v.iter().enumerate() {
                match chamfer_size(size) {
                    Some(s) => settings.chamfer_presets.push(s),
                    None => settings.problems.push(chamfer_problem(i)),
                }
            }
            settings.chamfer_presets = sorted_chamfer(settings.chamfer_presets);
        }
        Some(_) => settings.problems.push(CHAMFER_LIST_PROBLEM.into()),
    }
    let entries = match sections.get("keys") {
        None => &Vec::new(),
        Some(Json::Array(e)) => e,
        Some(_) => {
            settings.problems.push("`keys`: not a list, the default keys stand".into());
            return settings;
        }
    };
    for (k, entry) in entries.iter().enumerate() {
        if let Err(why) = apply(&mut settings.keys, entry, &mut settings.problems) {
            settings.problems.push(format!("keys[{k}]: {why} (in {entry})"));
        }
    }
    settings
}

/// A chamfer preset's entry (D284): a length, two lengths, or a pair like `[2,"30d"]`.
fn chamfer_size(size: &Json) -> Option<crate::presets::ChamferPreset> {
    let one = |v: &Json| v.as_f64().filter(|r| r.is_finite() && *r > 0.0);
    if let Some([x, y]) = size.as_array().map(|a| a.as_slice()) {
        let second = match y.as_str() {
            Some(text) => {
                let angle @ crate::presets::Dimension::Angle(_) = crate::presets::Dimension::parse(text)? else { return None };
                angle
            }
            None => crate::presets::Dimension::Length(one(y)?),
        };
        return Some((one(x)?, Some(second)));
    }
    Some((one(size)?, None))
}

/// The fillet presets sorted, without repeats.
pub(crate) fn sorted_fillet(mut presets: Vec<f64>) -> Vec<f64> {
    presets.sort_by(f64::total_cmp);
    presets.dedup();
    presets
}

/// The chamfer presets sorted, without repeats.
pub(crate) fn sorted_chamfer(mut presets: Vec<crate::presets::ChamferPreset>) -> Vec<crate::presets::ChamferPreset> {
    // All inputs have already been checked for finite positive values.
    presets.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    presets.dedup();
    presets
}

/// Writes `sections` into the settings at `path`: the file read, those sections set, the rest
/// (sections this version does not know too) kept as it is; the file and its folder made when
/// there is none. What could not be read or written is said, the file stands.
pub fn save(path: &std::path::Path, sections: &[(String, Json)]) -> Result<(), String> {
    let mut json: Json = match std::fs::read_to_string(path).map(|t| serde_json::from_str(&t)) {
        Ok(Ok(json)) => json,
        Ok(Err(e)) => return Err(format!("the file is not read, nothing written: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(e.to_string()),
    };
    let Some(object) = json.as_object_mut() else {
        return Err("the file is not a JSON object, nothing written".into());
    };
    for (name, value) in sections {
        object.insert(name.clone(), value.clone());
    }
    let text = format!("{}\n", serde_json::to_string_pretty(&json).unwrap_or_default());
    if let Some(folder) = path.parent().filter(|f| !f.as_os_str().is_empty()) {
        std::fs::create_dir_all(folder).map_err(|e| format!("not written: {e}"))?;
    }
    std::fs::write(path, text).map_err(|e| format!("not written: {e}"))
}

/// Opens the file at `path` in the system's own program for it: the settings file, as the
/// engineer asked to see it.
pub fn open(path: &std::path::Path) -> Result<(), String> {
    let mut command = if cfg!(windows) {
        let mut command = std::process::Command::new("cmd");
        command.args(["/C", "start", ""]);
        command
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else {
        std::process::Command::new("xdg-open")
    };
    command.arg(path).spawn().map(drop).map_err(|e| format!("not opened: {e}"))
}

/// The `fillet_presets` section (D284): the radiuses as the file writes them.
pub(crate) fn fillet_json(fillet: &[f64]) -> Json {
    Json::Array(fillet.iter().map(|r| json!(short_save(*r))).collect())
}

/// The `chamfer_presets` section (D284): a size, or a pair of two.
pub(crate) fn chamfer_json(chamfer: &[crate::presets::ChamferPreset]) -> Json {
    Json::Array(
        chamfer
            .iter()
            .map(|(a, b)| match b {
                None => json!(short_save(*a)),
                Some(crate::presets::Dimension::Length(b)) => json!([short_save(*a), short_save(*b)]),
                Some(crate::presets::Dimension::Angle(b)) => json!([short_save(*a), format!("{}d", short_save(*b))]),
            })
            .collect(),
    )
}

/// The `keys` section (D132, D376): the differences from the defaults, each written as the file
/// takes it — a key given to an action, or a key taken off with `"action": null`. The keys taken
/// off go first, so that a key given to an action is not taken off again.
pub(crate) fn keys_json(keys: &Keys) -> Json {
    let mut entries = Vec::new();
    let mut taken_off: Vec<KeyboardShortcut> = Vec::new();
    for a in &ACTIONS {
        if let (None, Some(default)) = (keys.get(a.act), a.key)
            && !taken_off.contains(&default)
        {
            taken_off.push(default);
            entries.push(json!({"key": default.format(&egui::ModifierNames::NAMES, false), "action": Json::Null}));
        }
    }
    for a in &ACTIONS {
        let in_force = keys.get(a.act);
        if in_force == a.key.as_ref() {
            continue;
        }
        if let Some(key) = in_force {
            entries.push(json!({"key": key.format(&egui::ModifierNames::NAMES, false), "action": a.name}));
        }
    }
    Json::Array(entries)
}

/// A number as the settings file and the settings table write it: a point, no trailing zeros.
pub(crate) fn point(x: f64) -> String {
    let s = format!("{x:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

/// Rounds to the 6th decimal, as the sketch's numbers are kept.
fn short_save(x: f64) -> f64 {
    (x * 1e6).round() / 1e6
}

/// Applies one entry of `keys`; an action losing its key to it is said in `problems`.
fn apply(keys: &mut Keys, entry: &Json, problems: &mut Vec<String>) -> Result<(), String> {
    let text = entry["key"].as_str().ok_or("no `key`")?;
    let key = shortcut(text).ok_or_else(|| key_problem(text))?;
    match &entry["action"] {
        Json::Null if entry.get("action").is_some() => {
            let had = keys.with(&key);
            if had.is_empty() {
                return Err("no action has this key".into());
            }
            for act in had {
                keys.set(act, None);
            }
        }
        Json::String(name) => {
            let a = ACTIONS.iter().find(|a| a.name == name).ok_or_else(|| format!("no action `{name}`; the menu shows each one's name"))?;
            for lost in keys.set(a.act, Some(key)) {
                problems.push(format!("{text}: `{}` has it no more, `{name}` has", lost.action().name));
            }
        }
        _ => return Err("`action` is an action's name, or null to take the key off".into()),
    }
    Ok(())
}

/// A key as written: modifiers and a key joined by `+`, in any case ("ctrl+shift+s", "F2").
pub(crate) fn shortcut(text: &str) -> Option<KeyboardShortcut> {
    let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
    let key = parts.pop()?;
    let mut modifiers = Modifiers::NONE;
    for m in parts {
        modifiers = modifiers.plus(match m.to_lowercase().as_str() {
            "ctrl" | "cmd" | "command" => Modifiers::COMMAND,
            "shift" => Modifiers::SHIFT,
            "alt" => Modifiers::ALT,
            _ => return None,
        });
    }
    let capitalised = |s: &str| s.chars().take(1).flat_map(char::to_uppercase).chain(s.chars().skip(1)).collect::<String>();
    let key = Key::from_name(key).or_else(|| Key::from_name(&capitalised(&key.to_lowercase()))).or_else(|| Key::from_name(&key.to_uppercase()))?;
    Some(KeyboardShortcut::new(modifiers, key))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::actions::Act;

    fn ctrl(key: Key) -> KeyboardShortcut {
        KeyboardShortcut::new(Modifiers::COMMAND, key)
    }

    #[test]
    fn keys_as_written() {
        assert_eq!(shortcut("Ctrl+Shift+S"), Some(KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::S)));
        assert_eq!(shortcut("ctrl + y"), Some(ctrl(Key::Y)));
        assert_eq!(shortcut("delete"), Some(KeyboardShortcut::new(Modifiers::NONE, Key::Delete)));
        assert_eq!(shortcut("f2"), Some(KeyboardShortcut::new(Modifiers::NONE, Key::F2)));
        assert_eq!(shortcut("Hyper+S"), None);
        assert_eq!(shortcut("Ctrl+"), None);
    }

    /// Only differences: the rest keep their defaults; a key moved, one taken off.
    #[test]
    fn differences_from_the_defaults() {
        let text = json!({"keys": [{"key": "Ctrl+Shift+Z", "action": "edit.redo"}, {"key": "Ctrl+W", "action": null}]}).to_string();
        let Settings { keys, problems, .. } = parse(&text);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(keys.get(Act::Redo), Some(&KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z)));
        assert_eq!(keys.get(Act::Close), None);
        assert_eq!(keys.get(Act::Undo), Some(&ctrl(Key::Z)));
    }

    /// What cannot be applied is said, and the rest applies; a key taken from another action
    /// is said too.
    #[test]
    fn problems_said() {
        let text = json!({
            "keys": [
                {"key": "Ctrl+S", "action": "sketch.line"},
                {"key": "Ctrl+Q", "action": "file.quit"},
                {"key": "Hyper+Q", "action": "file.exit"},
                {"key": "Ctrl+F12", "action": null},
                {"action": "file.exit"},
                {"key": "Ctrl+Q", "action": "file.exit"}
            ],
            "layuot": {}
        })
        .to_string();
        let Settings { keys, problems, .. } = parse(&text);
        assert_eq!(keys.get(Act::Line), Some(&ctrl(Key::S)));
        assert_eq!(keys.get(Act::Save), None);
        assert_eq!(keys.get(Act::Exit), Some(&ctrl(Key::Q)));
        let said = problems.join("\n");
        for part in [
            "`layuot`: no such section",
            "`file.save` has it no more",
            "no action `file.quit`",
            "`Hyper+Q` is not a key",
            "no action has this key",
            "no `key`",
        ] {
            assert!(said.contains(part), "{part}:\n{said}");
        }
        assert_eq!(problems.len(), 6, "{said}");
    }

    /// The theme is one of the three words; anything else is said.
    #[test]
    fn the_theme_is_one_of_the_three() {
        for (w, pref) in THEMES {
            assert_eq!(word(pref), w, "the reverse");
        }
        assert_eq!(parse(&json!({"theme": "dark"}).to_string()).theme, Some(egui::ThemePreference::Dark));
        assert_eq!(parse("{}").theme, None);
        let Settings { theme, problems, .. } = parse(&json!({"theme": "blue"}).to_string());
        assert_eq!(theme, None);
        assert!(problems.join("\n").contains("`theme`: system, light or dark"), "{problems:?}");
    }

    /// The language is a code the window has, or `system`; anything else is said.
    #[test]
    fn the_language_is_one_the_window_has() {
        assert_eq!(parse(&json!({"language": "ru"}).to_string()).language.as_deref(), Some("ru"));
        assert_eq!(parse("{}").language, None);
        let Settings { language, problems, .. } = parse(&json!({"language": "klingon"}).to_string());
        assert_eq!(language, None);
        assert!(problems.join("\n").contains("`language`: one of system, en, ru"), "{problems:?}");
    }

    #[test]
    fn the_tables_are_zoomed() {
        assert_eq!(parse(&json!({"table": {"zoom": 1.5}}).to_string()).table_zoom, 1.5);
        assert_eq!(parse("{}").table_zoom, 1.0);
        let Settings { table_zoom, problems, .. } = parse(&json!({"table": {"zoom": 10}}).to_string());
        assert_eq!(table_zoom, 1.0);
        assert!(problems.join("\n").contains("`table`: `zoom` from 0.5 to 4"), "{problems:?}");
    }

    #[test]
    fn personal_drawing_colors_round_trip_without_changing_other_settings() {
        let path = std::env::temp_dir().join(format!("datum-screen-colors-{}.json", std::process::id()));
        std::fs::write(&path, r##"{"theme":"dark","drawing_screen_colors":{"dimension_line":"#01abFF","unknown":"#ffaabb","text":"red"}}"##).unwrap();
        let settings = load(Some(&path));
        assert_eq!(settings.problems.len(), 2);
        assert_eq!(settings.screen_colors, BTreeMap::from([("dimension_line".into(), [1, 171, 255])]));
        save_screen_colors(&path, &settings.screen_colors).unwrap();
        let saved = load(Some(&path));
        assert!(saved.problems.is_empty());
        assert_eq!(saved.screen_colors, settings.screen_colors);
        assert_eq!(saved.theme, Some(egui::ThemePreference::Dark));
        save_screen_colors(&path, &BTreeMap::new()).unwrap();
        assert!(load(Some(&path)).screen_colors.is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn ui_font_and_size_are_parsed_and_validated() {
        let def = parse("{}");
        assert_eq!(def.ui_font, None);
        assert_eq!(def.ui_font_size, crate::fonts::DEFAULT_UI_FONT_SIZE);
        assert_eq!(def.default_view_mm, DEFAULT_VIEW_MM);
        let custom = parse(&json!({"ui": {"font": "GOST2.304-81TypeB-Regular.ttf", "font_size": 16, "default_view_mm": 5000}}).to_string());
        assert!(custom.problems.is_empty());
        assert_eq!(custom.ui_font.as_deref(), Some("GOST2.304-81TypeB-Regular.ttf"));
        assert_eq!(custom.ui_font_size, 16.0);
        assert_eq!(custom.default_view_mm, 5000.0);
        let bad = parse(&json!({"ui": {"font": "auto", "font_size": 40, "default_view_mm": 0}}).to_string());
        assert_eq!(bad.ui_font, None);
        assert_eq!(bad.ui_font_size, crate::fonts::DEFAULT_UI_FONT_SIZE);
        assert_eq!(bad.default_view_mm, DEFAULT_VIEW_MM);
        assert!(bad.problems.join("\n").contains("`ui`: `font_size` from 10 to 28"));
        assert!(bad.problems.join("\n").contains("`ui`: `default_view_mm` from 1 to 1000000"));
    }

    /// The fillet tool's presets (D283): radiuses and chamfer sizes, positive numbers; sorted and
    /// without repeats; an empty list stands for none; what is wrong is said, what is right stays.
    #[test]
    fn the_fillet_tool_has_its_presets() {
        let angles = parse(r#"{"chamfer_presets":[[2,"30°"],[2,30],[2,"30d"]]}"#);
        assert!(angles.problems.is_empty());
        let saved = chamfer_json(&angles.chamfer_presets);
        assert_eq!(saved, json!([[2., 30.], [2., "30d"]]));
        assert_eq!(parse(&json!({"chamfer_presets":saved}).to_string()).chamfer_presets, angles.chamfer_presets);
        let Settings { fillet_presets, chamfer_presets, .. } = parse("{}");
        assert_eq!(fillet_presets, [2.0, 5.0], "the defaults");
        assert_eq!(chamfer_presets, [(2.0, None), (4.0, None)], "the defaults");
        let s = parse(&json!({"fillet_presets": [5, 2, 5, 3], "chamfer_presets": []}).to_string());
        assert_eq!(s.fillet_presets, [2.0, 3.0, 5.0], "sorted, without repeats");
        assert!(s.chamfer_presets.is_empty(), "an empty list is none");
        assert!(s.problems.is_empty(), "{:?}", s.problems);
        let s = parse(&json!({"chamfer_presets": [2, [2, 4], 3, 5, 2]}).to_string());
        assert_eq!(
            s.chamfer_presets,
            [(2.0, None), (2.0, Some(crate::presets::Dimension::Length(4.0))), (3.0, None), (5.0, None)],
            "pairs and numbers, sorted"
        );
        assert!(s.problems.is_empty(), "{:?}", s.problems);
        let Settings { fillet_presets, problems, .. } = parse(&json!({"fillet_presets": [2, "big", -1, 0]}).to_string());
        assert_eq!(fillet_presets, [2.0], "the one that stands, stands");
        let said = problems.join("\n");
        assert!(said.contains("`fillet_presets`: positive numbers"), "{problems:?}");
        let Settings { fillet_presets, problems, .. } = parse(&json!({"fillet_presets": 2}).to_string());
        assert_eq!(fillet_presets, [2.0, 5.0], "not a list: the defaults stand");
        assert!(problems.join("\n").contains("`fillet_presets`: a list of numbers"), "{problems:?}");
        let Settings { chamfer_presets, problems, .. } = parse(&json!({"chamfer_presets": [[2, 0], [1, 2, 3]]}).to_string());
        assert!(chamfer_presets.is_empty(), "wrong entries stand not (an empty list stands)");
        let said = problems.join("\n");
        assert!(said.contains("`chamfer_presets`: a number or a pair"), "{problems:?}");
    }

    /// The editor's save (D284, D376): the sections set into the file, the rest kept; a broken
    /// file is said, nothing written; no file or folder, they are made.
    #[test]
    fn the_sections_are_saved_into_the_settings() {
        let dir = std::env::temp_dir().join(format!("datum-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("nested").join("settings.json");
        let presets = || {
            [
                ("fillet_presets".to_string(), fillet_json(&[2.0, 5.0])),
                ("chamfer_presets".to_string(), chamfer_json(&[(2.0, None), (2.0, Some(crate::presets::Dimension::Length(4.0)))])),
            ]
        };
        // No file and no folder: they are made with the two sections.
        crate::settings::save(&path, &presets()).unwrap();
        let said = std::fs::read_to_string(&path).unwrap();
        assert_eq!(parse(&said).fillet_presets, [2.0, 5.0]);
        assert_eq!(parse(&said).chamfer_presets, [(2.0, None), (2.0, Some(crate::presets::Dimension::Length(4.0)))]);
        // A section of the engineer's, one this version does not know, stays; the presets change.
        std::fs::write(&path, r#"{"language": "ru", "metadata_presets": {"a": 1}, "fillet_presets": [3]}"#).unwrap();
        crate::settings::save(
            &path,
            &[("fillet_presets".to_string(), fillet_json(&[2.0])), ("chamfer_presets".to_string(), chamfer_json(&[(4.0, None)]))],
        )
        .unwrap();
        let json: Json = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let s = parse(&json.to_string());
        assert_eq!(s.language.as_deref(), Some("ru"), "the rest kept");
        assert_eq!(json["metadata_presets"]["a"], 1, "a section this version does not know kept");
        assert_eq!(s.fillet_presets, [2.0]);
        assert_eq!(s.chamfer_presets, [(4.0, None)]);
        // A broken file: nothing written, said.
        std::fs::write(&path, "not json").unwrap();
        let err = crate::settings::save(&path, &[("theme".to_string(), json!("dark"))]).unwrap_err();
        assert!(err.contains("not read"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json", "the file stands");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The `keys` section (D376) holds the differences from the defaults and reads back as the
    /// same keys: one changed, one taken off, one left as it was.
    #[test]
    fn the_keys_are_written_as_the_file_takes_them() {
        let mut keys = Keys::default();
        let redo = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
        keys.set(Act::Redo, Some(redo));
        keys.set(Act::Close, None);
        let written = keys_json(&keys);
        let entries = written.as_array().unwrap();
        assert_eq!(entries.len(), 2, "{written}");
        assert!(entries.iter().any(|e| e["action"] == "edit.redo" && e["key"] == "Ctrl+Shift+Z"), "{written}");
        assert!(entries.iter().any(|e| e["action"].is_null() && e["key"] == "Ctrl+W"), "{written}");
        let read = parse(&json!({"keys": written}).to_string());
        assert!(read.problems.is_empty(), "{:?}", read.problems);
        for a in &ACTIONS {
            assert_eq!(read.keys.get(a.act), keys.get(a.act), "{}", a.name);
        }
        // Back to the defaults: nothing has to be written.
        let mut keys = Keys::default();
        keys.set(Act::Save, Act::Save.action().key);
        assert_eq!(keys_json(&keys), json!([]));
    }

    #[test]
    fn a_broken_file_keeps_the_defaults() {
        let Settings { keys, problems, .. } = parse("{\"keys\": [");
        assert_eq!(keys.get(Act::Save), Some(&ctrl(Key::S)));
        assert!(problems[0].starts_with("not read"), "{problems:?}");
    }
}
