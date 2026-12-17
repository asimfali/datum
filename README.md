# MCADR

**English** | [Русский](README.ru.md)

**Multi-Core CAD in Rust** *(formerly Datum)*

An open-source parametric 3D CAD system built from scratch in Rust to use **every CPU core** while staying **bit-for-bit deterministic** — with native sheet metal, standalone engineering drawings, and an AI-agent command layer.

![MCADR — 3D sheet-metal housing with curved toroidal flange, cuts across bends, and a two-sheet standalone drawing](docs/images/drawing-en.png)

> **Status (v0.6.1):** MCADR is a working desktop CAD application (Windows, Linux, including Windows 7 x64) with a 3D/2D GUI, strong sheet-metal tools, standalone drawings, STEP/DXF/PDF export, and an MCP server. It is already useful for sheet-metal parts and flat patterns, while assemblies with mates and free-form NURBS are not there yet — see the honest comparison below.

---

## Visual showcase

### Nonlinear sheet-metal bends & cuts across bends
A curved S-contour path flange (convex and concave **toroidal** bends + cylindrical bend), straight flange, and through-holes cut directly across bend lines — with an associative flat pattern (`unfold`) and exact DXF export (zero polylines).

![Curved toroidal path flange, holes across bends, and associative flat pattern](docs/images/curved-flange.png)

### Formed louvers & rolled stiffening ribs
Library-based formed **louvers** (with blank pre-cuts in the flat pattern) and **rolled stiffening ribs** — alongside cuts across bends and live flat-pattern updates.

| Formed louvers + flat pattern | Rolled stiffening ribs + flat pattern |
|---|---|
| ![Formed louver stamps and flat pattern](docs/images/louvers.png) | ![Rolled stiffening ribs and flat pattern](docs/images/ribs.png) |

*All three showcase parts and both two-sheet drawings live in [`examples/`](examples): `showcase_housing.json`, `showcase_louvers.json`, `showcase_ribs.json`, `showcase_en.drawing.json`, `showcase_ru.drawing.json`.*

---

## What MCADR does today (v0.6.1)

- **Multi-core deterministic B-rep kernel in Rust:** parallel feature-graph evaluation, incremental rebuilds with early cutoff, parallel Booleans, and bit-identical output across 1/4/16 threads and between Linux and Windows.
- **Interactive desktop GUI (`egui` + `wgpu`):** dockable tabs (3D model, flat pattern, standalone drawing, library), live parameter editing, Russian and English UI, and interactive step-by-step lessons.
- **2D parametric sketches:** constraint solver, trim/extend, fillets/chamfers with presets, mirror, offset/midline, rectangular/circular/path patterns, 3D edge projections, stencil text for laser cutting.
- **Sheet metal:** contour sheet, straight flanges, **curved path flanges (toroidal bends)**, rolled shells & cones, pipe intersections, sheet-metal lofts (including round-to-rectangle transitions), **cuts directly across bends** from the flat pattern, **formed stamps** (louvers, dimples, tongues, embosses), **rolled stiffening ribs**, part variants, and exact flat-pattern DXF.
- **Standalone drawings (`*.drawing.json`):** infinite horizontal sheet canvas (views and flat pattern side by side), associative 3D↔2D highlighting, ESKD drafting rules with built-in **GOST 2.304 Type B** vector fonts, dimensions, tables, and vector PDF books. Drafting standards are stored as editable JSON templates.
- **Export:** STEP (AP242, exact analytic geometry), DXF (R2000), vector PDF, STL, OBJ.
- **AI-agent native (today):** open JSON feature graph and an MCP server (`datum mcp`) using the exact same command registry as the GUI and CLI (`execute`, `inspect`, `query_faces`, `query_edges`, `render`, metadata).

### What is not there yet

- **Assemblies with mates** — planned (connector-based sequential placement, no unstable global solver).
- **Free-form NURBS / surfacing** — not planned in the near term; the kernel focuses on exact analytic geometry.
- **Booleans on arbitrary curved surfaces** — planned (M10); currently unsupported combinations return an honest error.
- **Nonlinear FEM stamping** (thinning & springback) — planned (M9); geometric forming stamps already work.
- **STEP import** — planned as reference bodies for context/envelopes.
- **ISO/ASME drawing templates** — currently `ESKD` ships out of the box; standards are JSON data, so ISO/ASME templates can be added without touching the kernel.
- **In-window AI co-engineer panel** (named faces, two-way highlighting, reviewable change proposals) — planned; CLI/MCP works today.

---

## Why MCADR is built differently

Commercial CAD kernels were designed decades ago around mutable shared state and a linear feature list. MCADR starts from different invariants:

- **Every CPU core, not one thread.** Models are explicit dependency graphs (DAGs), not linear lists. Independent branches and heavy operations (like 10 000-hole Booleans) run in parallel across all cores.
- **Bit-for-bit determinism.** Parallel execution produces the exact same canonical body hash regardless of thread count (`1, 4, 16`) or OS (Linux / Windows).
- **Stable topology IDs (`TopoId`).** Faces, edges, and vertices are named by their origin (*"side face of extrusion X from sketch edge Y"*), not by an allocation counter. Early edits do not randomly break downstream references.
- **No modeling box ("1 km cube").** Decisions use exact geometric predicates (`robust`), not magic absolute distance tolerances. A 10 km site context and an M6 bolt can live in the same model.
- **Open JSON models, git-friendly.** Models and drawings are human-readable JSON graphs — easy to diff, review, version in Git, generate by script, or edit with an AI agent.
- **Honest failure.** Unsupported or degenerate geometry returns an explicit error instead of silently producing a broken solid.

