use std::env;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Clap builds the full command tree on the main thread in debug builds.
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && env::var("PROFILE").as_deref() == Ok("debug")
    {
        println!("cargo:rustc-link-arg-bin=yi=/STACK:4194304");
    }
}
