//! `scripts/changelog.sh` 与 `scripts/check-unreleased.sh` 的退出码契约（issue #22 F7）。
//!
//! 发布 workflow 的 guard 靠退出码区分「`[Unreleased]` 已清空」与「小节被删掉」：
//! `changelog.sh` 负责取正文（1 = 小节为空、3 = 小节不存在、4 = 文件不存在、5 = 解析失败），
//! `check-unreleased.sh` 把它映射成 guard 的判定（0 = 可以发版、1 = 还有条目、2 = 缺小节）。
//! guard 的 YAML 分支改坏了，grep workflow 文本是测不出来的，所以这里直接跑真实脚本。
//!
//! 需要可用的 bash（Linux / macOS / Git for Windows）。拿不到 bash 时用例会打印一条说明
//! 并跳过：静默 0 个测试会让人以为覆盖到了。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

/// 脚本与临时文件都传正斜杠路径：Git Bash 上 `C:\...` 也能用，但正斜杠没有歧义。
fn forward_slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// 当前环境能不能跑 bash：Windows 上只认 MSYS / MinGW（Git for Windows）。
///
/// WSL 的 `C:\Windows\System32\bash.exe` 也能 `exit 0`，但它读不了 `C:/...` 路径，
/// 用例会在 127 上炸；受限沙箱里 Git Bash 可能连信号管道都建不起来，同样算不可用。
fn bash_available() -> bool {
    let output = Command::new("bash").arg("-c").arg("uname -s").output();
    let Ok(output) = output else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let name = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if cfg!(windows) {
        return name.starts_with("MINGW") || name.starts_with("MSYS");
    }
    !name.is_empty()
}

/// 拿不到 bash 时跳过用例；但 Linux / macOS 的 CI runner 必然自带 bash，这时直接失败——
/// 静默跳过会让「绿」看起来像覆盖到了。Windows 的 bash 来自 Git for Windows，PATH 解析
/// 不确定（System32 下的 WSL bash 可能先被找到），CI 上仍按跳过处理。
fn skip_without_bash(test_name: &str) -> bool {
    if bash_available() {
        return false;
    }
    assert!(
        !(cfg!(unix) && std::env::var_os("CI").is_some()),
        "{test_name}: CI 上找不到可用的 bash，脚本用例没有真正执行"
    );
    eprintln!("跳过 {test_name}：当前环境没有可用的 bash（脚本只依赖 bash 与 awk）");
    true
}

fn run(script: &str, version: Option<&str>, file: &Path) -> Output {
    let script_path = repo_root().join("scripts").join(script);
    let mut command = Command::new("bash");
    command.arg(forward_slashes(&script_path));
    if let Some(version) = version {
        command.arg(version);
    }
    command
        .arg("--file")
        .arg(forward_slashes(file))
        .output()
        .expect("应能运行 bash 脚本")
}

fn exit_code(output: &Output) -> i32 {
    output
        .status
        .code()
        .expect("脚本应正常退出（不被信号杀死）")
}

/// 写一份临时 CHANGELOG.md；返回 (目录, 路径)，目录要在用例结束前一直活着。
fn changelog(content: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("临时目录");
    let file = dir.path().join("CHANGELOG.md");
    fs::write(&file, content).expect("写临时 CHANGELOG.md");
    (dir, file)
}

const HEADER: &str = "# 变更日志\n\n";

#[test]
fn unreleased_with_entries_exits_zero_and_prints_them() {
    if skip_without_bash("unreleased_with_entries_exits_zero_and_prints_them") {
        return;
    }
    let (_dir, file) = changelog(&format!(
        "{HEADER}## [Unreleased]\n\n### 修复\n\n- 一条待归档的改动\n"
    ));
    let output = run("changelog.sh", Some("unreleased"), &file);
    assert_eq!(exit_code(&output), 0, "小节有条目时应成功");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("一条待归档的改动"),
        "stdout 应是该小节正文: {stdout}"
    );
}

#[test]
fn empty_unreleased_section_exits_one() {
    if skip_without_bash("empty_unreleased_section_exits_one") {
        return;
    }
    let (_dir, file) = changelog(&format!(
        "{HEADER}## [Unreleased]\n\n### 新增\n\n## [0.1.0] - 2026-01-01\n\n- 首发\n"
    ));
    let output = run("changelog.sh", Some("unreleased"), &file);
    assert_eq!(
        exit_code(&output),
        1,
        "小节存在但没有条目应返回 1（guard 据此判定「已清空」）"
    );
}

#[test]
fn missing_unreleased_section_exits_three() {
    if skip_without_bash("missing_unreleased_section_exits_three") {
        return;
    }
    let (_dir, file) = changelog(&format!("{HEADER}## [0.1.0] - 2026-01-01\n\n- 首发\n"));
    let output = run("changelog.sh", Some("unreleased"), &file);
    assert_eq!(
        exit_code(&output),
        3,
        "找不到小节应返回 3（与「小节为空」必须分开）"
    );
}

#[test]
fn missing_changelog_file_exits_four() {
    if skip_without_bash("missing_changelog_file_exits_four") {
        return;
    }
    let dir = tempfile::tempdir().expect("临时目录");
    let missing = dir.path().join("不存在.md");
    let output = run("changelog.sh", Some("unreleased"), &missing);
    assert_eq!(exit_code(&output), 4, "变更日志不存在应返回 4");
}

#[test]
fn check_unreleased_passes_when_the_section_is_cleared() {
    if skip_without_bash("check_unreleased_passes_when_the_section_is_cleared") {
        return;
    }
    let (_dir, file) = changelog(&format!(
        "{HEADER}## [Unreleased]\n\n### 新增\n\n## [0.1.0] - 2026-01-01\n\n- 首发\n"
    ));
    let output = run("check-unreleased.sh", None, &file);
    assert_eq!(exit_code(&output), 0, "已清空应放行");
}

#[test]
fn check_unreleased_fails_when_entries_remain() {
    if skip_without_bash("check_unreleased_fails_when_entries_remain") {
        return;
    }
    let (_dir, file) = changelog(&format!(
        "{HEADER}## [Unreleased]\n\n### 修复\n\n- 一条待归档的改动\n"
    ));
    let output = run("check-unreleased.sh", None, &file);
    assert_eq!(exit_code(&output), 1, "还有未归档条目应拦住发版");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("一条待归档的改动"),
        "失败原因应把未归档条目打出来: {stderr}"
    );
}

#[test]
fn check_unreleased_fails_when_the_section_is_missing() {
    if skip_without_bash("check_unreleased_fails_when_the_section_is_missing") {
        return;
    }
    let (_dir, file) = changelog(&format!("{HEADER}## [0.1.0] - 2026-01-01\n\n- 首发\n"));
    let output = run("check-unreleased.sh", None, &file);
    assert_eq!(
        exit_code(&output),
        2,
        "[Unreleased] 标题被删掉时不能当成「已清空」"
    );
}

#[test]
fn check_unreleased_fails_when_the_changelog_is_missing() {
    if skip_without_bash("check_unreleased_fails_when_the_changelog_is_missing") {
        return;
    }
    let dir = tempfile::tempdir().expect("临时目录");
    let missing = dir.path().join("不存在.md");
    let output = run("check-unreleased.sh", None, &missing);
    assert_eq!(
        exit_code(&output),
        3,
        "变更日志读不出来要单独报错，不能与「已清空」或「缺小节」混在一起"
    );
}
