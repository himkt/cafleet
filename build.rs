use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    let schema_path = "spec/schema.sql";
    println!("cargo:rerun-if-changed={schema_path}");

    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by cargo");
    let manifest = Path::new(&manifest_dir);
    let schema = fs::read_to_string(manifest.join(schema_path))
        .unwrap_or_else(|error| panic!("cannot read {schema_path}: {error}"));
    assert!(!schema.trim().is_empty(), "{schema_path}: empty SQL");

    let assets = manifest.join("assets");
    let mut generated = String::new();
    emit_table(&mut generated, "SKILLS", &assets.join("skills"));
    emit_table(&mut generated, "PRESETS", &assets.join("presets"));
    emit_table(&mut generated, "EXTENSIONS", &assets.join("extensions"));

    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is set by cargo"));
    fs::write(out.join("embedded_data.rs"), generated)
        .expect("the generated embed tables are writable");
}

fn walk(root: &Path, dir: &Path, paths: &mut Vec<String>) {
    let entries =
        fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
        let name = entry.file_name();
        let name = name.to_str().expect("embedded file names are UTF-8");
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            walk(root, &path, paths);
        } else {
            let rel = path
                .strip_prefix(root)
                .expect("walked entries live under the root");
            paths.push(
                rel.to_str()
                    .expect("embedded paths are UTF-8")
                    .replace(std::path::MAIN_SEPARATOR, "/"),
            );
        }
    }
}

fn emit_table(out: &mut String, name: &str, root: &Path) {
    println!("cargo:rerun-if-changed={}", root.display());
    let root = root
        .canonicalize()
        .unwrap_or_else(|e| panic!("cannot resolve {}: {e}", root.display()));
    let mut paths = Vec::new();
    walk(&root, &root, &mut paths);
    paths.sort();
    assert!(
        !paths.is_empty(),
        "the {name} tree at {} is empty",
        root.display()
    );
    writeln!(out, "pub static {name}: &[(&str, &[u8])] = &[").expect("string writes succeed");
    for rel in &paths {
        let abs = root.join(rel).display().to_string();
        writeln!(out, "    ({rel:?}, include_bytes!({abs:?})),").expect("string writes succeed");
    }
    writeln!(out, "];").expect("string writes succeed");
}
