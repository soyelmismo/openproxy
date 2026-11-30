fn main() {
    openproxy_build_guards::verify_src_guards();
    println!("cargo:rerun-if-changed=c_src/onnx_bridge.c");
    println!("cargo:rerun-if-changed=c_src/onnx_bridge.h");
    println!("cargo:rerun-if-changed=c_src/worker_sandbox.c");
    println!("cargo:rerun-if-changed=c_src/onnxruntime_c_api.h");

    if std::env::var("CARGO_FEATURE_LAYA_ENGINE").is_ok() {
        cc::Build::new()
            .file("c_src/onnx_bridge.c")
            .file("c_src/worker_sandbox.c")
            .include("c_src")
            .opt_level(3)
            .warnings(false)
            .compile("onnx_bridge");

        let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
        if target_os == "linux" || target_os == "android" {
            println!("cargo:rustc-link-lib=dl");
        }
    }
}
