//! The libraries for the Recycle Bin and for windows are loaded when they are needed, not at every
//! start.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        for arg in [
            "/DELAYLOAD:ole32.dll",
            "/DELAYLOAD:shell32.dll",
            "/DELAYLOAD:user32.dll",
            "delayimp.lib",
        ] {
            println!("cargo::rustc-link-arg={arg}");
        }
    }
}
