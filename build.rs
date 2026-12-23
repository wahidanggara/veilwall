fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/veilwall.rc");
    // Windows only: restrict implicit DLL loading to System32 (blocks DLL planting from the
    // exe directory / current directory for the DLLs this exe links against).
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    let _ = embed_resource::compile("assets/veilwall.rc", embed_resource::NONE);
}
