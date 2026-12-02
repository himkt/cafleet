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

fn schema_marker(lines: &[&str], marker: &str) -> usize {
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
    index
}

fn level_two_heading(line: &str) -> bool {
    let line = line.trim_end_matches(['\n', '\r']);
    let heading = line.trim_start_matches(' ');
    line.len() - heading.len() <= 3
        && heading
            .strip_prefix("##")
            .is_some_and(|text| text.is_empty() || text.starts_with([' ', '\t']))
}

fn markdown_blank(line: &str) -> bool {
    line.trim_matches([' ', '\t', '\r', '\n']).is_empty()
}

fn fence_parts(line: &str, max_indent: usize) -> Option<(&str, &str)> {
    let text = line.trim_start_matches(' ');
    let marker = *text.as_bytes().first()?;
    if line.len() - text.len() > max_indent || !matches!(marker, b'`' | b'~') {
        return None;
    }
    let width = text.bytes().take_while(|byte| *byte == marker).count();
    (width >= 3).then(|| text.split_at(width))
}

fn opening_fence(line: &str) -> Option<(&str, usize)> {
    let (marker, suffix, indent) = if let Some((marker, suffix)) = fence_parts(line, 3) {
        (marker, suffix, 0)
    } else {
        let text = line.trim_start_matches(' ');
        if line.len() - text.len() > 3 {
            return None;
        }
        let (item, _) = text.split_once([' ', '\t'])?;
        let ordered = item.strip_suffix(['.', ')']).is_some_and(|digits| {
            (1..=9).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit())
        });
        if !ordered && !matches!(item, "-" | "+" | "*") {
            return None;
        }
        let content = text[item.len()..].trim_start_matches([' ', '\t']);
        if text.len() - item.len() - content.len() > 4 {
            return None;
        }
        let (marker, suffix) = fence_parts(content, 0)?;
        (marker, suffix, line.len() - content.len())
    };
    (marker.starts_with('~') || !suffix.contains('`')).then_some((marker, indent))
}

fn schema_sql(spec: &str) -> String {
    let lines: Vec<_> = spec.split_inclusive('\n').collect();
    let mut fence: Option<(&str, usize)> = None;
    let prose: Vec<_> = lines
        .iter()
        .map(|&line| {
            if let Some((open, indent)) = fence {
                let leading = line.bytes().take_while(|&byte| byte == b' ').count();
                if leading >= indent || markdown_blank(line) {
                    if fence_parts(line, indent + 3).is_some_and(|(marker, rest)| {
                        marker.starts_with(open) && markdown_blank(rest)
                    }) {
                        fence = None;
                    }
                    return "";
                }
                fence = None;
            }
            fence = opening_fence(line);
            if fence.is_none() { line } else { "" }
        })
        .collect();
    let start = schema_marker(&prose, "## 8. Database schema") + 1;
    let end = prose[start..]
        .iter()
        .position(|line| level_two_heading(line))
        .map_or(lines.len(), |offset| start + offset);
    let caption = start + schema_marker(&prose[start..end], "Exact schema DDL:") + 1;
    let semantics = caption + schema_marker(&prose[caption..end], "Column semantics:");
    let marked = &lines[caption..semantics];
    let [blank, opening, body @ ..] = marked else {
        panic!("SPEC.md §8 schema: incomplete opening delimiter");
    };
    assert!(
        markdown_blank(blank) && opening.lines().next() == Some("```sql"),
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
    assert!(
        body[end + 1..].iter().all(|line| markdown_blank(line)),
        "SPEC.md §8 schema: expected only blank lines between the closing fence and Column semantics:"
    );
    assert!(
        !body[..end].iter().any(|line| level_two_heading(line)),
        "SPEC.md §8 schema: section boundary inside SQL"
    );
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
