//! Puts the icon into the exe. After a change to `assets/rpm.ico`: `rc /fo rpm.res rpm.rc` in `assets`.
//! Builds `rpm-hw.exe` (see `hw/Program.cs`) into `target/<profile>/rpm-hw`, next to rpm.exe.

use std::{env, path::PathBuf, process::Command};

fn main() {
    let root = env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rerun-if-changed=assets/rpm.res");
    println!("cargo:rustc-link-arg={root}/assets/rpm.res");
    for f in ["hw/Program.cs", "hw/rpm-hw.csproj"] {
        println!("cargo:rerun-if-changed={f}");
    }
    // OUT_DIR is target/<profile>/build/rpm-<hash>/out, or .../build/rpm/<hash>/out.
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let out = out_dir.ancestors().find(|p| p.ends_with("build")).unwrap().parent().unwrap().join("rpm-hw");
    let built = Command::new("dotnet")
        .args(["build", "hw/rpm-hw.csproj", "-c", "Release", "--nologo", "-v", "q", "-o"])
        .arg(&out)
        .status();
    match built {
        Ok(s) if s.success() => {}
        // rpm still builds and runs on the simulator; real hardware then reports rpm-hw.exe missing.
        other => println!("cargo:warning=rpm-hw.exe was not built ({other:?}); install the .NET SDK for hardware access"),
    }
}
