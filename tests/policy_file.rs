//! Tests for loading `licheck.toml`. They use only the fixtures under
//! `tests/fixtures/policy/`.

use std::path::PathBuf;

use licheck::license::LicenseStatus;
use licheck::model::Ecosystem;
use licheck::policy::{Policy, PolicyError, Verdict};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/policy")
        .join(name)
}

#[test]
fn policy_file_is_loaded_and_used() {
    let policy = Policy::load(&fixture("with-file"))
        .expect("the policy file should be valid")
        .expect("the policy file should be found");
    let mit = LicenseStatus::Spdx {
        expression: "MIT".to_string(),
        notes: vec![],
    };
    assert_eq!(
        policy.judge(Ecosystem::Cargo, "any", "1.0.0", None, &mit),
        Verdict::Pass { exception: None }
    );
    assert!(matches!(
        policy.judge(
            Ecosystem::Cargo,
            "fx-reviewed",
            "1.0.0",
            None,
            &LicenseStatus::Missing
        ),
        Verdict::Pass { exception: Some(_) }
    ));
}

#[test]
fn no_policy_file_means_no_policy() {
    assert!(
        Policy::load(&fixture("without-file"))
            .expect("a missing file is not an error")
            .is_none()
    );
}

#[test]
fn invalid_policy_file_is_an_error_naming_the_file() {
    match Policy::load(&fixture("bad-file")) {
        Err(error @ PolicyError::Invalid { .. }) => {
            let message = error.to_string();
            assert!(message.contains("licheck.toml"), "message: {message}");
            assert!(message.contains("spelled \"MIT\""), "message: {message}");
        }
        other => panic!("expected Invalid, got {other:?}"),
    }
}