---

## Honest comparison with other CAD systems

*Based on our hands-on experience (primarily Autodesk Inventor, AutoCAD, and FreeCAD) and public documentation. Corrections via issues or PRs are welcome.*

| Area | MCADR (v0.6.1) | Commercial CAD (Inventor, SolidWorks, etc.) | FreeCAD |
|---|---|---|---|
| **Multi-core rebuild** | **Full DAG + parallel Booleans**, deterministic across threads | Mostly sequential feature tree; some kernels parallelize isolated operations | Mostly single-threaded (OpenCASCADE) |
| **Determinism & Git diffs** | **Bit-identical** across cores/OS; plain JSON files | Proprietary binary formats; non-deterministic internals | Binary/ZIP archives; XML inside |
| **Topology stability** | **Origin-based `TopoId`** from day one | Mature heuristics, still breaks on major upstream edits | Improved in 1.0+, historically a known pain point |
| **Sheet metal** | **Strong & growing:** toroidal path flanges, cuts across bends, louvers, rolled ribs, exact DXF *(combining all three on one body — planned)* | **Very mature** overall, but cuts across bends and nonlinear flanges often need workarounds | Basic sheet-metal workbench (addon) |
| **Drawings & standards** | **Multi-sheet horizontal canvas**, ESKD + built-in GOST Type B font, JSON standards *(ISO/ASME templates — planned)* | **Very mature** (ISO, ASME, ESKD, GD&T, auto-BOM) | TechDraw works, slower on heavy models |
| **Assemblies & BOM** | **Not yet** *(planned)* | **Industry standard** | Available (Assembly workbenches) |
| **NURBS / surfacing** | **Not planned** near-term | **Industry standard** | Supported via OpenCASCADE |
| **AI-agent integration** | **Native** — same JSON command layer for GUI, CLI, and MCP *(in-window agent UI — planned)* | External COM/API plugins or cloud add-ins | Python scripting / community MCP wrappers |
| **License & footprint** | **MIT / Apache-2.0**, portable native binary, runs even on Win7 | Expensive commercial licenses, multi-GB installs | LGPL, free & open-source |

---

## Who MCADR is for today

- **Already useful today:** sheet-metal engineers prototyping bent parts, curved flanges, perforated panels, rolled shells, louvers, ribs, flat-pattern DXF for laser cutting, and ESKD drawings; developers and teams experimenting with deterministic, git-versioned, or AI-driven CAD workflows.
- **Too early for:** full multi-hundred-part mechanical assemblies with mates, complex free-form Class-A surfacing, or teams that require mature STEP-import round-trips today.

---

## Benchmarks (C1–C4)

Measured on Ryzen 5 3600 (WSL, 6 logical cores; 1 thread vs 6 threads):

| # | Claim | Result |
|---|---|---|
| **C1** | Feature-graph rebuild scales with cores | 1 000 independent bodies: **230 → 61 ms** (**×3.8**) |
| **C2** | Editing the end of a long history is instant | Last of 200 features: **0.14 ms** overhead |
| **C3** | Single Boolean speeds up internally | 10 000-hole plate: **1.55 → 0.50 s** (**×3.1**); 10⁶-triangle terrain + pit: **3.38 → 1.28 s** (**×2.6**); 10 000 holes in rolled sheet: **432 → 172 ms** (**×2.5**) |
| **C4** | Bit-identical across threads and OS | Identical canonical hashes at **1 / 4 / 16 threads** on **Linux and Windows** |

Coordinates `10⁷ m` from the origin (in mm) preserve full topology: no modeling box.

---

## Try it

Download a portable build for Windows (including Windows 7 x64) or Linux from [Releases](https://github.com/asimfali/datum/releases), unpack it anywhere, and launch the binary *(crate and binary rename from `datum` to `mcadr` is in progress)*. What to try first: [`TESTERS.md`](TESTERS.md) (in Russian).

From source:

```bash
cargo run --release -p datum-cli -- examples/showcase_housing.json   # open 3D + flat pattern in the GUI
cargo run --release -p datum-cli -- dxf examples/showcase_housing.json --out housing.dxf
cargo run --release -p datum-cli -- pdf examples/showcase_en.drawing.json --out housing.pdf
cargo run --release -p datum-cli -- build tests/models/drilled_plate.json --out part.step
```

Development & MCP server:

```bash
scripts/check.sh                          # fmt, clippy, tests, determinism check
cargo run --release -p datum-cli -- mcp   # JSON-RPC 2.0 MCP server on stdio
```

---

## Documentation & Roadmap

Design documents are maintained in Russian:

- [`VISION.md`](VISION.md) — how MCADR works with engineers, AI agents, and documentation
- [`ROADMAP.md`](ROADMAP.md) — development plan (next: assemblies, drawing sections, robust reference recovery, FEM stamping)
- [`ARCHITECTURE.md`](ARCHITECTURE.md) — kernel, DAG evaluator, command layer, and decision log
- [`PAINS.md`](PAINS.md) — real engineering pain points that drive priorities
- [`AGENTS.md`](AGENTS.md) — project rules (determinism, exact predicates, performance)

## Contributing

MCADR is developed in the open:
- **Engineering feedback** — tell us what slows you down in your daily CAD work.
- **Issues & PRs** — welcome when they follow the project invariants (determinism, exact predicates, no hidden tolerances; see [`AGENTS.md`](AGENTS.md)).
- **Stars** — help other engineers discover the project.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
