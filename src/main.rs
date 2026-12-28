mod art;
mod chat;
mod hold;
mod kernels;
mod launch;
mod search;
mod session;
mod slide;
mod sources;
mod status;
#[cfg_attr(windows, path = "windows/mod.rs")]
#[cfg_attr(target_os = "linux", path = "linux/mod.rs")]
mod system;
mod terminal;
mod theme;
mod tui;
mod update;

use std::env;
use std::process::ExitCode;

use mimalloc::MiMalloc;

/// With the allocator of Windows the threads that read the logs wait for each other.
#[global_allocator]
static ALLOCATOR: MiMalloc = MiMalloc;

/// Gives free memory back to the system. The allocator keeps it for later, and after reading all
/// logs that is three times as much as the list needs.
fn give_memory_back() {
    unsafe extern "C" {
        /// <https://github.com/microsoft/mimalloc/blob/main/include/mimalloc.h>
        fn mi_collect(force: bool);
    }
    // SAFETY: it can be called at any time and from any thread, and touches only what is free.
    unsafe { mi_collect(true) };
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("spick: {message}");
            ExitCode::FAILURE
        }
    }
}

const USAGE: &str = "\
spick                 your chats
spick update          the newest version at once
spick update off      no new versions by themselves, \"on\" allows it again
spick --version       which version this is";

fn run() -> Result<(), String> {
    let mut args = env::args_os().skip(1).peekable();
    if args.next_if(|first| first == hold::ARGUMENT).is_some() {
        return hold::run(args);
    }
    if !kernels::supported() {
        return Err("this processor has no AVX2".to_owned());
    }
    let args: Vec<_> = args.map(|arg| arg.to_string_lossy().into_owned()).collect();
    let answer = match &*args.iter().map(String::as_str).collect::<Vec<_>>() {
        [] => return pick(),
        ["update"] => update::now()?,
        ["update", "on"] => update::set(true)?,
        ["update", "off"] => update::set(false)?,
        ["--version" | "-V"] => update::about(),
        ["--help" | "-h"] => USAGE.to_owned(),
        _ => return Err(format!("this is not known. What is known:\n{USAGE}")),
    };
    println!("{answer}");
    Ok(())
}

fn pick() -> Result<(), String> {
    #[cfg(windows)]
    system::ignore_ctrl_c();
    let roots = sources::Roots::from_env().ok_or("home folder not found")?;
    tui::run(roots).map_err(|e| format!("cannot use the terminal: {e}"))
}
