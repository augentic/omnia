//! The build-script environment: cargo's variables, the nested command, and
//! the sanitising that keeps outer host flags out of the wasm32 build.

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const WASM_TARGET: &str = "wasm32-wasip3";

pub fn var(name: &str) -> OsString {
    env::var_os(name).unwrap_or_else(|| panic!("`{name}` is set by cargo for build scripts"))
}

pub fn path_var(name: &str) -> PathBuf {
    PathBuf::from(var(name))
}

pub fn outer_target_is_wasm32() -> bool {
    env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32")
}

// The outer variables the build depends on that cargo does not fingerprint, so
// a change to one must rerun the script:
// - cargo names clippy through `RUSTC_WORKSPACE_WRAPPER`;
// - rust-analyzer's check sets `RA_RUSTC_WRAPPER`;
// - the nested build inherits `CARGO_BUILD_WARNINGS`.
pub const RERUN_VARS: [&str; 3] =
    ["RUSTC_WORKSPACE_WRAPPER", "RA_RUSTC_WRAPPER", "CARGO_BUILD_WARNINGS"];

pub fn outer_is_check_only() -> bool {
    check_only(|name| env::var_os(name))
}

fn check_only(var: impl Fn(&str) -> Option<OsString>) -> bool {
    let clippy = var("RUSTC_WORKSPACE_WRAPPER").is_some_and(|wrapper| {
        Path::new(&wrapper).file_stem().is_some_and(|stem| stem == "clippy-driver")
    });
    clippy || var("RA_RUSTC_WRAPPER").is_some()
}

// the one `RUSTFLAGS` setting the nested build inherits
pub fn denies_warnings(rustflags: Option<&str>) -> bool {
    rustflags.is_some_and(|flags| flags.contains("-Dwarnings") || flags.contains("-D warnings"))
}

// Cargo lays a build script's `OUT_DIR` out as
// `<target>/<profile>/build/<package>-<hash>/out` (layout v1) or
// `<target>/<profile>/build/<package>/<hash>/out` (layout v2), and the hash
// changes with the package version, the toolchain, and the build
// dependencies. Each change would leave the previous fixture tree behind,
// never reused and never removed. The nested build therefore goes to
// `<target>/wasm32-fixtures`, one directory shared by every outer
// configuration, with its own lock so it never waits on the outer build. An
// `OUT_DIR` of another shape falls back to `<out_dir>/fixtures`.
pub fn nested_dir(out_dir: &Path) -> PathBuf {
    // v1: `build` is two levels above `out`; v2 inserts `<package>/<hash>`.
    [2usize, 3]
        .into_iter()
        .find_map(|n| {
            out_dir
                .ancestors()
                .nth(n)
                .filter(|dir| dir.file_name().is_some_and(|name| name == "build"))
        })
        .and_then(|build| build.parent()?.parent())
        .map_or_else(|| out_dir.join("fixtures"), |target| target.join(NESTED_TARGET))
}

// a sibling of the outer profile directory
const NESTED_TARGET: &str = "wasm32-fixtures";

// The outer build's host compiler settings are stripped, so they do not leak
// into the wasm32 build. `KEPT_CARGO_VARS` and `sanitise` name the exceptions.
// The profile is named so a `build.profile` in a Cargo configuration file
// cannot move the guests out of the directory the builder reads.
pub fn nested_build(root: &Path, target_dir: &Path) -> Command {
    // Reuse the outer cargo to stay on its toolchain; read before sanitising.
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let deny_warnings = denies_warnings(env::var("RUSTFLAGS").ok().as_deref());

    let mut command = Command::new(cargo);
    command.current_dir(root).args([
        "build",
        "--locked",
        "--profile",
        "dev",
        "--target",
        WASM_TARGET,
    ]);
    sanitise(&mut command, env::vars_os().filter_map(|(key, _)| key.into_string().ok()));
    command.env("CARGO_TARGET_DIR", target_dir);
    // Wasmtime ignores guest DWARF unless asked for it; it would only inflate
    // the fixture tree and the components the suites load. Size-optimised
    // code is a third of the unoptimised bytes, and every suite pays the
    // JIT of each byte on each boot, so the guests compile for size.
    command.env("CARGO_PROFILE_DEV_DEBUG", "0");
    command.env("CARGO_PROFILE_DEV_OPT_LEVEL", "s");
    if deny_warnings {
        command.env("RUSTFLAGS", "-Dwarnings");
    }
    command
}

// Returns the variables removed. `RUSTC_WRAPPER` is kept so a compiler cache
// reaches the guests, except under `cargo miri`, which sets it to Miri.
fn sanitise(command: &mut Command, keys: impl IntoIterator<Item = String>) -> Vec<String> {
    let keys: Vec<String> = keys.into_iter().collect();
    let miri = keys.iter().any(|key| key == "CARGO_CFG_MIRI");
    let mut removed: Vec<String> = keys.into_iter().filter(|key| should_strip(key)).collect();

    let forced = STRIPPED_TOOLCHAIN_VARS.iter().chain(miri.then_some(&"RUSTC_WRAPPER"));
    for key in forced {
        if !removed.iter().any(|removed| removed == key) {
            removed.push((*key).to_owned());
        }
    }
    removed.sort();
    for key in &removed {
        command.env_remove(key);
    }
    removed
}

