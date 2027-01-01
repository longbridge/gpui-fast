//! Build-script side of a release build for Windows started on another host.
//!
//! Upstream only takes shaders compiled earlier on Windows there
//! (`GPUI_SHADERS_DIR`). This compiles them during the build instead, with the
//! fxc-compatible compiler in `GPUI_FXC_PATH`, for example a script that runs
//! `fxc.exe` under Wine. `script/check-cross-shaders` covers it.

use std::{
    path::Path,
    process::{self, Command},
};

/// Compiles the release shaders into `out_dir`, or returns `false` with the
/// reason printed when `GPUI_FXC_PATH` names no compiler.
pub fn compile_shaders(out_dir: &Path) -> bool {
    let fxc_path = match std::env::var("GPUI_FXC_PATH") {
        // Absolute, because the compiler runs in another directory.
        Ok(path) => match std::path::absolute(&path) {
            Ok(absolute) if absolute.exists() => absolute,
            _ => {
                println!("cargo::error=GPUI_FXC_PATH is `{path}`, which does not exist");
                return false;
            }
        },
        Err(_) => {
            println!(
                "cargo::error=GPUI_FXC_PATH is not set. Set it to an fxc.exe-compatible compiler, \
                 for example a script that runs fxc.exe under Wine."
            );
            return false;
        }
    };
    let shader_path = crate::fast_rounded_clip_shader::generated_path("");

    for module in crate::SHADER_MODULES {
        for (entry_point_suffix, file_suffix) in crate::SHADER_STAGES {
            let entry_point = format!("{module}_{entry_point_suffix}");
            // fxc reads an argument that starts with `/` as an option, so it
            // runs in `out_dir` and gets file names instead of Unix paths.
            let output = Command::new(&fxc_path)
                .current_dir(out_dir)
                .args(["/nologo", "/T", &format!("{file_suffix}_4_1")])
                .args(["/E", &entry_point, "/O3", "/Fo"])
                .arg(crate::shader_object_name(module, file_suffix))
                .arg(&shader_path)
                .output();
            let error = match output {
                Ok(output) if output.status.success() => continue,
                Ok(output) => String::from_utf8_lossy(&output.stderr).replace('\n', " "),
                Err(error) => error.to_string(),
            };
            println!("cargo::error=Failed to compile {entry_point} with GPUI_FXC_PATH: {error}");
            process::exit(1);
        }
    }
    true
}
