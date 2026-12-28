fn main() {
    println!("cargo:rerun-if-changed=ui/app.slint");
    println!("cargo:rerun-if-changed=ui/library.slint");
    println!("cargo:rerun-if-changed=ui/island.slint");
    println!("cargo:rerun-if-changed=ui/glass_pill.slint");
    println!("cargo:rerun-if-changed=ui/clock.slint");
    println!("cargo:rerun-if-changed=ui/widgets.slint");
    println!("cargo:rerun-if-changed=ui/theme.slint");
    println!("cargo:rerun-if-changed=ui/components.slint");
    println!("cargo:rerun-if-changed=assets/fonts/Quicksand-Bold.ttf");
    println!("cargo:rerun-if-changed=assets/fonts/Inter-Regular.ttf");
    println!("cargo:rerun-if-changed=assets/fonts/Inter-Medium.ttf");
    println!("cargo:rerun-if-changed=assets/fonts/Inter-SemiBold.ttf");
    println!("cargo:rerun-if-changed=assets/fonts/JetBrainsMono-Regular.ttf");
    println!("cargo:rerun-if-changed=assets/logo.png");
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.manifest");
    if std::path::Path::new("assets/app.rc").exists() {
        // Compile the Win32 resource (app icon) with the MinGW windres available in PATH.
        let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
        let res_path = std::path::Path::new(&out_dir).join("app.res");
        let status = std::process::Command::new("windres")
            .args([
                "--target=pe-x86-64",
                "--output-format=coff",
                "--input",
                "assets/app.rc",
                "--output",
            ])
            .arg(&res_path)
            .status();
        match status {
            Ok(s) if s.success() => {
                println!("cargo:rustc-link-arg={}", res_path.display());
            }
            Ok(s) => panic!("windres failed: {s}"),
            Err(e) => println!("cargo:warning=windres unavailable, skipping icon resource: {e}"),
        }
    }
    let config = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("compile ui/app.slint");
}
