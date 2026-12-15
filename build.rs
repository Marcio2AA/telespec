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
    // cross-compile a partir do Linux/macOS (cargo xwin): o `cfg(windows)` acima vale para quem
    // compila, não para o alvo; aqui o ícone vai por llvm-rc
    #[cfg(not(windows))]
    if os == "windows" {
        cross_resource();
    }
}

#[cfg(not(windows))]
fn cross_resource() {
    use std::{env, fs, path::PathBuf, process::Command};
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let ico = root.join("packaging/windows/telespec.ico");
    println!("cargo:rerun-if-changed={}", ico.display());
    let rc = out.join("telespec.rc");
    let res = out.join("telespec.res");
    fs::write(
        &rc,
        format!(
            "1 ICON \"{}\"\n\
             1 VERSIONINFO\nBEGIN\nBLOCK \"StringFileInfo\"\nBEGIN\nBLOCK \"041604B0\"\nBEGIN\n\
             VALUE \"ProductName\", \"TeleSpec\"\nVALUE \"FileDescription\", \"TeleSpec\"\n\
             END\nEND\nBLOCK \"VarFileInfo\"\nBEGIN\nVALUE \"Translation\", 0x0416, 0x04B0\nEND\nEND\n",
            ico.display().to_string().replace('\\', "/")
        ),
    )
    .unwrap();
    let ok = ["llvm-rc", "llvm-rc-20", "llvm-rc-19"].iter().any(|bin| {
        Command::new(bin)
            .arg("/FO")
            .arg(&res)
            .arg(&rc)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    });
    if ok {
        println!("cargo:rustc-link-arg-bins={}", res.display());
    } else {
        println!("cargo:warning=llvm-rc não encontrado: TeleSpec.exe fica sem ícone");
    }
}
