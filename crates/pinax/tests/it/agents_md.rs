//! The size of every `AGENTS.md`. Sessions of coding agents read them, so CI keeps them small. There are no
//! reference files: `docs/agents-md-refs/` must not exist.

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::Path;

/// The most characters of the `AGENTS.md` of the root. It is not raised.
const ROOT_LIMIT: usize = 8000;
/// The most characters of the `AGENTS.md` of a folder.
const NESTED_LIMIT: usize = 2000;
const REFS: &str = "docs/agents-md-refs/";

/// What is wrong with the files, which are given by their path from the root of the repository, with `/`.
fn faults(files: &BTreeMap<String, String>) -> Vec<String> {
    let mut faults = Vec::new();
    for (path, text) in files {
        if path.starts_with(REFS) {
            faults.push(format!(
                "{path} is a reference file: delete it, a rule that must stay goes into the AGENTS.md of the folder \
                 it holds for"
            ));
            continue;
        }
        let limit = if path == "AGENTS.md" {
            ROOT_LIMIT
        } else {
            NESTED_LIMIT
        };
        // A checkout on Windows may end lines with CRLF.
        let characters = text.replace("\r\n", "\n").chars().count();
        if characters > limit {
            faults.push(format!(
                "{path} has {characters} characters, at most {limit}: remove what the code or a check says"
            ));
        }
    }
    faults
}

/// Every `AGENTS.md` below `dir` and every file of `docs/agents-md-refs/`. Hidden directories (other worktrees,
/// skills) and those of builds, packages and fixtures are left out.
fn read_files(
    root: &Path,
    dir: &Path,
    files: &mut BTreeMap<String, String>,
) -> Result<(), Box<dyn Error>> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_dir() {
            if !name.starts_with('.') && !["target", "node_modules", "fixtures"].contains(&&*name) {
                read_files(root, &path, files)?;
            }
            continue;
        }
        let relative = path
            .strip_prefix(root)?
            .to_string_lossy()
            .replace('\\', "/");
        if name == "AGENTS.md" {
            files.insert(relative, fs::read_to_string(&path)?);
        } else if relative.starts_with(REFS) {
            files.insert(relative, String::new());
        }
    }
    Ok(())
}

fn files(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    entries
        .iter()
        .map(|&(path, text)| (path.to_owned(), text.to_owned()))
        .collect()
}

#[test]
fn agents_files_stay_small_and_have_no_reference_files() -> Result<(), Box<dyn Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found = BTreeMap::new();
    read_files(&root, &root, &mut found)?;

    assert!(found.contains_key("AGENTS.md"), "{:?}", found.keys());
    let faults = faults(&found);
    assert!(faults.is_empty(), "\n{}", faults.join("\n"));
    Ok(())
}

#[test]
fn a_file_over_the_limit_is_a_fault() {
    let full = "é".repeat(ROOT_LIMIT);
    let long = "é".repeat(ROOT_LIMIT + 1);

    assert_eq!(
        faults(&files(&[("AGENTS.md", &full)])),
        Vec::<String>::new()
    );
    assert_eq!(
        faults(&files(&[("AGENTS.md", &long)])),
        ["AGENTS.md has 8001 characters, at most 8000: remove what the code or a check says"]
    );
}

#[test]
fn a_nested_file_has_the_smaller_limit() {
    let full = "é".repeat(NESTED_LIMIT);
    let long = "é".repeat(NESTED_LIMIT + 1);

    assert_eq!(
        faults(&files(&[("AGENTS.md", ""), ("crates/a/AGENTS.md", &full)])),
        Vec::<String>::new()
    );
    assert_eq!(
        faults(&files(&[("AGENTS.md", ""), ("crates/a/AGENTS.md", &long)])),
        [
            "crates/a/AGENTS.md has 2001 characters, at most 2000: remove what the code or a check says"
        ]
    );
}

#[test]
fn a_line_end_of_windows_counts_as_one_character() {
    let text = "\r\n".repeat(ROOT_LIMIT);

    assert_eq!(
        faults(&files(&[("AGENTS.md", &text)])),
        Vec::<String>::new()
    );
}

#[test]
fn a_reference_file_is_a_fault() {
    let found = faults(&files(&[
        ("AGENTS.md", ""),
        ("docs/agents-md-refs/a.md", ""),
    ]));

    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].starts_with("docs/agents-md-refs/a.md is a reference file: delete it"),
        "{found:?}"
    );
}
