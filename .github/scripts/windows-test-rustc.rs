use std::{
    env, io,
    process::{self, Command},
};

fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let mut compiler = Command::new(args.next().expect("compiler path"));
    let args: Vec<_> = args.collect();
    compiler.args(&args);

    // Cargo applies the package profile to the library and its test targets.
    // Override its opt-level only for the test harness and integration tests.
    if matches!(
        env::var("CARGO_PKG_NAME").as_deref(),
        Ok("datum-math" | "datum-brep" | "datum-ops" | "datum-sketch")
    ) && args.iter().any(|arg| arg == "--test")
    {
        compiler.arg("-Copt-level=0");
    }

    process::exit(compiler.status()?.code().unwrap_or(1));
}
