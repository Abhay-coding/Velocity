fn main() {
    println!("cargo:rerun-if-changed=translations");
    let config = slint_build::CompilerConfiguration::new().with_bundled_translations("translations");
    slint_build::compile_with_config("../ui/ui/ui.slint", config).expect("Slint compilation failed");
}
