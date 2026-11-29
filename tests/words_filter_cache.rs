//! 词条页过滤结果的缓存（issue #21）。
//!
//! 一帧里「符合搜索词的词条」会被问 6 次：词条页自己的布局 / 页头 / 列表、
//! 焦点高亮（又一次布局 + 一次 len）、底栏提示。每次都是 O(词数) 的全量扫描
//! （鼠标点击另外再 +2 次），而事件循环每 100 ms 必重绘一次——CET-4 规模下这曾是
//! 整帧 10.9 ms 的来源，且 12 词的 fixture 只有 0.1 ms，既有用例一条都发现不了。
//!
//! 这组用例用一本大词库守住两件事：一帧最多算一次；键（搜索词 / 词表）变了
//! 必须重算，不能停在旧结果上。

mod common;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use typewords_tui::app::{Action, App, Screen};
use typewords_tui::domain::types::{Trans, Word};
use typewords_tui::domain::wordbook;

const WIDE: u16 = 120;
const TALL: u16 = 40;

fn press(app: &mut App, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn type_str(app: &mut App, text: &str) {
    for character in text.chars() {
        press(app, KeyCode::Char(character));
    }
}

/// 渲染一帧（与事件循环里 `terminal.draw` 同一条路径）。
fn render_frame(app: &App) {
    let _ = common::render_text(app, WIDE, TALL);
}

/// 用 `count` 个合成词条替换当前词典的词表。
///
/// fixture 只有 12 个词，一次全量过滤 0.1 ms，看不出「一帧算 6 次」；
/// 这里按 CET-4 的规模（2607 词）造词，词条本身也带上中文释义，
/// 与真实词库的「单词 + 释义」两条匹配路径一致。
fn replace_words(app: &mut App, count: usize) {
    let words: Vec<Word> = (0..count)
        .map(|index| Word {
            id: Some((index + 1).to_string()),
            word: format!("w{index:04}abcdef"),
            trans: vec![Trans {
                pos: "n.".to_string(),
                cn: format!("释义{index}"),
                frequency: None,
            }],
            ..Word::default()
        })
        .collect();
    let dict = app.boot.base.study_dict_mut().expect("当前词典");
    dict.length = count;
    dict.words = words;
    // 直接改词表绕过了 App 的失效入口（正常路径由词条页的增删改 / 排序调用
    // `App::touch_words`）。这里能成立是因为缓存此刻还没被查询过——真在
    // `open_words_page` 之后渲染过一帧，就得先让缓存失效再换词表。
    app.words_filter.clear();
}

/// 进词条管理页：词库页 `d` → 光标停在当前词典 → `w`。
fn open_words_page(app: &mut App) {
    press(app, KeyCode::Char('d'));
    assert_eq!(app.screen, Screen::DictPicker);
    press(app, KeyCode::Char('w'));
    assert_eq!(app.screen, Screen::Words);
}

/// 缓存必须与「按当前状态现算一遍」完全一致。
fn assert_cache_matches_a_fresh_scan(app: &App, step: &str) {
    let expected = app
        .boot
        .base
        .study_dict()
        .map(|dict| wordbook::filter_words(&dict.words, &app.words_filter))
        .unwrap_or_default();
    let actual = app.filtered_word_indices();
    assert_eq!(
        actual.as_ref(),
        expected.as_slice(),
        "{step}：过滤结果应随状态刷新，不能停在旧结果上"
    );
}

#[test]
fn one_frame_computes_the_word_filter_at_most_once() {
    let fixture = common::Fixture::new();
    let mut app = typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    open_words_page(&mut app);
    replace_words(&mut app, 2607);

    // 搜索框里打字（不渲染）：渲染 / 焦点 / 底栏的六处调用共用一次计算。
    press(&mut app, KeyCode::Char('/'));
    type_str(&mut app, "ab");
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.words_filter, "ab");

    let before = app.words_filter_computations();
    render_frame(&app);
    assert_eq!(
        app.words_filter_computations() - before,
        1,
        "一帧里过滤只该算一次（六处调用共用缓存）"
    );

    // 事件循环每 100 ms 都会重绘一次；没有状态变化就不该再算。
    let warmed = app.words_filter_computations();
    for _ in 0..3 {
        render_frame(&app);
    }
    assert_eq!(
        app.words_filter_computations(),
        warmed,
        "空闲重绘不该重算过滤"
    );

    // 搜索词变了要重算，且新结果立刻生效。
    press(&mut app, KeyCode::Char('/'));
    type_str(&mut app, "w0001");
    let before = app.words_filter_computations();
    render_frame(&app);
    assert_eq!(
        app.words_filter_computations() - before,
        1,
        "搜索词变了只该重算一次"
    );
    assert_eq!(app.filtered_word_indices().len(), 1, "应只匹配 w0001abcdef");
}

