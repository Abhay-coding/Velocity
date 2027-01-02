fn main() {
    // The EXE is portable and often runs from Downloads. Libraries it needs at the start may only come from Windows
    // (LOAD_LIBRARY_SEARCH_SYSTEM32), not from files beside it. Other builds can need libraries of their toolchain.
    let setting = |name: &str| std::env::var(name).unwrap_or_default();
    // Not every toolchain lists crt-static among the features, so the flags themselves count.
    if setting("CARGO_ENCODED_RUSTFLAGS").contains("+crt-static") {
        let flag = if setting("CARGO_CFG_TARGET_ENV") == "msvc" { "/DEPENDENTLOADFLAG:0x800" } else { "-Wl,-Xlink=/dependentloadflag:0x800" };
        println!("cargo:rustc-link-arg-bins={flag}");
    }
    println!("cargo:rerun-if-env-changed=CARGO_ENCODED_RUSTFLAGS");
    println!("cargo:rerun-if-changed=assets/velocity.ico");
    println!("cargo:rerun-if-changed=assets/velocity.rc");
    embed_resource::compile("assets/velocity.rc", embed_resource::NONE)
        .manifest_required()
        .expect("Windows icon resource compilation failed");
}
