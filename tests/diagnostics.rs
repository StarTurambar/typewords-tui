//! 运行日志端到端：默认落点、--log / --no-log / --log-level、启动错误入日志。
//!
//! 日志是进程级全局状态，这个文件里的用例必须串行执行（同一个测试进程内
//! 并行跑会互相改掉当前日志文件）。

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::MutexGuard;

use typewords_tui::cli::{Cli, Command};
use typewords_tui::logging::Level;

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 在全局日志锁内执行 `f`。
fn with_serial<T>(f: impl FnOnce() -> T) -> T {
    let _guard = serial();
    f()
}

/// 串行执行会重设进程级 logger 的 `run`。
///
/// 日志用例必须串行（同一个测试进程内并行跑会互相改掉当前日志文件）。
/// 把取锁收进 helper 后，新增用例只要调 `run_serial` 就不会漏锁；直接调
/// `logging::init` 的用例用 `with_serial` 包住整段。
fn run_serial(cli: Cli) -> anyhow::Result<()> {
    with_serial(|| typewords_tui::run(cli))
}

fn log_files(home: &Path) -> Vec<PathBuf> {
    let dir = home.join("logs");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("tw-") && name.ends_with(".log"))
        })
        .collect();
    files.sort();
    files
}

fn only_log_text(home: &Path) -> String {
    let files = log_files(home);
    assert_eq!(files.len(), 1, "应恰好有一份日志文件: {files:?}");
    fs::read_to_string(&files[0]).expect("应能读取日志")
}

#[test]
fn successful_command_writes_log_with_startup_context() {
    let fixture = common::Fixture::new();
    let mut cli = fixture.cli();
    cli.command = Some(Command::Task);
    run_serial(cli).expect("task 应执行成功");

    let text = only_log_text(&fixture.home());
    assert!(text.contains("INFO"), "{text}");
    assert!(text.contains(&typewords_tui::version_line()), "{text}");
    assert!(
        text.contains(&format!("数据目录: {}", fixture.home().display())),
        "{text}"
    );
    assert!(text.contains("执行: task"), "{text}");
    assert!(text.contains("已获取数据目录锁"), "{text}");
    assert!(text.contains("进程退出: 正常"), "{text}");
}

#[test]
fn explicit_log_file_replaces_the_default_location() {
    let fixture = common::Fixture::new();
    let custom = fixture.root.path().join("custom-logs").join("my-tw.log");
    let mut cli = fixture.cli();
    cli.command = Some(Command::Task);
    cli.log = Some(custom.clone());
    run_serial(cli).expect("task 应执行成功");

    let text = fs::read_to_string(&custom).expect("--log 指定的文件应存在");
    assert!(text.contains("执行: task"), "{text}");
    assert!(
        !fixture.home().join("logs").exists(),
        "指定 --log 后不应再创建默认日志目录"
    );
}

#[test]
fn no_log_skips_logging_entirely() {
    let fixture = common::Fixture::new();
    let mut cli = fixture.cli();
    cli.command = Some(Command::Task);
    cli.no_log = true;
    run_serial(cli).expect("task 应执行成功");

    assert!(
        log_files(&fixture.home()).is_empty(),
        "--no-log 不应创建日志"
    );
    assert!(!fixture.home().join("logs").exists());
}

#[test]
fn log_level_error_filters_info_records() {
    let fixture = common::Fixture::new();
    let mut cli = fixture.cli();
    cli.command = Some(Command::Task);
    cli.log_level = Level::Error;
    run_serial(cli).expect("task 应执行成功");

    let text = only_log_text(&fixture.home());
    assert!(
        text.trim().is_empty(),
        "级别为 error 时成功的 task 不该写任何记录: {text:?}"
    );
}

#[test]
fn startup_error_is_logged_even_when_the_command_fails() {
    let fixture = common::Fixture::new();
    // 父进程先占住数据目录，子命令会在 dispatch 之前被拒绝；这条错误必须
    // 留在日志里（用户双击启动第二个实例时最常遇到）。
    let lock = fixture.paths().lock_home().expect("父进程应先拿到锁");
    let mut cli = fixture.cli();
    cli.command = Some(Command::Task);
    let err = run_serial(cli).expect_err("持锁期间必须报错");
    assert!(
        err.to_string().contains("另一个实例正在使用该数据目录"),
        "错误信息应指向数据目录锁: {err}"
    );
    drop(lock);

    let text = only_log_text(&fixture.home());
    assert!(text.contains("ERROR"), "启动错误必须写进日志: {text}");
    assert!(
        text.contains("另一个实例正在使用该数据目录"),
        "日志应包含错误原文: {text}"
    );
    assert!(text.contains("进程退出: 失败"), "{text}");
}

#[test]
fn doctor_reports_the_log_directory() {
    let fixture = common::Fixture::new();
    let mut out: Vec<u8> = Vec::new();
    typewords_tui::cli::doctor_to(&mut out, &fixture.paths()).expect("doctor 应成功");
    let text = String::from_utf8(out).unwrap();
    assert!(
        text.contains(&format!(
            "日志目录: {}",
            fixture.home().join("logs").display()
        )),
        "doctor 应打印日志目录: {text}"
    );
}
/// `tw task` 的预览顺序固定 42，这个种子也要进日志：否则「预览与会话
/// 顺序不同」没法从日志里解释，`--seed` 也没有可对照的值。
#[test]
fn task_preview_logs_the_fixed_seed() {
    let fixture = common::Fixture::new();
    let mut cli = fixture.cli();
    cli.command = Some(Command::Task);
    cli.seed = None;
    run_serial(cli).expect("task 应执行成功");

    let text = only_log_text(&fixture.home());
    assert!(
        text.contains("随机种子: 42"),
        "tw task 不传 --seed 时实际用的是 42，日志里应写出来: {text}"
    );
}

/// TUI 缺省随机种子：不落日志的话，帮助页「随机行为请附 --seed 值」
/// 根本没法执行——用户拿不到那个值。日志里的数字必须就是实际用的种子。
#[test]
fn tui_logs_the_random_seed_so_a_run_can_be_replayed() {
    with_serial(|| {
        let fixture = common::Fixture::new();
        let log = fixture.root.path().join("logs").join("seed.log");
        typewords_tui::logging::init(
            &fixture.home(),
            typewords_tui::logging::Options {
                file: Some(&log),
                level: Level::Info,
                disabled: false,
            },
        )
        .expect("日志应能初始化");
        let mut cli = fixture.cli();
        cli.seed = None;
        let app = typewords_tui::app::build_for_test(fixture.paths(), cli).expect("应能创建应用");
        typewords_tui::logging::disable();

        let text = fs::read_to_string(&log).expect("日志文件应存在");
        let line = text
            .lines()
            .find(|line| line.contains("随机种子: "))
            .unwrap_or_else(|| panic!("日志里应有随机种子: {text}"));
        let seed: u64 = line
            .split("随机种子: ")
            .nth(1)
            .and_then(|rest| rest.split('（').next())
            .expect("种子行应带数值")
            .trim()
            .parse()
            .expect("种子应是数字");
        assert_eq!(app.seed, seed, "日志里的种子必须就是本次运行实际用的种子");
    });
}
