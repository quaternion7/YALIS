use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=windows/app.manifest");
    println!("cargo:rerun-if-changed=windows/app.rc");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let manifest =
            PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("windows/app.manifest");
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
    } else {
        let object = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("desktop-manifest.o");
        let compiler = env::var_os("WINDRES").unwrap_or_else(|| "windres".into());
        println!("cargo:rerun-if-env-changed=WINDRES");
        let status = Command::new(compiler)
            .current_dir("windows")
            .args(["-i", "app.rc", "-O", "coff", "-o"])
            .arg(&object)
            .status()
            .expect("Run MinGW windres");
        assert!(status.success(), "Embed Windows common-controls manifest");
        println!("cargo:rustc-link-arg={}", object.display());
    }
}
