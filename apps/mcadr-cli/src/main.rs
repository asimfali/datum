//! `mcadr`: the MCADR program — its window (a double click), the command line and the MCP
//! server, in one file (D127).

use std::{
    fs::File,
    io::BufWriter,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Instant,
};

use mcadr_brep::{Body, Mesh, tessellate};
use mcadr_graph::{Evaluator, Value};
use mcadr_math::expr::Num;
use mcadr_model::drawing::PdfOverrides;
use mcadr_model::load_graph as load;

mod export;

const USAGE: &str = "usage:
  mcadr build <model.json> [--out <file.step|file.stl|file.obj> [--approximate]]
                                                        evaluate a model, export its final bodies;
                                                        --approximate: STEP writes what it has no
                                                        exact type for as B-splines (D147)
  mcadr dxf <model.json> --out <file.dxf> [--feature <name>] [--approximate]
                                                        flat blank of an unfold feature as DXF (R2000);
                                                        --approximate: curves with no exact entity
                                                        (a trim's cut) as polylines (D147, D211)
  mcadr pdf <drawing.json|model.json>... --out <file.pdf> [--monochrome|--color] [--thin-lines|--standard-lines]
                                                        vector PDF, one row per drawing or legacy model
                                                        in the supplied top-to-bottom order;
                                                        omitted options follow each sheet's standard
  mcadr drawing <params.json>                           edit and/or export a standalone drawing using the
                                                        shared `drawing` command parameters; prints JSON
  mcadr extract-drawing <params.json>                   move embedded drawing sheets of a legacy model to a
                                                        model copy and standalone drawing; prints JSON
  mcadr determinism-check <model.json|dir>...           same result on 1, 4 and 16 threads (C4)
  mcadr view <model.json>                               window: the model in 3D, parameters to edit
  mcadr <model.json>                                    the same (a model dropped on mcadr.exe)
  mcadr                                                 the viewer without a model: open one from it
  mcadr snapshot <model.json> --out <file.png> [--size WxH] [--view iso|top|bottom|front|back|left|right]
                                                        picture of the final bodies and sketches
  mcadr bench-view <model.json> [--size WxH] [--frames N] [--set name=value]...
                                                        GPU time per frame, whole model and close up
  mcadr mcp                                             MCP server on stdin/stdout
--level <name>: build, dxf, pdf, snapshot and bench-view take that variant of a part (D169)
threads: RAYON_NUM_THREADS (default: all cores)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mcadr: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The window, on the model at `path` if given. Started by a double click, the console Windows
/// made for it goes; why the window could not open is then said in a message box too.
fn window(path: Option<PathBuf>) -> Result<(), String> {
    #[cfg(windows)]
    let_go_of_own_console();
    mcadr_view::run(path).inspect_err(|e| mcadr_view::log::fail(&format!("MCADR could not open its window: {e}")))
}

/// Lets go of the console if this program is alone in it: the one Windows made for a double
/// click, which then closes (after a flash). A console shared with a shell (`cmd`) stays, and
/// what is printed goes there (D127).
#[cfg(windows)]
#[allow(unsafe_code)]
fn let_go_of_own_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
        fn FreeConsole() -> i32;
    }
    let mut list = [0u32; 2];
    // SAFETY: `list` holds the two IDs it is said to; `FreeConsole` takes nothing. Both only ask
    // the system, and a failure leaves the console as it was.
    unsafe {
        if GetConsoleProcessList(list.as_mut_ptr(), 2) == 1 {
            FreeConsole();
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    // `--level <name>`: a variant of a part (D152, D169), wherever it is given.
    let mut args = args.to_vec();
    let level = match args.iter().position(|a| a == "--level") {
        Some(k) if k + 1 < args.len() => {
            let l = args.remove(k + 1);
            args.remove(k);
            Some(l)
        }
        Some(_) => return Err(USAGE.into()),
        None => None,
    };
    let level = level.as_deref();
    match args.split_first() {
        Some((cmd, rest)) if cmd == "build" => cmd_build(rest, level),
        Some((cmd, rest)) if cmd == "pdf" => cmd_pdf(rest, level),
        Some((cmd, rest)) if cmd == "drawing" => cmd_drawing(rest),
        Some((cmd, rest)) if cmd == "extract-drawing" || cmd == "extract_drawing" => cmd_extract_drawing(rest),
        Some((cmd, rest)) if cmd == "dxf" => cmd_dxf(rest, level),
        Some((cmd, rest)) if cmd == "determinism-check" => cmd_determinism(rest),
        Some((cmd, rest)) if cmd == "snapshot" => cmd_snapshot(rest, level),
        Some((cmd, rest)) if cmd == "bench-view" => cmd_bench_view(rest, level),
        Some((cmd, [model])) if cmd == "view" => window(Some(PathBuf::from(model))),
        // A model dropped on the program, or opened with it: show it.
        Some((model, [])) if model.ends_with(".json") && Path::new(model).is_file() => window(Some(PathBuf::from(model))),
        // Started without arguments (a double click): the viewer, with models to open from it.
        None => window(None),
        Some((cmd, [])) if cmd == "mcp" => {
            mcadr_mcp::Server::default().serve(std::io::stdin().lock(), std::io::stdout().lock()).map_err(|e| e.to_string())
        }
        _ => Err(USAGE.into()),
    }
}

fn hex8(h: [u8; 32]) -> String {
    h[..4].iter().map(|b| format!("{b:02x}")).collect()
}

fn cmd_build(args: &[String], level: Option<&str>) -> Result<(), String> {
    let (model, out, approximate) = match args {
        [m] => (m, None, false),
        [m, flag, o] if flag == "--out" => (m, Some(Path::new(o)), false),
        [m, flag, o, a] if flag == "--out" && a == "--approximate" => (m, Some(Path::new(o)), true),
        _ => return Err(USAGE.into()),
    };
    let g = load(Path::new(model), level)?;
    let start = Instant::now();
    let e = Evaluator::default().evaluate(&g);
    let elapsed = start.elapsed();
    let width = g.nodes().iter().map(|n| n.name.len()).max().unwrap_or(0).max(7);
    println!("{:width$}  {:>16}  hash", "feature", "volume");
    for (node, r) in g.nodes().iter().zip(&e.results) {
        match r {
            Ok(v) => match (v.body(), v.flat()) {
                (Some(b), _) => println!("{:width$}  {:>16.6}  {}", node.name, b.volume(), hex8(v.hash())),
                (_, Some(f)) => println!("{:width$}  {:>16}  {}", node.name, format!("flat {:.1}×{:.1}", f.size.x, f.size.y), hex8(v.hash())),
                _ if matches!(v.as_ref(), Value::FeatureGroup | Value::EdgeGroup(_)) => {
                    println!("{:width$}  {:>16}  {}", node.name, "group", hex8(v.hash()))
                }
                _ if matches!(v.as_ref(), Value::DrawingSheet(_)) => {
                    println!("{:width$}  {:>16}  {}", node.name, "sheet", hex8(v.hash()))
                }
                _ if v.plane().is_some() => println!("{:width$}  {:>16}  {}", node.name, "plane", hex8(v.hash())),
                _ => println!("{:width$}  {:>16}  {}", node.name, "sketch", hex8(v.hash())),
            },
            Err(err) => println!("{:width$}  FAILED: {err}", node.name),
        }
    }
    println!("computed {}, reused {}, {:.2} ms", e.computed, e.reused, elapsed.as_secs_f64() * 1e3);
    if let Some(path) = out {
        if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("step") || x.eq_ignore_ascii_case("stp")) {
            match mcadr_model::write_step(&g, &e, path, approximate)? {
                0 => println!("written {}", path.display()),
                n => println!("written {} ({n} faces approximated by B-splines: see {}.txt)", path.display(), path.display()),
            }
        } else {
            let bodies: Vec<&Body> = e.final_values(&g).into_iter().filter_map(Value::body).collect();
            write_mesh(&bodies, path)?;
        }
    }
    match e.results.iter().filter(|r| r.is_err()).count() {
        0 => Ok(()),
        n => Err(format!("{n} feature(s) failed")),
    }
}

