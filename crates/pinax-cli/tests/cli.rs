use std::process::{Command, Output};

fn pinax(args: &[&str]) -> std::io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_pinax"))
        .args(args)
        .output()
}

#[test]
fn version_prints_name_and_version() -> std::io::Result<()> {
    let out = pinax(&["--version"])?;
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        text.trim_end(),
        concat!("pinax ", env!("CARGO_PKG_VERSION"))
    );
    Ok(())
}

#[test]
fn no_argument_is_a_usage_error() -> std::io::Result<()> {
    let out = pinax(&[])?;
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("usage:"));
    Ok(())
}

#[test]
fn unknown_or_extra_arguments_are_usage_errors() -> std::io::Result<()> {
    for args in [&["--nope"][..], &["--version", "extra"][..]] {
        assert_eq!(pinax(args)?.status.code(), Some(2), "{args:?}");
    }
    Ok(())
}
