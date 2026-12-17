//! The folder work is kept in (D115, D133, D141): the project of a model (the nearest folder
//! above it with [`PROJECT_FILE`]), or else the folder beside the program. Files of a kind lie
//! flat in the folder named after it: models in `part`, elements in `library`, exports in
//! `dxf`, `step`, `pdf`; a kind nobody listed (a macro's `stl`) goes the same way. A project may
//! name a kind's folder otherwise, for every engineer in it:
//!
//! ```json
//! {"folders": {"part": "Детали", "stl": "3D-печать"}}
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// The file that makes a folder a project (VISION §6).
pub const PROJECT_FILE: &str = "mcadr-project.json";

/// Legacy project marker accepted on read for backwards compatibility (D477).
pub const LEGACY_PROJECT_FILE: &str = "datum-project.json";

/// Native MCADR document extensions (UTF-8 JSON inside, D478).
pub const PART_EXT: &str = "mpt";
pub const DRAWING_EXT: &str = "mdw";
pub const ASSEMBLY_EXT: &str = "mam";

/// All extensions accepted when opening an MCADR document (native + legacy `.json`).
pub const DOCUMENT_EXTS: &[&str] = &[PART_EXT, DRAWING_EXT, ASSEMBLY_EXT, "json"];

/// Whether `path` has a model extension (`.mpt`, `.mam`, or `.json`).
pub fn is_model_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(PART_EXT) || e.eq_ignore_ascii_case(ASSEMBLY_EXT) || e.eq_ignore_ascii_case("json"))
}

/// Whether `path` has a standalone drawing extension (`.mdw` or legacy `.drawing.json`).
pub fn is_drawing_ext(path: &Path) -> bool {
    if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case(DRAWING_EXT)) {
        return true;
    }
    path.file_name().is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().ends_with(".drawing.json"))
}

/// Whether `path` has any MCADR document extension (`.mpt`, `.mdw`, `.mam`, or `.json`).
pub fn is_document_ext(path: &Path) -> bool {
    is_model_ext(path) || path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case(DRAWING_EXT))
}

/// Existing project file in `folder`, preferring [`PROJECT_FILE`] over [`LEGACY_PROJECT_FILE`].
pub fn project_file(folder: &Path) -> Option<PathBuf> {
    let current = folder.join(PROJECT_FILE);
    if current.is_file() {
        return Some(current);
    }
    let legacy = folder.join(LEGACY_PROJECT_FILE);
    legacy.is_file().then_some(legacy)
}

/// The engineer's settings file name (D132): one, shared by the window and the presets the
/// command layer lists (D277).
pub const SETTINGS_FILE: &str = "settings.json";

/// The folder name for drawing fonts (D378): project `fonts/` then program `fonts/`, never OS
/// system fonts.
pub const FONTS_FOLDER: &str = "fonts";

/// The settings file: beside the program if there, else in the user's folder (there or not):
/// `%APPDATA%\MCADR` on Windows, `$XDG_CONFIG_HOME/mcadr` or `~/.config/mcadr` elsewhere
/// (falling back to the legacy `Datum` / `datum` folder if only that exists).
pub fn settings_path() -> Option<PathBuf> {
    let beside = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(SETTINGS_FILE)));
    if let Some(p) = beside.filter(|p| p.exists()) {
        return Some(p);
    }
    let env = |name| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let (primary, legacy) = if cfg!(windows) {
        let base = env("APPDATA");
        (base.as_ref().map(|d| d.join("MCADR")), base.map(|d| d.join("Datum")))
    } else {
        let base = env("XDG_CONFIG_HOME").or_else(|| env("HOME").map(|h| h.join(".config")));
        (base.as_ref().map(|d| d.join("mcadr")), base.map(|d| d.join("datum")))
    };
    let primary = primary.map(|d| d.join(SETTINGS_FILE));
    if primary.as_ref().is_some_and(|p| p.exists()) {
        return primary;
    }
    if let Some(old) = legacy.map(|d| d.join(SETTINGS_FILE)).filter(|p| p.exists()) {
        return Some(old);
    }
    primary
}

