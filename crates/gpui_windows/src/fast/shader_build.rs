//! Build-script side of the release shader compilation.
//!
//! A build script runs on the host, so `cfg(target_os)` and
//! `cfg(debug_assertions)` inside it describe the host and the build script's
//! own profile. Upstream gates the fxc step on them, so a release build for
//! Windows from Linux or macOS skipped it and then failed on the missing
//! `shaders_bytes.rs`. The decision is made on the target here instead.

/// Whether this build needs the shaders compiled ahead of time: a Windows
/// target without debug assertions (with them, the renderer compiles the HLSL
/// at run time).
///
/// Off a Windows host there is no Windows SDK to search, so fxc has to come
/// from `GPUI_FXC_PATH` (for example a script that runs `fxc.exe` under Wine
/// with the same arguments); the build stops here with that advice otherwise.
pub fn compiles_release_shaders() -> bool {
    println!("cargo:rerun-if-env-changed=GPUI_FXC_PATH");
    let target_is_windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let debug_assertions = std::env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_some();
    if !target_is_windows || debug_assertions {
        return false;
    }
    if !cfg!(windows) {
        let reason = match std::env::var("GPUI_FXC_PATH") {
            Ok(path) if std::path::Path::new(&path).exists() => return true,
            Ok(path) => format!("GPUI_FXC_PATH points to `{path}`, which does not exist"),
            Err(_) => "GPUI_FXC_PATH is not set".to_string(),
        };
        println!(
            "cargo::error=A release build for Windows compiles its HLSL shaders with fxc.exe, \
             and {reason}. On a non-Windows host, set GPUI_FXC_PATH to an fxc.exe-compatible \
             compiler (for example a script that runs fxc.exe under Wine), or build in debug, \
             which compiles the shaders at run time."
        );
        std::process::exit(1);
    }
    true
}
