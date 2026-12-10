use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=MPV_LIB_DIR");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    // Always embed portable relative rpaths so self-contained bundles find bundled libmpv first.
    if target_os == "macos" {
        println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path/../Frameworks");
        println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path/lib");
        println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path");
    } else if target_os == "linux" {
        println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN/lib");
        println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN");
    }

    if let Ok(lib_dir) = env::var("MPV_LIB_DIR") {
        println!("cargo:rustc-link-search=native={lib_dir}");
        println!("cargo:rustc-link-lib=mpv");
        if target_os == "macos" {
            println!("cargo:rustc-link-arg=-Wl,-rpath,{lib_dir}");
        }
        return;
    }

    if target_os == "windows" {
        let local_libs = PathBuf::from("libs").join("windows");
        if local_libs.exists() {
            println!("cargo:rustc-link-search=native={}", local_libs.display());
        }
        println!("cargo:rustc-link-lib=mpv");
        return;
    }

    // Try pkg-config first on macOS / Linux.
    if let Ok(lib) = pkg_config::Config::new().probe("mpv") {
        if target_os == "macos" {
            for path in &lib.link_paths {
                println!("cargo:rustc-link-arg=-Wl,-rpath,{}", path.display());
            }
        }
        return;
    }

    // Fallback search paths for Homebrew (Apple Silicon & Intel) and Linux.
    let candidates = [
        "/opt/homebrew/lib",
        "/usr/local/lib",
        "/usr/lib/x86_64-linux-gnu",
        "/usr/lib/aarch64-linux-gnu",
        "/usr/lib",
    ];

    for dir in candidates {
        let path = PathBuf::from(dir);
        let dylib = path.join("libmpv.dylib");
        let so = path.join("libmpv.so");
        if dylib.exists() || so.exists() {
            println!("cargo:rustc-link-search=native={dir}");
            println!("cargo:rustc-link-lib=mpv");
            if target_os == "macos" {
                println!("cargo:rustc-link-arg=-Wl,-rpath,{dir}");
            }
            return;
        }
    }

    println!("cargo:rustc-link-lib=mpv");
}
