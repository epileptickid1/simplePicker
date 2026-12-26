mod bell;
mod kernels;
mod launch;
mod search;
mod session;
mod sources;
mod status;
mod theme;
mod trash;
mod tui;

use std::process::ExitCode;

use mimalloc::MiMalloc;

/// With the allocator of Windows the threads that read the logs wait for each other.
#[global_allocator]
static ALLOCATOR: MiMalloc = MiMalloc;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("spick: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    if !kernels::supported() {
        return Err("this processor has no AVX2".to_owned());
    }
    launch::ignore_ctrl_c();
    let roots = sources::Roots::from_env().ok_or("home folder not found")?;
    tui::run(roots).map_err(|e| format!("cannot use the terminal: {e}"))
}