const KEPT_CARGO_VARS: [&str; 3] = ["CARGO_BUILD_WARNINGS", "CARGO_HOME", "CARGO_NET_OFFLINE"];
const STRIPPED_TOOLCHAIN_VARS: [&str; 4] =
    ["RUSTFLAGS", "RUSTDOCFLAGS", "RUSTC", "RUSTC_WORKSPACE_WRAPPER"];

fn should_strip(key: &str) -> bool {
    (key.starts_with("CARGO_") && !KEPT_CARGO_VARS.contains(&key))
        || STRIPPED_TOOLCHAIN_VARS.contains(&key)
}

#[cfg(test)]
mod tests {
    use super::*;

    // cargo's v1 and v2 layouts, default and redirected `target/`; a layout
    // that is not cargo's keeps the build under `OUT_DIR`
    #[test]
    fn nested_target() {
        assert_eq!(
            nested_dir(Path::new("/repo/target/debug/build/test-programs-0a1b/out")),
            Path::new("/repo/target/wasm32-fixtures")
        );
        assert_eq!(
            nested_dir(Path::new("/tmp/cache/cargo-target/release/build/probe-ff/out")),
            Path::new("/tmp/cache/cargo-target/wasm32-fixtures")
        );
        assert_eq!(
            nested_dir(Path::new("/repo/target/x86_64-unknown-linux-gnu/debug/build/p-1/out")),
            Path::new("/repo/target/x86_64-unknown-linux-gnu/wasm32-fixtures")
        );
        assert_eq!(
            nested_dir(Path::new("/repo/target/debug/build/test-programs/0a1b/out")),
            Path::new("/repo/target/wasm32-fixtures")
        );
        assert_eq!(
            nested_dir(Path::new("/tmp/cache/cargo-target/release/build/probe/ff/out")),
            Path::new("/tmp/cache/cargo-target/wasm32-fixtures")
        );
        assert_eq!(
            nested_dir(Path::new("/repo/target/x86_64-unknown-linux-gnu/debug/build/p/1/out")),
            Path::new("/repo/target/x86_64-unknown-linux-gnu/wasm32-fixtures")
        );
        assert_eq!(nested_dir(Path::new("/elsewhere/out")), Path::new("/elsewhere/out/fixtures"));
        assert_eq!(
            nested_dir(Path::new("/repo/build/a/b/c/out")),
            Path::new("/repo/build/a/b/c/out/fixtures")
        );
    }

    #[test]
    fn sanitise_env() {
        let outer = [
            "CARGO_BUILD_WARNINGS",
            "CARGO_HOME",
            "CARGO_NET_OFFLINE",
            "CARGO_ENCODED_RUSTFLAGS",
            "CARGO_MANIFEST_DIR",
            "CARGO_CFG_TARGET_ARCH",
            "RUSTC_WRAPPER",
            "RUSTC_WORKSPACE_WRAPPER",
            "PATH",
            "HOME",
        ];
        let removed = sanitise(&mut Command::new("true"), outer.map(str::to_owned));
        assert_eq!(
            removed,
            [
                "CARGO_CFG_TARGET_ARCH",
                "CARGO_ENCODED_RUSTFLAGS",
                "CARGO_MANIFEST_DIR",
                "RUSTC",
                "RUSTC_WORKSPACE_WRAPPER",
                "RUSTDOCFLAGS",
                "RUSTFLAGS",
            ]
        );
    }

    #[test]
    fn nested_profile() {
        let command = nested_build(Path::new("."), Path::new("target"));
        let args: Vec<_> = command.get_args().collect();
        assert!(args.windows(2).any(|pair| pair == ["--profile", "dev"]), "{args:?}");
    }

    #[test]
    fn miri_wrapper() {
        let outer = ["CARGO_CFG_MIRI", "RUSTC_WRAPPER", "PATH"];
        let removed = sanitise(&mut Command::new("true"), outer.map(str::to_owned));
        assert_eq!(
            removed,
            [
                "CARGO_CFG_MIRI",
                "RUSTC",
                "RUSTC_WORKSPACE_WRAPPER",
                "RUSTC_WRAPPER",
                "RUSTDOCFLAGS",
                "RUSTFLAGS",
            ]
        );
    }

    // clippy and rust-analyzer check without running; a compiler cache builds
    #[test]
    fn check_invocations() {
        let outer = |set: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                set.iter().find(|(key, _)| *key == name).map(|(_, value)| OsString::from(value))
            }
        };
        assert!(check_only(outer(&[(
            "RUSTC_WORKSPACE_WRAPPER",
            "/home/me/.rustup/toolchains/stable/bin/clippy-driver"
        )])));
        assert!(check_only(outer(&[("RA_RUSTC_WRAPPER", "1")])));
        assert!(!check_only(outer(&[])));
        assert!(!check_only(outer(&[("RUSTC_WRAPPER", "/usr/local/bin/sccache")])));
        assert!(!check_only(outer(&[("RUSTC_WORKSPACE_WRAPPER", "/usr/local/bin/sccache")])));
    }
}
