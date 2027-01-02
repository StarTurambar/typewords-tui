//! issue #63：学习计时按实际经过的毫秒数累计，不再每次 tick 固定记 1 秒。

mod common;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use typewords_tui::app;
use typewords_tui::domain::timer;
use typewords_tui::domain::types::WordPracticeMode;

fn press(app: &mut app::App, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn press_ctrl(app: &mut app::App, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::CONTROL));
}

fn start_article(app: &mut app::App) {
    app.open_articles();
    press(app, KeyCode::Enter);
    assert_eq!(app.screen, app::Screen::ArticlePractice, "应进入文章跟打页");
}

/// 三种非整秒步进：150ms、250ms、1100ms。
const NON_INTEGER_STEPS: [(i64, i64); 3] = [(150, 40), (250, 40), (1_100, 10)];

#[test]
fn word_practice_accumulates_actual_elapsed_for_non_integer_steps() {
    for (step, count) in NON_INTEGER_STEPS {
        let fixture = common::Fixture::new();
        let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
        app.start_practice();
        let base = timer::now_ms();
        app.on_tick(base);
        let aligned = app.stat.spend;
        for index in 1..=count {
            app.on_tick(base + index * step);
        }
        assert_eq!(
            app.stat.spend - aligned,
            step * count,
            "单词练习在 {step}ms 步进下应累计实际经过的 {}ms",
            step * count
        );
    }
}

#[test]
fn word_test_accumulates_actual_elapsed_for_non_integer_steps() {
    for (step, count) in NON_INTEGER_STEPS {
        let fixture = common::Fixture::new();
        let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
        app.boot.settings.word_practice_mode = WordPracticeMode::ShuffleWordsTest;
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, app::Screen::WordTest);
        let base = timer::now_ms();
        app.on_tick(base);
        let aligned = app.word_test_spend;
        for index in 1..=count {
            app.on_tick(base + index * step);
        }
        assert_eq!(
            app.word_test_spend - aligned,
            step * count,
            "单词测试在 {step}ms 步进下应累计实际经过的 {}ms",
            step * count
        );
    }
}

#[test]
fn article_practice_accumulates_actual_elapsed_for_non_integer_steps() {
    for (step, count) in NON_INTEGER_STEPS {
        let fixture = common::Fixture::new();
        let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
        start_article(&mut app);
        let base = timer::now_ms();
        app.on_tick(base);
        let aligned = app.article_practice.as_ref().expect("跟打状态").spend;
        for index in 1..=count {
            app.on_tick(base + index * step);
        }
        let spent = app.article_practice.as_ref().expect("跟打状态").spend;
        assert_eq!(
            spent - aligned,
            step * count,
            "文章跟打在 {step}ms 步进下应累计实际经过的 {}ms",
            step * count
        );
    }
}

/// 空闲自动暂停只累计到最后一次活动后的 3 分钟，空闲时间不计。
#[test]
fn idle_auto_pause_counts_only_the_active_part() {
    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.start_practice();
    let base = timer::now_ms();
    app.on_tick(base);
    app.last_activity = base;
    let aligned = app.stat.spend;

    app.on_tick(base + 60_000);
    assert_eq!(
        app.stat.spend - aligned,
        60_000,
        "空闲前应累计实际经过的 60 秒"
    );

    app.on_tick(base + 200_000);
    assert!(app.stat.timer_paused, "超过 3 分钟无操作应自动暂停");
    assert_eq!(app.stat.timer_pause_reason.as_deref(), Some("auto_idle"));
    assert_eq!(
        app.stat.spend - aligned,
        180_000,
        "空闲自动暂停只能累计到 3 分钟截止，空闲的时间不能计入"
    );

    app.on_tick(base + 300_000);
    assert_eq!(app.stat.spend - aligned, 180_000, "暂停后不再累计");
}

/// 手动暂停期间不累计；恢复后只从恢复时刻开始计。
#[test]
fn manual_pause_does_not_count_paused_time() {
    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.start_practice();
    let base = timer::now_ms();
    app.on_tick(base);
    app.last_activity = base;
    let aligned = app.stat.spend;

    app.on_tick(base + 2_000);
    assert_eq!(app.stat.spend - aligned, 2_000);

    // 暂停后模拟 30 秒空档：基准跟着推进，但 spend 不变。
    press_ctrl(&mut app, KeyCode::Char(','));
    assert!(app.stat.timer_paused, "Ctrl+, 应暂停计时");
    let paused_spend = app.stat.spend;
    app.on_tick(base + 32_000);
    assert_eq!(app.stat.spend, paused_spend, "暂停期间不能累计用时");

    // 恢复时把基准对齐到此刻，之后的经过时间才计入。
    let resume_before = timer::now_ms();
    press_ctrl(&mut app, KeyCode::Char(','));
    let resume_after = timer::now_ms();
    assert!(!app.stat.timer_paused, "再按一次应恢复计时");

    let target = base + 60_000;
    app.on_tick(target);
    let added = app.stat.spend - paused_spend;
    assert!(
        added >= target - resume_after && added <= target - resume_before,
        "恢复后只应累计恢复时刻到目标时刻的时长，实际 {added}ms"
    );
}

/// 从键入页进入整屏帮助再返回，看帮助的时间不能算进练习用时。
#[test]
fn help_page_time_is_not_counted_for_practice_and_article() {
    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.start_practice();
    let base = timer::now_ms();
    app.on_tick(base);
    app.last_activity = base;
    let before = app.stat.spend;
    press(&mut app, KeyCode::Char('?'));
    assert_eq!(app.screen, app::Screen::Help);
    app.on_tick(base + 600_000);
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.screen, app::Screen::Practice);
    let resume = timer::now_ms();
    app.on_tick(resume + 500);
    assert!(
        app.stat.spend - before <= 1_000,
        "帮助页期间不应计时，实际增加 {}ms",
        app.stat.spend - before
    );

    // 文章跟打页同理。
    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    start_article(&mut app);
    let base = timer::now_ms();
    app.on_tick(base);
    let before = app.article_practice.as_ref().expect("跟打状态").spend;
    press(&mut app, KeyCode::Char('?'));
    assert_eq!(app.screen, app::Screen::Help);
    app.on_tick(base + 600_000);
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.screen, app::Screen::ArticlePractice);
    let resume = timer::now_ms();
    app.on_tick(resume + 500);
    let after = app.article_practice.as_ref().expect("跟打状态").spend;
    assert!(
        after - before <= 1_000,
        "文章跟打页看帮助的时间不应计入，实际增加 {}ms",
        after - before
    );
}
