fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    for key in ["TARGET", "PROFILE"] {
        println!(
            "cargo:rustc-env=YALIS_{key}={}",
            std::env::var(key).unwrap()
        );
    }
}
