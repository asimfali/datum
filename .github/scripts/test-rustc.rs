use std::{
    env, fs, io,
    path::PathBuf,
    process::{self, Command},
};

fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let rustc = args.next().expect("compiler path");
    let args: Vec<_> = args.collect();
    let mut command = Command::new(rustc);
    command.args(&args);
    if env::var("CARGO_PKG_NAME").as_deref() == Ok("datum-ops") && args.iter().any(|arg| arg == "--test") {
        let name = args.windows(2).find(|pair| pair[0] == "--crate-name").expect("crate name")[1].to_string_lossy();
        let baseline = args.iter().any(|arg| arg == "opt-level=1" || arg == "-Copt-level=1");
        if !baseline {
            return Err(io::Error::other(format!("unexpected opt-level for {name}")));
        }
        if env::var("DATUM_TEST_OPT_LEVEL").as_deref() == Ok("0") {
            command.arg("-Copt-level=0");
        }
        let markers = PathBuf::from(env::var_os("DATUM_TEST_TARGETS").expect("marker directory"));
        fs::write(markers.join(format!("{name}-{}", process::id())), [])?;
    }
    process::exit(command.status()?.code().unwrap_or(1));
}
