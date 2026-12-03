//! Puts the icon into the exe. After a change to `assets/rpm.ico`: `rc /fo rpm.res rpm.rc` in `assets`.

fn main() {
    println!("cargo:rerun-if-changed=assets/rpm.res");
    println!("cargo:rustc-link-arg={}/assets/rpm.res", std::env::var("CARGO_MANIFEST_DIR").unwrap());
}
