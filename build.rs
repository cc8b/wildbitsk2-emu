fn main() {
    #[cfg(feature = "midi")]
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap() == "macos" {
        cc::Build::new().file("src/audio/dls.c").compile("k2gm");
        println!("cargo:rustc-link-lib=framework=AudioToolbox");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
        println!("cargo:rerun-if-changed=src/audio/dls.c");
    } else {
        let flags = std::process::Command::new("pkg-config")
            .args(["--cflags-only-I", "--libs-only-L", "fluidsynth >= 2.2"])
            .output()
            .expect("pkg-config is required for MIDI");
        assert!(
            flags.status.success(),
            "Install FluidSynth development files for MIDI"
        );
        let mut c = cc::Build::new();
        for flag in String::from_utf8_lossy(&flags.stdout).split_whitespace() {
            if let Some(dir) = flag.strip_prefix("-I") {
                c.include(dir);
            } else if let Some(dir) = flag.strip_prefix("-L") {
                println!("cargo:rustc-link-search=native={dir}");
            }
        }
        c.file("src/audio/gm.c").compile("k2gm");
        println!("cargo:rustc-link-lib=fluidsynth");
        println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
        println!("cargo:rerun-if-changed=src/audio/gm.c");
    }

    #[cfg(feature = "opl3")]
    {
        let source = std::env::var_os("YMFM_SRC")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| "../../emulator/src/extern/ymfm/src".into());
        let mut cpp = cc::Build::new();
        cpp.cpp(true)
            .std("c++17")
            .warnings(false)
            .include(&source)
            .file("src/audio/opl.cpp");
        for file in ["ymfm_adpcm.cpp", "ymfm_pcm.cpp", "ymfm_opl.cpp"] {
            cpp.file(source.join(file));
        }
        cpp.compile("k2opl");
        println!("cargo:rerun-if-env-changed=YMFM_SRC");
        println!("cargo:rerun-if-changed=src/audio/opl.cpp");
        println!("cargo:rerun-if-changed={}", source.display());
    }
}
