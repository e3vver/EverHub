use std::{path::PathBuf, process::Command};
fn main() {
    println!("cargo:rerun-if-changed=src/fonts/OFL.txt");
    println!("cargo:rerun-if-changed=EverHub.ico");
    println!("cargo:rerun-if-changed=icon.rc");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("icon.res");
    let base =
        PathBuf::from(std::env::var_os("ProgramFiles(x86)").unwrap()).join(r"Windows Kits\10\bin");
    let rc = std::fs::read_dir(base)
        .into_iter()
        .flatten()
        .flatten()
        .map(|d| d.path().join(r"x64\rc.exe"))
        .filter(|p| p.is_file())
        .max()
        .unwrap_or_else(|| "rc.exe".into());
    assert!(
        Command::new(rc)
            .args(["/nologo", "/fo"])
            .arg(&out)
            .arg("icon.rc")
            .status()
            .unwrap()
            .success()
    );
    println!("cargo:rustc-link-arg-bins={}", out.display());
}