/// The project the model file `model` belongs to.
pub fn project_root(model: &Path) -> Option<PathBuf> {
    model.ancestors().skip(1).find(|d| project_file(d).is_some()).map(Path::to_path_buf)
}

/// The project the model at `model` works in: its file's, or, for a model without a file, the
/// folder open for it.
pub fn project_of(model: Option<&Path>, open: Option<&Path>) -> Option<PathBuf> {
    model.and_then(project_root).or_else(|| open.map(Path::to_path_buf))
}

/// The workspace of the model at `model`: its project, or else the folder beside the program.
pub fn root(model: Option<&Path>) -> Option<PathBuf> {
    model.and_then(project_root).or_else(|| std::env::current_exe().ok()?.parent().map(Path::to_path_buf))
}

/// The folder for files of `kind` in the workspace of the model at `model`, not made.
pub fn folder(kind: &str, model: Option<&Path>) -> Result<PathBuf, String> {
    let root = root(model).ok_or("no folder to work in: neither a project nor the program's")?;
    folder_in(&root, kind)
}

/// The folder for files of `kind` in workspace `root`: `kind`, or the name its project gives it.
pub fn folder_in(root: &Path, kind: &str) -> Result<PathBuf, String> {
    let Some(file) = project_file(root) else { return Ok(root.join(kind)) };
    let Ok(text) = std::fs::read_to_string(&file) else { return Ok(root.join(kind)) };
    let project: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    match &project["folders"][kind] {
        Value::Null => Ok(root.join(kind)),
        Value::String(name) if one_name(name) => Ok(root.join(name)),
        other => Err(format!("{}: folders.{kind} is {other}, not one folder name (no path)", file.display())),
    }
}

/// Whether `name` is one folder's name, no path: the layout stays flat.
fn one_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!((parts.next(), parts.next()), (Some(std::path::Component::Normal(_)), None)) && !name.contains(['/', '\\'])
}

/// Font directories in cascade priority order (D378): the active project's `fonts/` (honouring
/// `folders.fonts` in `datum-project.json`), then `fonts/` beside the executable, or the
/// repository's `fonts/` in a dev build when none sits beside the executable. OS system fonts are
/// never searched.
pub fn font_dirs(project: Option<&Path>) -> Result<Vec<PathBuf>, String> {
    let program = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf));
    let dev = Path::new(env!("CARGO_MANIFEST_DIR")).parent().and_then(Path::parent).map(|r| r.join(FONTS_FOLDER));
    font_dirs_with(project, program.as_deref(), dev.as_deref())
}

/// Same cascade as [`font_dirs`] with explicit `program` and `dev_fallback` roots for tests.
pub fn font_dirs_with(project: Option<&Path>, program: Option<&Path>, dev_fallback: Option<&Path>) -> Result<Vec<PathBuf>, String> {
    let mut dirs = Vec::new();
    let mut push_dir = |dir: PathBuf| {
        if dir.is_dir() && !dirs.iter().any(|existing| existing == &dir) {
            dirs.push(dir);
        }
    };
    if let Some(root) = project {
        push_dir(folder_in(root, FONTS_FOLDER)?);
    }
    let program_fonts = program.map(|p| p.join(FONTS_FOLDER));
    let has_program_fonts = program_fonts.as_ref().is_some_and(|d| d.is_dir());
    if let Some(dir) = program_fonts {
        push_dir(dir);
    }
    if !has_program_fonts && let Some(dir) = dev_fallback {
        push_dir(dir.to_path_buf());
    }
    Ok(dirs)
}

