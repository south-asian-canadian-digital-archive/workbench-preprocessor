//! Puts the name, version and description into the Windows exe, so people and
//! security software can see what it is.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    // The target, not the host: build.rs itself always runs on the host.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new().compile().expect("can't add the version info to the exe");
    }
}
