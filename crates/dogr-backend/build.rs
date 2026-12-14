fn main() {
    println!("cargo:rerun-if-changed=../../distribution/macos-Info.plist");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    // CFBundleVersion takes digits and periods only (Apple): a fork build `0.1.23-d5` is `0.1.23.5` there. Keep in
    // step with scripts/mac-bundle, which does the same for the bundle's own Info.plist.
    // TEST:tests/macos.rs[executable_has_bound_core_identity_and_usage_descriptions], tests/macos_distribution.rs
    let plist = include_str!("../../distribution/macos-Info.plist")
        .replace("@VERSION@", &version)
        .replace("@BUILD@", &version.replacen("-d", ".", 1));
    let path = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("Info.plist");
    std::fs::write(&path, plist).unwrap();
    // Separate arguments preserve paths containing spaces.
    for arg in ["-sectcreate", "__TEXT", "__info_plist"] {
        println!("cargo:rustc-link-arg-bin=dogr-backend=-Wl,{arg}");
    }
    println!("cargo:rustc-link-arg-bin=dogr-backend={}", path.display());
}
