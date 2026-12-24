//! The dependency tree of the workspace, as `Cargo.lock` holds it for every target.

const LOCKFILE: &str = include_str!("../../../../Cargo.lock");

fn packages() -> Vec<&'static str> {
    LOCKFILE
        .lines()
        .filter_map(|line| line.strip_prefix("name = \""))
        .filter_map(|rest| rest.strip_suffix('"'))
        .collect()
}

#[test]
fn tls_uses_ring_and_not_aws_lc() {
    let packages = packages();

    assert!(packages.contains(&"ring"), "{packages:?}");
    assert!(packages.contains(&"rustls"), "{packages:?}");
    for name in ["aws-lc-rs", "aws-lc-sys", "cmake"] {
        assert!(!packages.contains(&name), "{name} is in Cargo.lock");
    }
}

#[test]
fn certificates_are_not_checked_against_a_built_in_list() {
    let packages = packages();

    assert!(
        packages.contains(&"rustls-platform-verifier"),
        "{packages:?}"
    );
    assert!(
        !packages.contains(&"webpki-roots"),
        "webpki-roots is in Cargo.lock"
    );
}
