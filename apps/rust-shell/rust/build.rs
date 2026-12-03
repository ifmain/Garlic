fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let icon = std::path::Path::new("../../windows/runtime/assets/branding/garlic.ico").canonicalize().unwrap();
        println!("cargo:rerun-if-changed={}", icon.display());
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        std::fs::copy(icon, out.join("garlic.ico")).unwrap();
        std::fs::write(out.join("icon.rc"), "1 ICON \"garlic.ico\"").unwrap();
        let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
        let (tool, args, file): (&str, &[&str], &str) = if msvc {
            ("rc.exe", &["/fo", "icon.res", "icon.rc"], "icon.res")
        } else {
            ("x86_64-w64-mingw32-windres", &["-i", "icon.rc", "-o", "icon.o", "-O", "coff"], "icon.o")
        };
        assert!(std::process::Command::new(tool).current_dir(&out).args(args).status().unwrap().success());
        println!("cargo:rustc-link-arg-bin=GarlicDemo={}", out.join(file).display());
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-z,max-page-size=16384");
    }
}
