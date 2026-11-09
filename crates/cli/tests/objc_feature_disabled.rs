//! feature 关闭时 Objective-C 必须显式 unsupported，不能 panic 或返回空集成功。

#![cfg(not(feature = "tree-sitter-objc"))]

use assert_cmd::Command;

#[test]
fn objc_without_feature_is_explicitly_unsupported() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Main.m"),
        "@interface App : NSObject\n@end\n@implementation App\n@end\n",
    )
    .unwrap();
    let root = dir.path().to_string_lossy().to_string();
    let output = Command::cargo_bin("codelattice")
        .expect("codelattice binary")
        .args([
            "analyze",
            "--root",
            &root,
            "--language",
            "objc",
            "--profile",
            "symbols",
        ])
        .assert()
        .failure()
        .get_output()
        .clone();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("objc-unsupported") && stderr.contains("feature-disabled"),
        "feature-disabled must be explicit: {stderr}"
    );

    let symbols = Command::cargo_bin("codelattice")
        .expect("codelattice binary")
        .args([
            "symbols",
            "--root",
            &root,
            "--language",
            "objc",
            "--query",
            "App",
        ])
        .assert();
    let stdout = String::from_utf8_lossy(&symbols.get_output().stdout).to_string();
    assert!(
        stdout.contains("execution_failed") || stdout.contains("unsupported"),
        "symbols must not report a fake empty result: {stdout}"
    );
}
