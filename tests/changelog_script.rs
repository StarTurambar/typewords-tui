//! `scripts/changelog.sh` 的退出码契约（issue #22 F7）。
//!
//! 发布 workflow 的 `guard` 用退出码区分「`[Unreleased]` 已清空」（1）与「小节被删掉」（3）：
//! 契约一旦退化成「一律非零」，标题被整个删掉的 CHANGELOG 也能过 guard。脚本只依赖 bash
//! 与 awk，这里在 unix 上直接跑真实脚本钉住这几个退出码。
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

/// 用临时 CHANGELOG.md 跑一次脚本，返回 (退出码, stdout, stderr)。
fn run_changelog(content: &str, version: &str) -> (i32, String, String) {
    let dir = tempfile::tempdir().expect("临时目录");
    let file = dir.path().join("CHANGELOG.md");
    fs::write(&file, content).expect("写临时 CHANGELOG.md");
    let output = Command::new("bash")
        .arg(repo_root().join("scripts/changelog.sh"))
        .arg(version)
        .arg("--file")
        .arg(&file)
        .output()
        .expect("应能运行 bash scripts/changelog.sh");
    (
        output
            .status
            .code()
            .expect("脚本应正常退出（不被信号杀死）"),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

const HEADER: &str = "# 变更日志\n\n";

#[test]
fn unreleased_with_entries_exits_zero_and_prints_them() {
    let content = format!("{HEADER}## [Unreleased]\n\n### 修复\n\n- 一条待归档的改动\n");
    let (code, stdout, stderr) = run_changelog(&content, "unreleased");
    assert_eq!(code, 0, "小节有条目时应成功: {stderr}");
    assert!(
        stdout.contains("一条待归档的改动"),
        "stdout 应是该小节正文: {stdout}"
    );
}

#[test]
fn empty_unreleased_section_exits_one() {
    let content =
        format!("{HEADER}## [Unreleased]\n\n### 新增\n\n## [0.1.0] - 2026-01-01\n\n- 首发\n");
    let (code, _, stderr) = run_changelog(&content, "unreleased");
    assert_eq!(
        code, 1,
        "小节存在但没有条目应返回 1（guard 据此判定「已清空」）: {stderr}"
    );
}

#[test]
fn missing_unreleased_section_exits_three() {
    let content = format!("{HEADER}## [0.1.0] - 2026-01-01\n\n- 首发\n");
    let (code, _, stderr) = run_changelog(&content, "unreleased");
    assert_eq!(
        code, 3,
        "找不到小节应返回 3（guard 必须拦住，不能当成已清空）: {stderr}"
    );
}

#[test]
fn missing_changelog_file_exits_four() {
    let dir = tempfile::tempdir().expect("临时目录");
    let missing = dir.path().join("不存在.md");
    let output = Command::new("bash")
        .arg(repo_root().join("scripts/changelog.sh"))
        .arg("unreleased")
        .arg("--file")
        .arg(&missing)
        .output()
        .expect("应能运行 bash scripts/changelog.sh");
    assert_eq!(output.status.code(), Some(4), "变更日志不存在应返回 4");
}