fn pdf_args(args: &[String]) -> Result<(Vec<&str>, &Path, PdfOverrides), String> {
    let mut models = Vec::new();
    let mut output = None;
    let mut options = PdfOverrides::default();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--out" if output.is_none() => {
                output = Some(Path::new(args.next().filter(|s| !s.starts_with("--")).ok_or(USAGE)?));
            }
            "--monochrome" | "--color" => {
                if options.monochrome.replace(arg == "--monochrome").is_some() {
                    return Err("specify --monochrome or --color only once".into());
                }
            }
            "--thin-lines" | "--standard-lines" => {
                if options.thin_lines.replace(arg == "--thin-lines").is_some() {
                    return Err("specify --thin-lines or --standard-lines only once".into());
                }
            }
            flag if flag.starts_with("--") => return Err(USAGE.into()),
            model => models.push(model),
        }
    }
    if models.is_empty() {
        return Err(USAGE.into());
    }
    Ok((models, output.ok_or(USAGE)?, options))
}

fn cmd_pdf(args: &[String], level: Option<&str>) -> Result<(), String> {
    let (models, output, options) = pdf_args(args)?;
    let project = mcadr_model::workspace::project_root(Path::new(models[0]));
    mcadr_model::drawing::write_pdf_files(models.into_iter().map(Path::new), level, project.as_deref(), output, options)?;
    Ok(())
}

