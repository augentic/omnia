//! The WIT gate over the tree as committed, and over a new version against a local registry.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[test]
fn tree() {
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .args(["check", test_programs::CONFIG_SEEDED])
        .output()
        .expect("xtask should run");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn breaking_patch() {
    // `0.1.1` of keyvalue drops `exists`, which the tree's `0.1.0` imports.
    // `0.1.1` of config adds a function the tree does not import.
    let (registry, config) = local_registry();
    seed(
        &registry.root,
        "keyvalue",
        "0.1.1",
        &edited(&registry.root, "wasi-keyvalue", "keyvalue.wit", drop_exists),
    );
    seed(
        &registry.root,
        "config",
        "0.1.1",
        &edited(&registry.root, "wasi-config", "config.wit", add_has),
    );
    let before = releases(&registry.root);

    let verify = xtask(&config, "verify");
    let err = String::from_utf8_lossy(&verify.stderr);
    assert!(!verify.status.success(), "{err}");
    assert!(err.contains("omnia:keyvalue"), "{err}");
    assert!(err.contains("0.1.1"), "{err}");
    assert!(!err.contains("omnia:config"), "{err}");

    let publish = xtask(&config, "publish");
    let err = String::from_utf8_lossy(&publish.stderr);
    assert!(!publish.status.success(), "{err}");
    assert!(err.contains("omnia:keyvalue"), "{err}");
    assert!(!err.contains("omnia:config"), "{err}");
    assert_eq!(releases(&registry.root), before, "publish wrote a release");
}

#[test]
fn additive_patch() {
    let (registry, config) = local_registry();
    seed(
        &registry.root,
        "config",
        "0.1.1",
        &edited(&registry.root, "wasi-config", "config.wit", add_has),
    );

    let publish = xtask(&config, "publish");
    assert!(publish.status.success(), "{}", String::from_utf8_lossy(&publish.stderr));

    let published = releases(&registry.root);
    for (name, version) in tree_packages() {
        assert!(
            published.iter().any(|release| release == &format!("{name}/{version}.wasm")),
            "missing {name}@{version} in {published:?}"
        );
    }
}

fn xtask(config: &Path, command: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_xtask"))
        .args([command, "--config"])
        .arg(config)
        .output()
        .expect("xtask should run")
}

fn local_registry() -> (wasm_pkg_client::local::LocalConfig, PathBuf) {
    let registry = wasm_pkg_client::local::LocalConfig::temp_dir().expect("temp registry");
    let config = registry.root.join("wkg-config.toml");
    let toml = format!(
        "[namespace_registries]\n\
         omnia = \"local\"\n\
         \n\
         [registry.\"local\"]\n\
         type = \"local\"\n\
         \n\
         [registry.\"local\".local]\n\
         root = '{}'\n",
        registry.root.display()
    );
    fs::write(&config, toml).expect("config should be written");
    (registry, config)
}

fn seed(root: &Path, package: &str, version: &str, wasm: &[u8]) {
    let dir = root.join("omnia").join(package);
    fs::create_dir_all(&dir).expect("package dir");
    fs::write(dir.join(format!("{version}.wasm")), wasm).expect("release should be written");
}

fn edited(root: &Path, krate: &str, file: &str, edit: fn(&str) -> String) -> Vec<u8> {
    let dir = root.join("edit").join(krate);
    copy_dir(&crate_wit(krate), &dir);
    let path = dir.join(file);
    let text = fs::read_to_string(&path).expect("wit should be read");
    let edited = edit(&text);
    assert_ne!(
        edited,
        fs::read_to_string(&path).expect("wit should be read"),
        "{file} was not edited"
    );
    fs::write(&path, edited).expect("wit should be written");
    encode(&dir)
}

fn drop_exists(text: &str) -> String {
    let versioned = text.replace("package omnia:keyvalue@0.1.0;", "package omnia:keyvalue@0.1.1;");
    let needle = "    /// Whether an entry is stored at `key`.\n    exists: async func(key: string) -> result<bool, error>;\n";
    assert!(versioned.contains(needle), "exists method not found");
    versioned.replacen(needle, "", 1)
}

fn add_has(text: &str) -> String {
    let versioned = text.replace("package omnia:config@0.1.0;", "package omnia:config@0.1.1;");
    let needle = "  get: async func(key: string) -> result<option<string>, error>;\n";
    assert!(versioned.contains(needle), "store.get not found");
    versioned.replacen(
        needle,
        "  get: async func(key: string) -> result<option<string>, error>;\n\n  /// Whether `key` is set.\n  has: async func(key: string) -> result<bool, error>;\n",
        1,
    )
}

fn encode(dir: &Path) -> Vec<u8> {
    let mut resolve = wit_parser::Resolve {
        all_features: true,
        ..wit_parser::Resolve::default()
    };
    let (id, _) = resolve.push_dir(dir).unwrap_or_else(|err| panic!("{}: {err}", dir.display()));
    wit_component::encode(&resolve, id, false).unwrap_or_else(|err| panic!("encode: {err}"))
}

fn crate_wit(krate: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates").join(krate).join("wit")
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("dir");
    for entry in fs::read_dir(from).expect("dir should be read") {
        let entry = entry.expect("entry");
        let dest = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), dest).expect("copy");
        }
    }
}

fn releases(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let omnia = root.join("omnia");
    if !omnia.is_dir() {
        return found;
    }
    for package in fs::read_dir(&omnia).expect("omnia dir") {
        let package = package.expect("package");
        if !package.file_type().expect("file type").is_dir() {
            continue;
        }
        for version in fs::read_dir(package.path()).expect("version dir") {
            let version = version.expect("version");
            if version.path().extension().is_some_and(|ext| ext == "wasm") {
                found.push(format!(
                    "{}/{}",
                    package.file_name().to_string_lossy(),
                    version.file_name().to_string_lossy()
                ));
            }
        }
    }
    found.sort();
    found
}

// each package the tree owns, with the version its `package` line names
fn tree_packages() -> Vec<(String, String)> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates");
    let mut names = Vec::new();
    for entry in fs::read_dir(&crates).expect("crates") {
        let entry = entry.expect("crate");
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with("wasi-") || name == "plugin") {
            continue;
        }
        let wit = entry.path().join("wit");
        if !wit.is_dir() {
            continue;
        }
        for file in fs::read_dir(&wit).expect("wit") {
            let file = file.expect("wit file");
            if file.path().extension() != Some("wit".as_ref()) {
                continue;
            }
            let text = fs::read_to_string(file.path()).expect("wit text");
            for line in text.lines() {
                let Some(rest) = line.trim().strip_prefix("package omnia:") else {
                    continue;
                };
                let (name, version) = rest.trim_end_matches(';').split_once('@').expect("version");
                names.push((name.to_owned(), version.to_owned()));
            }
        }
    }
    names.sort();
    names.dedup();
    for owned in ["types", "keyvalue", "config"] {
        assert!(names.iter().any(|(name, _)| name == owned), "{names:?}");
    }
    names
}
