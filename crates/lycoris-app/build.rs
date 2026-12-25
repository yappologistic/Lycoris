//! Links the release binary with packed relative relocations (`DT_RELR`), which take about
//! 30 KB where the plain table takes 2.4 MB. The code and the hardening stay the same.
//!
//! Not every linker knows the option (gold refuses it), and glibc loads the result only from
//! 2.36 on. So a small program is linked the same way first and started: if either fails, the
//! binary is linked as usual. The binary then needs glibc 2.36, or a newer one if its own
//! symbols do. The trial is about this machine: a build here for an older system's libraries is
//! not noticed.

use std::{ffi::OsString, path::Path, process::Stdio};

/// The option, as the C compiler that rustc links with takes it.
const LINK_ARG: &str = "-Wl,-z,pack-relative-relocs";

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    // Only a release build is worth the probe, and only a program for this machine can run.
    let release = env("PROFILE").is_some_and(|profile| profile == "release");
    if release && env("HOST") == env("TARGET") && a_program_linked_this_way_starts() {
        println!("cargo::rustc-link-arg-bins={LINK_ARG}");
    }
}

/// Whether a program linked by the linker and flags of this build, plus [`LINK_ARG`], starts.
#[expect(
    clippy::disallowed_methods,
    reason = "a build script has no GitCommand; it runs the compiler cargo names"
)]
fn a_program_linked_this_way_starts() -> bool {
    let (Some(rustc), Some(out)) = (env("RUSTC"), env("OUT_DIR")) else {
        return false;
    };
    let source = Path::new(&out).join("probe.rs");
    let probe = Path::new(&out).join("probe");
    if std::fs::write(&source, "fn main() {}\n").is_err() {
        return false;
    }
    let mut compile = std::process::Command::new(rustc);
    compile.args(["--edition=2024", "--crate-type=bin"]);
    if let Some(linker) = env("RUSTC_LINKER") {
        let mut option = OsString::from("-Clinker=");
        option.push(linker);
        compile.arg(option);
    }
    if let Some(flags) = env("CARGO_ENCODED_RUSTFLAGS").and_then(|flags| flags.into_string().ok()) {
        compile.args(flags.split('\x1f').filter(|flag| !flag.is_empty()));
    }
    compile.arg(format!("-Clink-arg={LINK_ARG}"));
    compile.arg("-o").arg(&probe).arg(&source);
    // Both run in OUT_DIR: with coverage flags the program leaves a profile where it runs.
    succeeds(compile.current_dir(&out))
        && succeeds(std::process::Command::new(&probe).current_dir(&out))
}

/// Runs the command without showing its output, which is no error of this build.
fn succeeds(command: &mut std::process::Command) -> bool {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// A variable cargo sets for build scripts.
#[expect(
    clippy::disallowed_methods,
    reason = "cargo passes everything to build scripts through the environment"
)]
fn env(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}
