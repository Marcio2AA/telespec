fn main() {
    println!("cargo:rustc-link-lib=mpv");
    println!("cargo:rerun-if-env-changed=TELESPEC_MPV_LIB_DIR");
    // pasta com o libmpv para ligar (Windows: mpv.lib gerado da libmpv-2.dll)
    if let Ok(dir) = std::env::var("TELESPEC_MPV_LIB_DIR") {
        println!("cargo:rustc-link-search=native={dir}");
    }
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if os == "macos" {
        // Homebrew; o caminho para Contents/Frameworks quem grava é o dylibbundler (o dyld do
        // macOS 15 recusa o binário se o mesmo LC_RPATH aparecer duas vezes)
        for d in ["/opt/homebrew/lib", "/usr/local/lib"] {
            if std::path::Path::new(d).exists() {
                println!("cargo:rustc-link-search=native={d}");
            }
        }
    }
    #[cfg(windows)]
    {
        // ícone e versão do TeleSpec.exe
        let mut res = winresource::WindowsResource::new();
        res.set_icon("packaging/windows/telespec.ico");
        res.set("ProductName", "TeleSpec");
        res.set("FileDescription", "TeleSpec");
        let _ = res.compile();
    }
}