fn drawing_command(file: &str) -> Result<serde_json::Value, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
    let command: mcadr_model::drawing::DrawingCommand = serde_json::from_str(&text).map_err(|e| format!("{file}: {e}"))?;
    mcadr_model::drawing::run_drawing(&command)
}

fn cmd_drawing(args: &[String]) -> Result<(), String> {
    let [file] = args else { return Err(USAGE.into()) };
    let result = drawing_command(file)?;
    println!("{}", serde_json::to_string(&result).map_err(|e| e.to_string())?);
    Ok(())
}

fn extract_drawing_command(file: &str) -> Result<serde_json::Value, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
    let command: mcadr_model::drawing::ExtractDrawingCommand = serde_json::from_str(&text).map_err(|e| format!("{file}: {e}"))?;
    mcadr_model::drawing::run_extract_drawing(&command)
}

fn cmd_extract_drawing(args: &[String]) -> Result<(), String> {
    let [file] = args else { return Err(USAGE.into()) };
    let result = extract_drawing_command(file)?;
    println!("{}", serde_json::to_string(&result).map_err(|e| e.to_string())?);
    Ok(())
}

/// The flat blank of an unfold feature as DXF: the one named, or the model's only one.
fn cmd_dxf(args: &[String], level: Option<&str>) -> Result<(), String> {
    let approximate = args.last().is_some_and(|a| a == "--approximate");
    let args = if approximate { &args[..args.len() - 1] } else { args };
    let (model, out, feature) = match args {
        [m, o, out] if o == "--out" => (m, out, None),
        [m, o, out, f, name] if o == "--out" && f == "--feature" => (m, out, Some(name.as_str())),
        _ => return Err(USAGE.into()),
    };
    let g = load(Path::new(model), level)?;
    let e = Evaluator::default().evaluate(&g);
    let flats: Vec<_> = g
        .nodes()
        .iter()
        .zip(&e.results)
        .filter_map(|(n, r)| Some((n.name.as_str(), r.as_ref().ok()?.flat()?)))
        .filter(|(n, _)| feature.is_none_or(|f| f == *n))
        .collect();
    let (name, flat) = match flats[..] {
        [one] => one,
        [] => {
            // Fall back to exporting a sketch feature directly (e.g. a sketch with text + stencil bridges).
            let sketches: Vec<_> = g
                .nodes()
                .iter()
                .filter_map(|n| match &n.op {
                    mcadr_graph::Op::Sketch { sketch, .. } if feature.is_none_or(|f| f == n.name) => Some((n.name.as_str(), sketch)),
                    _ => None,
                })
                .collect();
            return match sketches[..] {
                [(sname, sketch)] => {
                    let params = g.parameters();
                    let resolved =
                        sketch.resolve(&|k| params.get(k).and_then(|v| v.value()).ok_or_else(|| mcadr_math::expr::ExprError::Unknown(k.into())))?;
                    let res = mcadr_model::write_sketch_dxf(&resolved, Path::new(out))?;
                    println!("{sname}: {} pieces ({} splines) → {out}", res.pieces, res.splines);
                    for w in &res.warnings {
                        eprintln!("warning: {w}");
                    }
                    Ok(())
                }
                [] => Err(feature.map_or_else(
                    || "the model has no unfold or sketch feature".into(),
                    |f| format!("`{f}` is not an unfold or sketch feature that succeeded"),
                )),
                _ => Err(format!("sketch features: {}; choose one with --feature", sketches.iter().map(|s| s.0).collect::<Vec<_>>().join(", "))),
            };
        }
        _ => return Err(format!("unfold features: {}; choose one with --feature", flats.iter().map(|f| f.0).collect::<Vec<_>>().join(", "))),
    };
    let polylines = mcadr_model::write_dxf(flat, Path::new(out), approximate)?;
    let [lines, arcs, circles] = flat.counts();
    println!("{name}: {:.3} × {:.3} mm, {lines} lines, {arcs} arcs, {circles} circles, {polylines} polylines → {out}", flat.size.x, flat.size.y);
    Ok(())
}

