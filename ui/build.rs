fn main() {
    slint_build::compile("ui/ui.slint").expect("Slint compilation failed");
    println!("cargo:rerun-if-changed=assets/velocity.ico");
    println!("cargo:rerun-if-changed=assets/velocity.rc");
    embed_resource::compile("assets/velocity.rc", embed_resource::NONE)
        .manifest_required()
        .expect("Windows icon resource compilation failed");
}
