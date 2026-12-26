pub mod attachment;
pub mod cli;
pub mod skills;

#[cfg(target_os = "macos")]
pub const VERSION: &str = match option_env!("YI_CODE_MAC_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};
#[cfg(windows)]
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