fn cmd_snapshot(args: &[String], level: Option<&str>) -> Result<(), String> {
    let [model, rest @ ..] = args else { return Err(USAGE.into()) };
    let (mut out, mut size, mut view) = (None, "1024x768", "iso");
    for pair in rest.chunks(2) {
        match pair {
            [flag, o] if flag == "--out" => out = Some(o),
            [flag, s] if flag == "--size" => size = s,
            [flag, v] if flag == "--view" => view = v,
            _ => return Err(USAGE.into()),
        }
    }
    let out = out.ok_or(USAGE)?;
    let (w, h) = parse_size(size)?;
    let g = load(Path::new(model), level)?;
    let e = Evaluator::default().evaluate(&g);
    let png = mcadr_view::capture::snapshot(&e.final_values(&g), view, w, h)?;
    std::fs::write(out, png).map_err(|e| format!("{out}: {e}"))?;
    println!("written {out} ({w}×{h})");
    Ok(())
}

fn parse_size(size: &str) -> Result<(u32, u32), String> {
    size.split_once('x')
        .and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
        .filter(|&(w, h)| w > 0 && h > 0)
        .ok_or_else(|| "--size takes WxH, e.g. 1024x768".into())
}

fn cmd_bench_view(args: &[String], level: Option<&str>) -> Result<(), String> {
    let [model, rest @ ..] = args else { return Err(USAGE.into()) };
    let mut g = load(Path::new(model), level)?;
    let (mut size, mut frames) = ("1600x900", 60);
    for pair in rest.chunks(2) {
        match pair {
            [flag, s] if flag == "--size" => size = s,
            [flag, n] if flag == "--frames" => frames = n.parse().map_err(|_| "--frames takes a whole number")?,
            [flag, kv] if flag == "--set" => {
                let (name, value) = kv.split_once('=').ok_or("--set takes name=value")?;
                let value = value.parse().map_or_else(|_| Num::Expr(value.into()), Num::Value);
                g.set_parameter(name, value).map_err(|e| e.to_string())?;
            }
            _ => return Err(USAGE.into()),
        }
    }
    let (w, h) = parse_size(size)?;
    let start = Instant::now();
    let e = Evaluator::default().evaluate(&g);
    let rebuild = start.elapsed();
    let start = Instant::now();
    let scene = mcadr_view::scene::Scene::new(&e.final_values(&g), &mut Default::default());
    let tessellation = start.elapsed();
    let (triangles, edges) = scene.bodies.iter().fold((0, 0), |(t, l), m| (t + m.triangles.len(), l + m.edges.len()));
    println!(
        "rebuild {:.0} ms, tessellation {:.0} ms: {triangles} triangles, {edges} edges",
        rebuild.as_secs_f64() * 1e3,
        tessellation.as_secs_f64() * 1e3
    );
    let start = Instant::now();
    let geometry = mcadr_view::scene::Geometry::new(&scene, scene.anchor());
    let vertices = geometry.triangles.vertices.len() as u64 / mcadr_view::scene::TRIANGLE_VERTEX;
    println!("GPU geometry {:.0} ms: {vertices} triangle vertices", start.elapsed().as_secs_f64() * 1e3);
    let (adapter, cases) = mcadr_view::capture::frame_times(&scene, geometry, w, h, frames)?;
    println!("{adapter}, {w}×{h}, median of {frames} frames:");
    for (case, ms) in cases {
        println!("  {case:<36} {ms:>8.2} ms");
    }
    Ok(())
}

