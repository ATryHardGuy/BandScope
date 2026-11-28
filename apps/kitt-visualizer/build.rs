use std::env;
use std::path::PathBuf;

fn main() {
    // 1. Compile the Slint UI
    slint_build::compile("src/ui.slint").expect("Slint build failed");

    // 2. Embed the macOS Info.plist for microphone permissions
    #[cfg(target_os = "macos")]
    {
        let manifest_dir = env::var("CARGO_MANIFEST_DIR").unwrap();
        let plist_path = PathBuf::from(manifest_dir).join("Info.plist");
        
        println!("cargo:rustc-link-arg=-sectcreate");
        println!("cargo:rustc-link-arg=__TEXT");
        println!("cargo:rustc-link-arg=__info_plist");
        println!("cargo:rustc-link-arg={}", plist_path.display());
        
        println!("cargo:rerun-if-changed=Info.plist");
    }
}