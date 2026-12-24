fn main() {
    println!("cargo:rerun-if-changed=assets/velocity.ico");
    println!("cargo:rerun-if-changed=assets/velocity.rc");
    embed_resource::compile("assets/velocity.rc", embed_resource::NONE)
        .manifest_required()
        .expect("Windows icon resource compilation failed");
}