fn write_mesh(bodies: &[&Body], path: &Path) -> Result<(), String> {
    let mut mesh = Mesh { positions: Vec::new(), triangles: Vec::new() };
    for b in bodies {
        let m = tessellate(b).map_err(|e| e.to_string())?;
        let base = mesh.positions.len() as u32;
        mesh.positions.extend(m.positions);
        mesh.triangles.extend(m.triangles.iter().map(|t| t.map(|i| i + base)));
    }
    let file = File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut w = BufWriter::new(file);
    let res = match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("stl") => export::write_stl(&mesh, &mut w),
        Some("obj") => export::write_obj(&mesh, &mut w),
        _ => return Err(format!("{}: use .step, .stl or .obj", path.display())),
    };
    res.map_err(|e| format!("{}: {e}", path.display()))?;
    println!("written {} ({} bodies, {} triangles)", path.display(), bodies.len(), mesh.triangles.len());
    Ok(())
}

/// Model files named by `args`; directories give their model files (`.mpt`, `.mam`, `.json`), sorted.
fn model_files(args: &[String]) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    for a in args {
        let p = PathBuf::from(a);
        if p.is_dir() {
            let rd = std::fs::read_dir(&p).map_err(|e| format!("{a}: {e}"))?;
            let mut found: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|f| mcadr_model::workspace::is_model_ext(f)).collect();
            found.sort();
            files.extend(found);
        } else {
            files.push(p);
        }
    }
    if files.is_empty() { Err(USAGE.into()) } else { Ok(files) }
}

