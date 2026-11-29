//! 按日聚合的缓存（issue #24 P3-1）。
//!
//! 主页一帧问 2 次聚合（累计 + 本周），统计页一帧问 4 次（概览卡、有记录的日子、
//! 选中日明细、最近 14 天），每次都是把全部 `statistics` 记录遍历一遍做本地时区
//! 换算 + BTreeMap 插入：单次 0.456 ms（1500 条）/ 2.06 ms（5000 条），统计页整帧
//! 8.5 ms。fixture 的存档里一条统计都没有，既有用例一条都发现不了。
//!
//! 这组用例守住两件事：一帧最多算一次；统计追加 / 清空后必须重算，
//! 不能停在旧数字上。

mod common;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use typewords_tui::app::{App, Screen};
use typewords_tui::domain::types::Statistics;

const WIDE: u16 = 120;
const TALL: u16 = 40;

fn press(app: &mut App, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

/// 渲染一帧（与事件循环里 `terminal.draw` 同一条路径）。
fn render_frame(app: &App) {
    let _ = common::render_text(app, WIDE, TALL);
}

/// 往当前词典塞 `count` 条统计记录：从今天起每天一条，每条 1 分钟。
fn push_statistics(app: &mut App, count: usize) {
    let now = typewords_tui::domain::timer::now_ms();
    let dict = app.boot.base.study_dict_mut().expect("当前词典");
    for index in 0..count {
        dict.statistics.push(Statistics {
            start_date: now - index as i64 * 86_400_000,
            spend: 60_000,
            total: 10,
            new_words: 4,
            review: 6,
            wrong: 1,
            session_role: Some("single".to_string()),
            ..Statistics::default()
        });
    }
}

fn boot(fixture: &common::Fixture) -> App {
    typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap()
}

#[test]
fn one_frame_computes_the_daily_aggregate_at_most_once() {
    let fixture = common::Fixture::new();
    let mut app = boot(&fixture);
    push_statistics(&mut app, 400);
    app.refresh_stats();
    app.set_viewport(Rect::new(0, 0, WIDE, TALL));

    // 主页：累计与本周各问一次，共用一次计算。先追加一条统计让缓存失效，
    // 否则上面 refresh_stats 已经把它预热过了（那也是一次计算）。
    push_statistics(&mut app, 1);
    let before = app.stats_computations();
    render_frame(&app);
    assert_eq!(
        app.stats_computations() - before,
        1,
        "主页一帧的两次聚合应共用一次计算"
    );

    // 事件循环每 100 ms 都会重绘一次；没有状态变化就不该再算。
    let warmed = app.stats_computations();
    for _ in 0..3 {
        render_frame(&app);
    }
    assert_eq!(app.stats_computations(), warmed, "空闲重绘不该重算聚合");

    // 统计页：概览卡 + 有记录的日子 + 选中日明细 + 最近 14 天。
    press(&mut app, KeyCode::Char('t'));
    assert_eq!(app.screen, Screen::Stats);
    // 同样先让缓存失效：统计页一帧问四处，只该算一次。
    push_statistics(&mut app, 1);
    let before = app.stats_computations();
    render_frame(&app);
    assert_eq!(
        app.stats_computations() - before,
        1,
        "统计页一帧的四处聚合应共用一次计算"
    );

    // 换尺寸只重排正文，不该重新聚合（聚合只跟统计数据有关）。
    let warmed = app.stats_computations();
    app.set_viewport(Rect::new(0, 0, 100, 30));
    render_frame(&app);
    assert_eq!(app.stats_computations(), warmed, "改尺寸不该重算聚合");
}

#[test]
fn daily_aggregate_follows_statistics_changes() {
    let fixture = common::Fixture::new();
    let mut app = boot(&fixture);

    let empty = app.daily_aggregate();
    assert!(empty.all.is_empty(), "fixture 起始没有统计记录");
    assert_eq!(app.today_spend, 0);

    push_statistics(&mut app, 3);
    let filled = app.daily_aggregate();
    assert_eq!(filled.all.len(), 3, "追加统计后必须重算，不能停在旧结果上");
    assert_eq!(
        filled.all.values().map(|day| day.spend).sum::<i64>(),
        180_000
    );
    assert_eq!(filled.per_dict.len(), app.boot.base.word.book_list.len());

    // 主页的「今日」数字与统计页同源：refresh_stats 也必须看到新记录。
    app.refresh_stats();
    assert_eq!(app.today_spend, 60_000, "今日时长应随新增统计刷新");
    assert_eq!(app.today_new, 4);
    assert_eq!(app.today_review, 6);

    // 清除所有数据：整份 base 被换掉，缓存同样要跟着归零。
    app.clear_all_data();
    let cleared = app.daily_aggregate();
    assert!(cleared.all.is_empty(), "清除所有数据后聚合必须归零");
    assert_eq!(app.today_spend, 0);
}

/// 就地改一条已有统计，聚合也必须跟着变（issue #24 P3-1 的缓存键）。
///
/// 缓存键除了「每本词典的统计条数」，还混入了最后一条的全部字段——
/// 条数不变、内容变了的路径（将来真出现「改一条已有记录」时）不能让界面
/// 停在旧数字上。
#[test]
fn daily_aggregate_notices_an_in_place_edit_of_the_last_record() {
    let fixture = common::Fixture::new();
    let mut app = boot(&fixture);
    push_statistics(&mut app, 3);
    let total = |app: &App| {
        app.daily_aggregate()
            .all
            .values()
            .map(|day| day.spend)
            .sum::<i64>()
    };
    assert_eq!(total(&app), 180_000);

    let dict = app.boot.base.study_dict_mut().expect("当前词典");
    let last = dict.statistics.last_mut().expect("有统计记录");
    last.spend = 1_000;
    assert_eq!(
        total(&app),
        121_000,
        "就地改写最后一条的时长后，聚合必须重算"
    );

    // 计数类字段同理：只改 `total` 也要能失效。
    let counts = |app: &App| {
        app.daily_aggregate()
            .all
            .values()
            .map(|day| day.total)
            .sum::<usize>()
    };
    let before = counts(&app);
    let dict = app.boot.base.study_dict_mut().expect("当前词典");
    dict.statistics.last_mut().expect("有统计记录").total = 99;
    assert_ne!(counts(&app), before, "改最后一条的计数后，聚合同样必须重算");
}

/// 统计页正文的「便宜行数」必须与真的拼出来的行数一致（issue #24 P3-7）。
///
/// `body_scroll_state` 里有一条 `debug_assert_eq!` 校验这两份实现；这里在有真实
/// 统计记录的情况下把日历 / 按词典两种视图、有无选中日记录、多种终端尺寸都过一遍，
/// 让它有机会失败——两份实现一旦漂移，滚动条会点不到底或滚出一片空白。
#[test]
fn stats_body_line_count_matches_the_rendered_lines() {
    let fixture = common::Fixture::new();
    let mut app = boot(&fixture);
    push_statistics(&mut app, 40);
    app.refresh_stats();
    press(&mut app, KeyCode::Char('t'));
    assert_eq!(app.screen, Screen::Stats);

    let sizes = [(60u16, 20u16), (100, 30), (120, 40), (160, 50)];
    for (width, height) in sizes {
        app.set_viewport(Rect::new(0, 0, width, height));
        let area = Rect::new(0, 0, width, height);
        // 日历视图（选中日有记录）：渲染 + 命中检测 + 滚动上限都会问行数。
        let _ = common::render_text(&app, width, height);
        let _ = typewords_tui::ui::hit::targets(&app, area);
        let _ = typewords_tui::ui::stats::max_scroll(&app);

        // 翻到上个月：选中日没有记录，明细段少一行。
        press(&mut app, KeyCode::Char(','));
        let _ = common::render_text(&app, width, height);
        let _ = typewords_tui::ui::hit::targets(&app, area);
        press(&mut app, KeyCode::Char('.'));

        // 按词典视图：正文只有每本词典一行。
        press(&mut app, KeyCode::Char('v'));
        assert!(app.stats_by_dict);
        let _ = common::render_text(&app, width, height);
        let _ = typewords_tui::ui::hit::targets(&app, area);
        let _ = typewords_tui::ui::stats::max_scroll(&app);
        press(&mut app, KeyCode::Char('v'));
        assert!(!app.stats_by_dict);
    }
}
