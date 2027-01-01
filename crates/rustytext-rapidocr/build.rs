fn main() {
    // The prebuilt static ONNX Runtime library used by ort-sys on Windows
    // includes the DirectML provider and needs directml.lib at link time.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rustc-link-lib=directml");
    }
}