fn cmd_determinism(args: &[String]) -> Result<(), String> {
    let mut failed = 0;
    for path in model_files(args)? {
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let doc = mcadr_model::parse_doc(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        // The root, and each level of parts and variants (D152).
        for (level, g) in doc.graphs() {
            let g = g.map_err(|e| format!("{}: {e}", path.display()))?;
            let g = doc.built(&g, level.as_deref(), mcadr_model::workspace::project_root(&path).as_deref());
            let shown = match &level {
                Some(l) => format!("{} [{l}]", path.display()),
                None => path.display().to_string(),
            };
            // Each result reduced to its hash or its error text.
            let run = |threads: usize| -> Result<Vec<Result<[u8; 32], String>>, String> {
                let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().map_err(|e| e.to_string())?;
                let e = pool.install(|| Evaluator::default().evaluate(&g));
                Ok(e.results.iter().map(|r| r.as_ref().map(|b| b.hash()).map_err(|e| e.to_string())).collect())
            };
            let one = run(1)?;
            let mut mismatch = Vec::new();
            for threads in [4, 16] {
                let other = run(threads)?;
                for ((node, a), b) in g.nodes().iter().zip(&one).zip(&other) {
                    if a != b {
                        mismatch.push(format!("{} (threads={threads})", node.name));
                    }
                }
            }
            if mismatch.is_empty() {
                println!("ok        {shown} ({} features)", g.nodes().len());
            } else {
                failed += 1;
                println!("MISMATCH  {shown}: {}", mismatch.join(", "));
            }
        }
    }
    if failed == 0 { Ok(()) } else { Err(format!("{failed} model(s) depend on thread count")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_overrides_are_independent_and_preserve_row_order() -> Result<(), String> {
        let args = ["b.json", "a.json", "--out", "pages.pdf"].map(String::from);
        let (models, path, defaults) = pdf_args(&args)?;
        assert_eq!(models, ["b.json", "a.json"]);
        assert_eq!(path, Path::new("pages.pdf"));
        assert_eq!((defaults.monochrome, defaults.thin_lines), (None, None));

        for (flag, mono, thin) in [
            ("--monochrome", Some(true), None),
            ("--color", Some(false), None),
            ("--thin-lines", None, Some(true)),
            ("--standard-lines", None, Some(false)),
        ] {
            let (_, _, options) = pdf_args(&["a.json", "--out", "a.pdf", flag].map(String::from))?;
            assert_eq!((options.monochrome, options.thin_lines), (mono, thin));
        }
        let args = ["--thin-lines", "b.json", "--color", "a.json", "--out", "pages.pdf"].map(String::from);
        let (models, _, options) = pdf_args(&args)?;
        assert_eq!(models, ["b.json", "a.json"]);
        assert_eq!((options.monochrome, options.thin_lines), (Some(false), Some(true)));
        Ok(())
    }

    #[test]
    fn pdf_rejects_conflicting_or_incomplete_options() {
        for pair in [["--color", "--monochrome"], ["--thin-lines", "--standard-lines"], ["--out", "b.pdf"]] {
            assert!(pdf_args(&["a.json", "--out", "a.pdf", pair[0], pair[1]].map(String::from)).is_err());
        }
        assert!(pdf_args(&["--monochrome", "--out", "a.pdf"].map(String::from)).is_err());
        assert!(pdf_args(&["a.json", "--out", "--thin-lines"].map(String::from)).is_err());
        assert!(pdf_args(&["a.json", "--unknown", "--out", "a.pdf"].map(String::from)).is_err());
    }

    #[test]
    fn drawing_command_uses_the_shared_handler() {
        let dir = std::env::temp_dir().join(format!("mcadr-cli-drawing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("standalone.drawing.json");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/standalone.drawing.json");
        std::fs::copy(&fixture, &path).unwrap();
        let params = dir.join("params.json");
        let pdf = dir.join("out.pdf");
        let text = serde_json::json!({
            "path": path,
            "edits": [{"op": "rename_sheet", "index": 0, "name": "main"}],
            "save": true,
            "pdf": pdf,
            "thin_lines": true
        })
        .to_string();
        std::fs::write(&params, text).unwrap();
        let result = drawing_command(params.to_str().unwrap()).unwrap();
        assert_eq!(result["saved"], serde_json::json!(true));
        assert_eq!(result["sheets"][0]["name"], serde_json::json!("main"));
        assert_eq!(result["pages"], serde_json::json!(1));
        assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF-"));
        assert!(cmd_drawing(&[params.display().to_string()]).is_ok());
        assert!(cmd_drawing(&[]).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn extract_drawing_command_uses_the_shared_handler() {
        let dir = std::env::temp_dir().join(format!("mcadr-cli-extract-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("Деталь.json");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/drawing-flange.json");
        std::fs::copy(&fixture, &source).unwrap();
        let original = std::fs::read(&source).unwrap();
        let params = dir.join("params.json");
        std::fs::write(&params, serde_json::json!({"path": source}).to_string()).unwrap();
        let result = extract_drawing_command(params.to_str().unwrap()).unwrap();
        assert_eq!(result["sheets"], serde_json::json!(1));
        assert_eq!(result["model"], serde_json::json!(dir.join("Деталь.mpt").display().to_string()));
        assert_eq!(result["drawing"], serde_json::json!(dir.join("Деталь.mdw").display().to_string()));
        assert!(dir.join("Деталь.mpt").is_file() && dir.join("Деталь.mdw").is_file());
        assert_eq!(std::fs::read(&source).unwrap(), original);
        assert!(extract_drawing_command(params.to_str().unwrap()).is_err(), "existing outputs must not be overwritten");
        let second = dir.join("Копия.json");
        std::fs::copy(&source, &second).unwrap();
        let params2 = dir.join("params2.json");
        std::fs::write(&params2, serde_json::json!({"path": second}).to_string()).unwrap();
        assert!(cmd_extract_drawing(&[params2.display().to_string()]).is_ok());
        assert!(cmd_extract_drawing(&[]).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