#[test]
fn the_filter_cache_follows_every_word_list_change() {
    let fixture = common::Fixture::new();
    let mut app = typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    open_words_page(&mut app);
    replace_words(&mut app, 60);

    // 搜索词
    press(&mut app, KeyCode::Char('/'));
    type_str(&mut app, "1");
    press(&mut app, KeyCode::Esc);
    assert_cache_matches_a_fresh_scan(&app, "输入搜索词后");
    assert!(!app.filtered_word_indices().is_empty(), "应有命中的词条");

    // 排序：词数不变、顺序变了（词数没变，缓存键只能靠词表版本发现）
    let ascending = app.filtered_word_indices().to_vec();
    press(&mut app, KeyCode::Char('o'));
    assert_cache_matches_a_fresh_scan(&app, "正序后");
    press(&mut app, KeyCode::Char('o'));
    assert_cache_matches_a_fresh_scan(&app, "倒序后");
    let descending = app.filtered_word_indices().to_vec();
    assert_ne!(
        ascending, descending,
        "倒序后命中顺序应当变过，否则这条用例测不到东西"
    );

    // 改词条：词数不变、内容变了——把命中的第一个词改成不命中搜索词的词，
    // 过滤结果必须立刻少一条。
    app.words_cursor = 0;
    press(&mut app, KeyCode::Enter);
    assert!(app.word_edit.is_some(), "应打开词条编辑弹层");
    for _ in 0..24 {
        app.apply_action(Action::WordsEditBackspace);
    }
    type_str(&mut app, "zzz");
    app.apply_action(Action::WordsEditSave);
    assert!(app.word_edit.is_none(), "保存后弹层应关闭");
    assert_cache_matches_a_fresh_scan(&app, "改词条后");

    // 新增
    press(&mut app, KeyCode::Char('a'));
    type_str(&mut app, "brandnew");
    app.apply_action(Action::WordsEditSave);
    assert_cache_matches_a_fresh_scan(&app, "新增词条后");

    // 删除
    press(&mut app, KeyCode::Char('d'));
    assert_cache_matches_a_fresh_scan(&app, "删除词条后");

    // 清空搜索词（搜索框重新聚焦会清掉它）
    press(&mut app, KeyCode::Char('/'));
    assert_cache_matches_a_fresh_scan(&app, "清空搜索词后");
    assert_eq!(
        app.filtered_word_indices().len(),
        app.boot
            .base
            .study_dict()
            .map(|dict| dict.words.len())
            .unwrap_or(0),
        "没有搜索词时应列出全部词条"
    );

    // 切词典：Esc 先退出搜索框、再回词库页，上移到「收藏」后进词条页。词典 id 是
    // 缓存键的一部分，换了一本就必须重算（这里从 60 词的 toy 换到空的内置词典）。
    press(&mut app, KeyCode::Esc);
    assert!(!app.words_search_focus, "第一次 Esc 应退出搜索框");
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.screen, Screen::DictPicker);
    while app.dict_cursor > 0 {
        press(&mut app, KeyCode::Up);
    }
    press(&mut app, KeyCode::Char('w'));
    assert_eq!(app.screen, Screen::Words);
    assert_eq!(
        app.boot.base.study_dict().map(|dict| dict.id.clone()),
        Some(typewords_tui::domain::constants::DICT_WORD_COLLECT.to_string()),
        "w 应把收藏设为词条页的数据源"
    );
    assert_cache_matches_a_fresh_scan(&app, "切词典后");
    assert!(app.filtered_word_indices().is_empty(), "收藏是空的");
}
