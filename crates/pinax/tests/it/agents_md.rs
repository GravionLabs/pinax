//! The size of `AGENTS.md` and of its reference files. Every session of a coding agent reads them, so CI keeps them
//! small.

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::Path;

/// The most characters of an `AGENTS.md` or a reference file. It is not raised.
const LIMIT: usize = 8000;
const REFS: &str = "docs/agents-md-refs/";

/// What is wrong with the files, which are given by their path from the root of the repository, with `/`.
fn faults(files: &BTreeMap<String, String>) -> Vec<String> {
    let mut faults = Vec::new();
    for (path, text) in files {
        // A checkout on Windows may end lines with CRLF.
        let characters = text.replace("\r\n", "\n").chars().count();
        if characters <= LIMIT {
            continue;
        }
        let fix = if path.ends_with("AGENTS.md") {
            format!(
                "remove what the code or a check says, or move what only some tasks need to {REFS}<topic>.md"
            )
        } else {
            "split it by topic or remove what the code or a check says".to_owned()
        };
        faults.push(format!(
            "{path} has {characters} characters, at most {LIMIT}: {fix}"
        ));
    }
    for agents in files.keys() {
        let Some(dir) = agents.strip_suffix("AGENTS.md") else {
            continue;
        };
        let refs = format!("{dir}{REFS}");
        for path in files.keys().filter(|path| path.starts_with(&refs)) {
            let name = &path[dir.len()..];
            if !files[agents].lines().any(|line| names(line, name)) {
                faults.push(format!(
                    "{agents} does not say when to read {path}: add a line \"- Before <change>, read `{name}`.\""
                ));
            }
        }
    }
    faults
}

/// Whether the line names the file together with the condition for reading it.
fn names(line: &str, file: &str) -> bool {
    let lower = line.to_lowercase();
    lower.contains("before ")
        && lower.contains("read ")
        && line
            .split(|c: char| c.is_whitespace() || "`()[]<>\"'".contains(c))
            .any(|word| word.trim_end_matches(['.', ',', ';', ':']) == file)
}

/// Every `AGENTS.md` below `dir` and every Markdown file of a `docs/agents-md-refs/`. Hidden directories (other
/// worktrees) and those of builds and packages are left out.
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
            if !name.starts_with('.') && name != "target" && name != "node_modules" {
                read_files(root, &path, files)?;
            }
            continue;
        }
        let relative = path
            .strip_prefix(root)?
            .to_string_lossy()
            .replace('\\', "/");
        let markdown = path.extension().is_some_and(|extension| extension == "md");
        if name == "AGENTS.md" || (markdown && relative.contains(REFS)) {
            files.insert(relative, fs::read_to_string(&path)?);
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
fn agents_files_stay_small_and_name_their_references() -> Result<(), Box<dyn Error>> {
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
    let full = "é".repeat(LIMIT);
    let long = "é".repeat(LIMIT + 1);
    let named = "Before changing a, read `docs/agents-md-refs/a.md`.";

    assert_eq!(
        faults(&files(&[("AGENTS.md", &full)])),
        Vec::<String>::new()
    );
    assert_eq!(
        faults(&files(&[("AGENTS.md", &long)])),
        [
            "AGENTS.md has 8001 characters, at most 8000: remove what the code or a check says, or move what only \
          some tasks need to docs/agents-md-refs/<topic>.md"
        ]
    );
    let nested = faults(&files(&[("crates/a/AGENTS.md", &long)]));
    assert!(
        nested[0].starts_with("crates/a/AGENTS.md has 8001"),
        "{nested:?}"
    );
    assert_eq!(
        faults(&files(&[
            ("AGENTS.md", named),
            ("docs/agents-md-refs/a.md", &long)
        ])),
        [
            "docs/agents-md-refs/a.md has 8001 characters, at most 8000: split it by topic or remove what the code \
          or a check says"
        ]
    );
}

#[test]
fn a_line_end_of_windows_counts_as_one_character() {
    let text = "\r\n".repeat(LIMIT);

    assert_eq!(
        faults(&files(&[("AGENTS.md", &text)])),
        Vec::<String>::new()
    );
}

#[test]
fn a_reference_file_that_is_not_named_with_a_condition_is_a_fault() {
    const REF: &str = "docs/agents-md-refs/a.md";
    for agents in [
        "",
        "See `docs/agents-md-refs/a.md`.",
        "Before changing a, read `docs/agents-md-refs/b.md`.",
        "Before changing a, read `sub/docs/agents-md-refs/a.md`.",
    ] {
        assert_eq!(
            faults(&files(&[("AGENTS.md", agents), (REF, "a")])),
            [
                "AGENTS.md does not say when to read docs/agents-md-refs/a.md: add a line \"- Before <change>, \
              read `docs/agents-md-refs/a.md`.\""
            ],
            "{agents:?}"
        );
    }
    let linked = "- Before changing a, read [a](docs/agents-md-refs/a.md).";
    assert_eq!(
        faults(&files(&[("AGENTS.md", linked), (REF, "a")])),
        Vec::<String>::new()
    );
}

#[test]
fn a_nested_reference_file_is_named_by_the_agents_file_next_to_it() {
    let unnamed = faults(&files(&[
        ("AGENTS.md", ""),
        ("sub/AGENTS.md", ""),
        ("sub/docs/agents-md-refs/a.md", "a"),
    ]));

    assert_eq!(unnamed.len(), 1, "{unnamed:?}");
    assert!(
        unnamed[0].starts_with("sub/AGENTS.md does not say when to read sub/docs"),
        "{unnamed:?}"
    );
}
