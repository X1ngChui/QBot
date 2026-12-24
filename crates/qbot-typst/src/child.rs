//! The drawing process: the source on standard input, the picture or the error on standard output.

use std::io::{Read, Write};
use std::process::ExitCode;

use qbot_tools::TypesetError;

use crate::draw::draw;

/// The argument that makes a program a drawing process. Not for people, so not in its usage text.
pub const COMMAND: &str = "render-typst";

/// How the process ends when standard output holds a [`TypesetError`] as JSON instead of a PNG.
pub(crate) const FAILED: u8 = 3;

/// The memory the process may write to (the program's own code does not count). The largest
/// pictures need well under half of it; a source that builds without end is stopped before the
/// machine runs short.
const MEMORY_BYTES: u64 = 512 * 1024 * 1024;

/// Processor time. The process that started this one kills it earlier (see `Renderer`); this holds
/// when that process died and nobody is left to do it.
const CPU_SECONDS: u64 = 30;

/// Do the work of a drawing process, and return how it ends.
pub fn child() -> ExitCode {
    if let Err(error) = limit() {
        eprintln!("cannot limit the drawing process: {error}");
        return ExitCode::FAILURE;
    }
    let mut source = String::new();
    if let Err(error) = std::io::stdin().read_to_string(&mut source) {
        eprintln!("cannot read the source: {error}");
        return ExitCode::FAILURE;
    }
    let (output, code) = match draw(&source) {
        Ok(png) => (png, ExitCode::SUCCESS),
        Err(error) => (failure(&error), ExitCode::from(FAILED)),
    };
    match std::io::stdout().write_all(&output) {
        Ok(()) => code,
        Err(_) => ExitCode::FAILURE,
    }
}

fn failure(error: &TypesetError) -> Vec<u8> {
    serde_json::to_vec(error).unwrap_or_default()
}

#[cfg(unix)]
fn limit() -> std::io::Result<()> {
    use rustix::process::{Resource, Rlimit, setrlimit};
    let set = |resource, most: u64| {
        setrlimit(
            resource,
            Rlimit {
                current: Some(most),
                maximum: Some(most),
            },
        )
    };
    set(Resource::Data, MEMORY_BYTES)?;
    set(Resource::Cpu, CPU_SECONDS)?;
    // A crash leaves no file behind.
    set(Resource::Core, 0)?;
    Ok(())
}

#[cfg(not(unix))]
fn limit() -> std::io::Result<()> {
    Ok(())
}
