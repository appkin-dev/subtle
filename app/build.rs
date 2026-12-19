fn main() {
    // The speech engine's Metal code asks which macOS it runs on (@available), which
    // clang answers from its own runtime, libclang_rt.osx.a. Rust links with
    // -nodefaultlibs, so that library is named here.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let out = std::process::Command::new("clang").arg("-print-file-name=libclang_rt.osx.a").output();
        match out {
            Ok(out) if std::path::Path::new(String::from_utf8_lossy(&out.stdout).trim()).is_file() => {
                println!("cargo:rustc-link-arg={}", String::from_utf8_lossy(&out.stdout).trim());
            }
            _ => panic!("clang does not say where libclang_rt.osx.a is: Xcode's command line tools are needed"),
        }
    }
    tauri_build::build()
}