/// Finds a single font file by `file_name` across `dirs` in priority order (D378). Rejects path
/// separators and `..`.
pub fn find_font_in(file_name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    if !one_name(file_name) {
        return None;
    }
    dirs.iter().map(|d| d.join(file_name)).find(|p| p.is_file())
}

/// Lists `.ttf` and `.otf` files across `dirs` in deterministic order by lowercase filename;
/// earlier directories in `dirs` take precedence on name collisions (D378).
pub fn font_files_in(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut found: BTreeMap<String, PathBuf> = BTreeMap::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        let mut local: Vec<(String, PathBuf)> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_file() && is_font_file(p))
            .filter_map(|p| Some((p.file_name()?.to_str()?.to_ascii_lowercase(), p)))
            .collect();
        local.sort_by(|a, b| a.0.cmp(&b.0));
        for (key, path) in local {
            found.entry(key).or_insert(path);
        }
    }
    found.into_values().collect()
}

fn is_font_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("ttf") || e.eq_ignore_ascii_case("otf"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A project named `tag` whose project file says `folders`.
    fn project(tag: &str, folders: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("datum-workspace-{tag}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(PROJECT_FILE), folders).unwrap();
        root
    }

    #[test]
    fn a_kind_names_its_folder() {
        let root = project("empty", "{}");
        assert_eq!(folder_in(&root, "dxf").unwrap(), root.join("dxf"));
        assert_eq!(folder_in(&root, "stl").unwrap(), root.join("stl"), "a kind nobody listed");
        let bare = std::env::temp_dir().join("datum-workspace-no-project");
        assert_eq!(folder_in(&bare, "part").unwrap(), bare.join("part"), "no project file: the defaults");
    }

    #[test]
    fn the_project_renames() {
        let root = project("renamed", r#"{"folders": {"part": "Детали", "stl": "3D-печать"}}"#);
        assert_eq!(folder_in(&root, "part").unwrap(), root.join("Детали"));
        assert_eq!(folder_in(&root, "stl").unwrap(), root.join("3D-печать"));
        assert_eq!(folder_in(&root, "dxf").unwrap(), root.join("dxf"));
    }

    /// Only a name: a path, an empty name, `..` or not a string is refused, never guessed.
    #[test]
    fn only_a_name() {
        for (k, bad) in [r#""export/stl""#, r#""export\\stl""#, r#""""#, r#""..""#, r#""/abs""#, "3"].into_iter().enumerate() {
            let root = project(&format!("bad{k}"), &format!(r#"{{"folders": {{"stl": {bad}}}}}"#));
            let e = folder_in(&root, "stl").unwrap_err();
            assert!(e.contains("not one folder name"), "{bad}: {e}");
        }
        let root = project("broken", "{not json");
        assert!(folder_in(&root, "part").is_err(), "a broken project file is said");
    }

    #[test]
    fn font_dirs_cascade_project_before_program() {
        let proj = project("fonts-proj", r#"{"folders": {"fonts": "Шрифты"}}"#);
        std::fs::create_dir_all(proj.join("Шрифты")).unwrap();
        let prog = std::env::temp_dir().join("datum-workspace-fonts-prog");
        let _ = std::fs::remove_dir_all(&prog);
        std::fs::create_dir_all(prog.join("fonts")).unwrap();
        let dev = std::env::temp_dir().join("datum-workspace-fonts-dev");
        let _ = std::fs::remove_dir_all(&dev);
        std::fs::create_dir_all(&dev).unwrap();

        let dirs = font_dirs_with(Some(&proj), Some(&prog), Some(&dev)).unwrap();
        assert_eq!(dirs, vec![proj.join("Шрифты"), prog.join("fonts")], "dev fallback skipped when program has fonts/");
    }

    #[test]
    fn font_dirs_uses_dev_fallback_only_without_program_fonts() {
        let prog = std::env::temp_dir().join("datum-workspace-fonts-empty-prog");
        let _ = std::fs::remove_dir_all(&prog);
        std::fs::create_dir_all(&prog).unwrap();
        let dev = std::env::temp_dir().join("datum-workspace-fonts-dev-only");
        let _ = std::fs::remove_dir_all(&dev);
        std::fs::create_dir_all(&dev).unwrap();

        let dirs = font_dirs_with(None, Some(&prog), Some(&dev)).unwrap();
        assert_eq!(dirs, vec![dev]);
    }

    #[test]
    fn find_font_prefers_project_and_rejects_paths() {
        let proj = project("fonts-override-proj", "{}");
        let prog = std::env::temp_dir().join("datum-workspace-fonts-override-prog");
        let _ = std::fs::remove_dir_all(&prog);
        std::fs::create_dir_all(proj.join("fonts")).unwrap();
        std::fs::create_dir_all(prog.join("fonts")).unwrap();
        std::fs::write(proj.join("fonts/A.ttf"), b"proj").unwrap();
        std::fs::write(prog.join("fonts/A.ttf"), b"prog").unwrap();
        std::fs::write(prog.join("fonts/B.otf"), b"prog-b").unwrap();
        std::fs::write(prog.join("fonts/LICENSE"), b"ignore").unwrap();

        let dirs = font_dirs_with(Some(&proj), Some(&prog), None).unwrap();
        assert_eq!(find_font_in("A.ttf", &dirs), Some(proj.join("fonts/A.ttf")));
        assert_eq!(find_font_in("B.otf", &dirs), Some(prog.join("fonts/B.otf")));
        assert_eq!(find_font_in("missing.ttf", &dirs), None);
        assert_eq!(find_font_in("../A.ttf", &dirs), None);
        assert_eq!(find_font_in("sub/A.ttf", &dirs), None);
        assert_eq!(find_font_in("", &dirs), None);

        let files = font_files_in(&dirs);
        assert_eq!(files, vec![proj.join("fonts/A.ttf"), prog.join("fonts/B.otf")]);
    }

    #[test]
    fn bundled_gost_fonts_found_via_default_cascade() {
        let dirs = font_dirs(None).unwrap();
        assert!(find_font_in("GOST2.304-81TypeB-Regular.ttf", &dirs).is_some(), "Regular GOST font must be bundled");
        assert!(find_font_in("GOST2.304-81TypeB-Slanted.ttf", &dirs).is_some(), "Slanted GOST font must be bundled");
    }

    #[test]
    fn native_extensions_and_legacy_fallback() {
        assert!(is_model_ext(Path::new("part.mpt")));
        assert!(is_model_ext(Path::new("PART.MPT")));
        assert!(is_model_ext(Path::new("assy.mam")));
        assert!(is_model_ext(Path::new("legacy.json")));
        assert!(!is_model_ext(Path::new("sheet.mdw")));
        assert!(!is_model_ext(Path::new("out.pdf")));

        assert!(is_drawing_ext(Path::new("sheet.mdw")));
        assert!(is_drawing_ext(Path::new("SHEET.MDW")));
        assert!(is_drawing_ext(Path::new("legacy.drawing.json")));
        assert!(!is_drawing_ext(Path::new("part.mpt")));

        assert!(is_document_ext(Path::new("part.mpt")));
        assert!(is_document_ext(Path::new("sheet.mdw")));
        assert!(is_document_ext(Path::new("assy.mam")));
        assert!(is_document_ext(Path::new("legacy.json")));
        assert!(!is_document_ext(Path::new("out.pdf")));

        let dir = std::env::temp_dir().join(format!("mcadr-legacy-proj-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(LEGACY_PROJECT_FILE), "{}").unwrap();
        assert_eq!(project_file(&dir), Some(dir.join(LEGACY_PROJECT_FILE)));
        std::fs::write(dir.join(PROJECT_FILE), "{}").unwrap();
        assert_eq!(project_file(&dir), Some(dir.join(PROJECT_FILE)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
