use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=assets");
    println!("cargo:rerun-if-changed=SPEC.md");

    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by cargo");
    let assets = Path::new(&manifest_dir).join("assets");

    let mut generated = String::new();
    emit_table(&mut generated, "SKILLS", &assets.join("skills"));
    emit_table(&mut generated, "PRESETS", &assets.join("presets"));
    emit_table(&mut generated, "EXTENSIONS", &assets.join("extensions"));

    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is set by cargo"));
    fs::write(out.join("embedded_data.rs"), generated)
        .expect("the generated embed tables are writable");
    let spec = fs::read_to_string(Path::new(&manifest_dir).join("SPEC.md"))
        .expect("cannot read SPEC.md §8 database schema");
    fs::write(out.join("schema.sql"), schema_sql(&spec))
        .expect("cannot write schema.sql from SPEC.md §8");
}

fn after_schema_marker<'a>(lines: &'a [&'a str], marker: &str) -> &'a [&'a str] {
    let mut positions = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.lines().next() == Some(marker));
    let (index, _) = positions
        .next()
        .unwrap_or_else(|| panic!("SPEC.md §8 schema: missing {marker}"));
    assert!(
        positions.next().is_none(),
        "SPEC.md §8 schema: duplicate {marker}"
    );
    &lines[index + 1..]
}

fn schema_sql(spec: &str) -> String {
    let lines: Vec<_> = spec.split_inclusive('\n').collect();
    let section = after_schema_marker(&lines, "## 8. Database schema");
    let end = section
        .iter()
        .position(|line| line.starts_with("## "))
        .unwrap_or(section.len());
    let marked = after_schema_marker(&section[..end], "Exact schema DDL:");
    let [blank, opening, body @ ..] = marked else {
        panic!("SPEC.md §8 schema: incomplete opening delimiter");
    };
    assert!(
        blank.lines().next() == Some("") && opening.lines().next() == Some("```sql"),
        "SPEC.md §8 schema: expected a blank line and SQL opening fence after the caption"
    );
    let end = body
        .iter()
        .position(|line| line.trim_start().starts_with("```"))
        .expect("SPEC.md §8 schema: missing closing fence");
    assert!(
        body[end].lines().next() == Some("```"),
        "SPEC.md §8 schema: nested or malformed fence"
    );
    let mut prose = body[end + 1..].iter().map(|line| line.trim());
    while let Some(opening) = prose.find(|line| line.starts_with("```") || line.starts_with("~~~"))
    {
        let marker = opening.as_bytes()[0];
        let width = opening.bytes().take_while(|&byte| byte == marker).count();
        let closed =
            prose.any(|line| line.len() >= width && line.bytes().all(|byte| byte == marker));
        assert!(
            closed || opening != "```",
            "SPEC.md §8 schema: duplicate closing fence"
        );
    }
    let sql = body[..end].concat();
    assert!(!sql.trim().is_empty(), "SPEC.md §8 schema: empty SQL body");
    sql
}

/// Collect every file under `dir` as a `/`-separated path relative to `root`,
/// skipping hidden entries and interpreter caches.
fn walk(root: &Path, dir: &Path, paths: &mut Vec<String>) {
    let entries =
        fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
        let name = entry.file_name();
        let name = name.to_str().expect("embedded file names are UTF-8");
        if is_excluded(name) {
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

fn is_excluded(name: &str) -> bool {
    name.starts_with('.')
}

/// Emit `pub static <name>: &[(&str, &[u8])]` mapping each relative path to
/// its `include_bytes!` contents, sorted by path.
fn emit_table(out: &mut String, name: &str, root: &Path) {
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
