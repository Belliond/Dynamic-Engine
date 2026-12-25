fn main() {
    println!("cargo:rerun-if-changed=ui/app.slint");
    println!("cargo:rerun-if-changed=ui/library.slint");
    println!("cargo:rerun-if-changed=ui/island.slint");
    println!("cargo:rerun-if-changed=ui/clock.slint");
    println!("cargo:rerun-if-changed=ui/widgets.slint");
    println!("cargo:rerun-if-changed=assets/fonts/Quicksand-Bold.ttf");
    let config = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("compile ui/app.slint");
}
