//! Datum viewer (M4): a window to look at a model and edit its parameters live, and headless
//! pictures of it for the CLI, MCP and tests.

mod actions;
mod app;
pub mod camera;
mod canvas;
pub mod capture;
mod constrain;
mod cube;
mod dims;
mod dock;
mod draw;
mod drawing;
mod fillet;
mod flat;
mod fonts;
mod i18n;
mod icons;
mod lesson_editor;
pub mod lessons;
pub mod log;
mod measure;
mod mirror;
mod number;
mod offset;
mod origin;
mod pattern;
mod polygon;
mod presets;
pub mod render;
mod rich_text_editor;
pub mod scene;
mod select;
mod settings;
mod sidebar;
mod sketch;
mod table;
mod table_designer;
mod templates;
mod trim;
mod turned;
mod update;
mod uses;

pub use app::run;
