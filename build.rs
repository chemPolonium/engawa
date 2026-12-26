//! Build-time embedding of `Engawa.ico` as a Windows resource into the
//! executable. The application then loads the icon by resource id through
//! `WindowConfig::icon_resource`, so the `.ico` file is not needed at runtime.

use std::path::PathBuf;
use std::process::Command;

fn windows_sdk_rc() -> Option<PathBuf> {
    let kits_root = std::env::var_os("ProgramFiles(x86)")
        .or_else(|| std::env::var_os("ProgramFiles"))
        .map(PathBuf::from)?
        .join("Windows Kits")
        .join("10")
        .join("bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(kits_root)
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_dir())
        .collect();
    versions.sort();
    for version in versions.into_iter().rev() {
        for arch in ["x64", "x86", "arm64"] {
            let candidate = version.join(arch).join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Engawa.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let icon = manifest_dir.join("Engawa.ico");
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let rc_file = out_dir.join("engawa-icon.rc");
    let res_file = out_dir.join("engawa-icon.res");
    let icon_escaped = icon.display().to_string().replace('\\', "\\\\");
    std::fs::write(&rc_file, format!("1 ICON \"{icon_escaped}\"\n"))
        .expect("write icon resource script");
    let rc = std::env::var_os("RC")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(windows_sdk_rc)
        .unwrap_or_else(|| PathBuf::from("rc.exe"));
    let status = Command::new(&rc)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status();
    match status {
        Ok(status) if status.success() => {
            println!("cargo:rustc-link-arg-bins={}", res_file.display());
        }
        Ok(status) => panic!("rc.exe failed with status {status}"),
        Err(err) => panic!("failed to launch rc.exe ({}): {err}", rc.display()),
    }
}
