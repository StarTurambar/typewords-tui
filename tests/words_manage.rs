//! 词条管理页：搜索、编辑、批量标记与自定义词典。

mod common;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn press(app: &mut typewords_tui::app::App, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn type_str(app: &mut typewords_tui::app::App, text: &str) {
    for character in text.chars() {
        press(app, KeyCode::Char(character));
    }
}

#[test]
fn words_screen_searches_and_edits_entries() {
    let fixture = common::Fixture::new();
    let mut app = typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap();

    // 从词库页进入词条管理
    press(&mut app, KeyCode::Char('d'));
    assert_eq!(app.screen, typewords_tui::app::Screen::DictPicker);
    press(&mut app, KeyCode::Char('w'));
    assert_eq!(app.screen, typewords_tui::app::Screen::Words);

    // 搜索
    press(&mut app, KeyCode::Char('/'));
    type_str(&mut app, "word03");
    let indices = app.filtered_word_indices();
    assert_eq!(indices.len(), 1, "应只匹配到一个词条");
    assert_eq!(
        app.boot
            .base
            .study_dict()
            .map(|dict| dict.words[indices[0]].word.clone()),
        Some("word03".to_string())
    );

    // 结束搜索（Esc 退出搜索框）后编辑该词条
    press(&mut app, KeyCode::Esc);
    assert!(!app.words_search_focus, "Esc 应退出搜索框");
    press(&mut app, KeyCode::Enter);
    assert!(app.word_edit.is_some(), "应打开词条编辑弹层");
    // 改单词字段：清空后输入新词
    for _ in 0..16 {
        app.apply_action(typewords_tui::app::Action::WordsEditBackspace);
    }
    type_str(&mut app, "renamed");
    app.apply_action(typewords_tui::app::Action::WordsEditSave);
    assert!(app.word_edit.is_none(), "保存后弹层应关闭");

    let dict = app.boot.base.study_dict().expect("当前词库");
    assert!(
        dict.words.iter().any(|word| word.word == "renamed"),
        "词条应被改名"
    );
}

#[test]
fn words_screen_adds_and_deletes_entries() {
    let fixture = common::Fixture::new();
    let mut app = typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Char('w'));
    assert_eq!(app.screen, typewords_tui::app::Screen::Words);

    let before = app
        .boot
        .base
        .study_dict()
        .map(|dict| dict.words.len())
        .unwrap_or(0);

    // 新增
    press(&mut app, KeyCode::Char('a'));
    assert!(app.word_edit.is_some(), "应打开新增弹层");
    type_str(&mut app, "brandnew");
    app.apply_action(typewords_tui::app::Action::WordsEditSave);
    let after_add = app
        .boot
        .base
        .study_dict()
        .map(|dict| dict.words.len())
        .unwrap_or(0);
    assert_eq!(after_add, before + 1, "应新增一个词条");

    // 删除第一个
    app.words_cursor = 0;
    press(&mut app, KeyCode::Char('d'));
    let after_delete = app
        .boot
        .base
        .study_dict()
        .map(|dict| dict.words.len())
        .unwrap_or(0);
    assert_eq!(after_delete, before, "应删除一个词条");
}

#[test]
fn words_screen_creates_a_custom_dictionary() {
    let fixture = common::Fixture::new();
    let mut app = typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Char('w'));
    assert_eq!(app.screen, typewords_tui::app::Screen::Words);

    press(&mut app, KeyCode::Char('n'));
    assert!(app.edit.is_some(), "应打开词典名称输入");
    type_str(&mut app, "我的收藏");
    app.apply_action(typewords_tui::app::Action::EditSave);
    assert!(app.edit.is_none(), "保存后输入弹层应关闭");

    // 新词典应登记到用户词库目录
    let catalog_file = fixture.home().join("list").join("word.json");
    let text = std::fs::read_to_string(&catalog_file).expect("用户词库目录");
    let entries: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    let entries = entries.as_array().expect("数组");
    assert!(
        entries
            .iter()
            .any(|entry| entry.get("name").and_then(|name| name.as_str()) == Some("我的收藏")),
        "新词典应登记在用户词库目录"
    );
    // 词条文件也应落盘
    let words_file = fixture
        .home()
        .join("dicts")
        .join("en")
        .join("word")
        .join("custom-1.json");
    assert!(words_file.is_file(), "新词典应有词条文件");
}

/// 自建词典的 `custom` 标记必须跟着存档走。
///
/// 存档落盘前会清掉「非自建、非系统」词典的词表
/// （`BaseState::shake_common_dict`）。标记丢了，自建词典的词表在下一次
/// 保存时就被清空，用户新建的词库内容全部消失。
#[test]
fn a_custom_dictionary_keeps_its_words_across_a_save() {
    let fixture = common::Fixture::new();
    let mut app = typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap();

    // 复制当前词典成自建词典（副本有词条，能看出词表有没有被清空）
    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Char('w'));
    press(&mut app, KeyCode::Char('c'));

    let dict = app.boot.base.study_dict().expect("当前词库");
    assert!(dict.custom, "复制出来的词典应带 custom 标记");
    assert!(!dict.words.is_empty(), "副本应带着词条");
    let name = dict.name.clone();

    // 存档 → 重载，词表不该被清空
    app.save_dict_now();
    let store = typewords_tui::store::FileStore::new(fixture.home()).unwrap();
    let loaded = store.load_dict();
    assert_eq!(loaded.status, typewords_tui::store::LoadStatus::Loaded);
    let saved = loaded
        .value
        .word
        .book_list
        .iter()
        .find(|dict| dict.name == name)
        .expect("存档里应有自建词典");
    assert!(saved.custom, "存档里的自建词典应保留 custom 标记");
    assert!(
        !saved.words.is_empty(),
        "自建词典的词表不应被清空，实际长度 {}",
        saved.words.len()
    );
}

#[test]
fn words_screen_marks_entries_in_bulk() {
    let fixture = common::Fixture::new();
    let mut app = typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Char('w'));
    assert_eq!(app.screen, typewords_tui::app::Screen::Words);

    // 勾选前两个
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(app.words_marked.len(), 2, "应勾选两个词条");

    // 标记为已掌握
    press(&mut app, KeyCode::Char('2'));
    let known = app.boot.base.known().expect("已掌握词典");
    assert_eq!(known.words.len(), 2, "两个词条应进入已掌握词典");
    assert!(app.words_marked.is_empty(), "标记后应清空勾选");
}

/// 批量标记「认识」要把词从错词本移除，并记一次 Good 评级。
///
/// 对齐上游 `onWordKnow`：用户已经认识这个词，它就不该继续留在错词本里；
/// 评级写进 FSRS 卡片，决定这个词下次什么时候复习。
#[test]
fn marking_words_as_known_clears_the_wrong_list_and_rates_them() {
    let fixture = common::Fixture::new();
    let mut app = typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Char('w'));

    // 先把第 0 个词条标成「不认识」，让它进错词本
    app.words_cursor = 0;
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Char('3'));
    let wrong = app.boot.base.wrong().expect("错词词典");
    assert_eq!(wrong.words.len(), 1, "应有一个错词");
    let wrong_word = wrong.words[0].word.clone();

    // 再勾选同一个词条并标记为「认识」
    app.words_cursor = 0;
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Char('1'));
    let wrong = app.boot.base.wrong().expect("错词词典");
    assert!(
        wrong.words.is_empty(),
        "标记「认识」后应从错词本移除，实际 {:?}",
        wrong.words.iter().map(|w| &w.word).collect::<Vec<_>>()
    );

    // 评级写进 FSRS 卡片
    let card = app
        .boot
        .base
        .fsrs_data
        .get(&wrong_word)
        .expect("应有一张 FSRS 卡片");
    assert!(card.reps > 0, "卡片应被评级过一次");
    assert!(card.stability > 0.0, "卡片应算出初始稳定性");
}

/// 编辑词条不应清空未被编辑的内容。
///
/// 例句、短语、近义词、词源、关联词、词性与 id 都不在弹层的编辑范围里，
/// 早期实现用 `..Default::default()` 重建整个词条，改一个词就把它们全丢了。
#[test]
fn editing_a_word_keeps_its_other_content() {
    let fixture = common::Fixture::new();
    let mut app = typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Char('w'));

    let before = app.boot.base.study_dict().expect("当前词库").words[0].clone();
    assert!(!before.sentences.is_empty(), "测试词条应有例句");
    assert!(!before.phrases.is_empty(), "测试词条应有短语");
    assert!(!before.synos.is_empty(), "测试词条应有近义词");
    assert!(!before.etymology.is_empty(), "测试词条应有词源");

    // 编辑第 0 个词条，只改音标
    app.words_cursor = 0;
    press(&mut app, KeyCode::Enter);
    assert!(app.word_edit.is_some(), "应打开词条编辑弹层");
    app.apply_action(typewords_tui::app::Action::WordsEditSave);

    let after = app.boot.base.study_dict().expect("当前词库").words[0].clone();
    assert_eq!(after.sentences, before.sentences, "例句应保留");
    assert_eq!(after.phrases, before.phrases, "短语应保留");
    assert_eq!(after.synos, before.synos, "近义词应保留");
    assert_eq!(after.etymology, before.etymology, "词源应保留");
    assert_eq!(after.rel_words, before.rel_words, "关联词应保留");
    assert_eq!(after.id, before.id, "id 应保留");
    assert_eq!(
        after.trans.first().map(|trans| trans.pos.clone()),
        before.trans.first().map(|trans| trans.pos.clone()),
        "原词性应保留"
    );
}

/// 词条改动不能改写资源目录里的内置词库。
///
/// 内置词库随发布包分发，被改写后用户无法恢复；`tw import-dict` 也只能写
/// 数据目录。改动应落到数据目录下的副本。
#[test]
fn editing_a_word_does_not_touch_the_builtin_asset_file() {
    let fixture = common::Fixture::new();
    let asset_file = fixture
        .assets()
        .join("dicts")
        .join("en")
        .join("word")
        .join("toy.json");
    let asset_before = std::fs::read(&asset_file).expect("内置词库");

    let mut app = typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Char('w'));
    app.words_cursor = 0;
    press(&mut app, KeyCode::Enter);
    app.apply_action(typewords_tui::app::Action::WordsEditSave);

    let asset_after = std::fs::read(&asset_file).expect("内置词库");
    assert_eq!(asset_before, asset_after, "内置词库文件不应被改写");

    // 改动应落在数据目录的副本里
    let user_file = fixture
        .home()
        .join("dicts")
        .join("en")
        .join("word")
        .join("toy.json");
    assert!(user_file.is_file(), "改动应写入数据目录的词条文件");
}

/// 删除词条后，勾选的下标要跟着重映射。
///
/// 否则被勾选的词会「漂移」到别的词上——按「已掌握」后标错词。
#[test]
fn deleting_a_word_remaps_the_marked_indices() {
    let fixture = common::Fixture::new();
    let mut app = typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Char('w'));

    let words: Vec<String> = app
        .boot
        .base
        .study_dict()
        .expect("当前词库")
        .words
        .iter()
        .map(|word| word.word.clone())
        .collect();

    // 勾选第 0、2、4 个词条
    app.words_cursor = 0;
    press(&mut app, KeyCode::Char(' '));
    app.words_cursor = 2;
    press(&mut app, KeyCode::Char(' '));
    app.words_cursor = 4;
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(app.words_marked, vec![0, 2, 4], "应勾选三个词条");

    // 删除第 0 个词条
    app.words_cursor = 0;
    press(&mut app, KeyCode::Char('d'));
    assert_eq!(
        app.words_marked,
        vec![1, 3],
        "删除后勾选下标应前移，且仍指向原来那两个词"
    );

    // 标记为已掌握后，进「已掌握」词典的应是原来勾选的两个词
    press(&mut app, KeyCode::Char('2'));
    let known = app.boot.base.known().expect("已掌握词典");
    let known_words: Vec<String> = known.words.iter().map(|word| word.word.clone()).collect();
    assert_eq!(
        known_words,
        vec![words[2].clone(), words[4].clone()],
        "已掌握的应是原来勾选的两个词"
    );
}

/// 勾选行点一下是取消勾选，不是移动光标。
///
/// 早期实现只比较 `words_marked.first()`，第二个及之后的勾选行点不动，
/// 而渲染层却把它们画成勾选态——显示与点击行为矛盾。
#[test]
fn clicking_any_marked_row_toggles_it_off() {
    let fixture = common::Fixture::new();
    let mut app = typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Char('w'));

    // 勾选第 2 行和第 5 行
    app.words_cursor = 1;
    press(&mut app, KeyCode::Char(' '));
    app.words_cursor = 4;
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(app.words_marked.len(), 2, "应勾选两个词条");

    let area = ratatui::layout::Rect::new(0, 0, 120, 40);
    let targets = typewords_tui::ui::hit::targets(&app, area);
    let toggle_rows: Vec<u16> = targets
        .iter()
        .filter(|target| {
            matches!(
                target.action,
                typewords_tui::app::Action::WordsToggleMark(_)
            )
        })
        .map(|target| target.rect.y)
        .collect();
    assert_eq!(
        toggle_rows.len(),
        2,
        "两个勾选行都应是切换勾选，实际 {toggle_rows:?}"
    );
}

/// 搜索过滤后，点击某一行要选中**那一行显示的词条**。
///
/// 早期实现用原始词表下标算位移，过滤后每行点击都会偏移。
#[test]
fn clicking_a_filtered_row_selects_that_row() {
    let fixture = common::Fixture::new();
    let mut app = typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Char('w'));

    // 搜索 "1" 命中 word01 / word10 / word11——原始下标不连续，
    // 才能暴露「用原始下标算位移」的错误。
    press(&mut app, KeyCode::Char('/'));
    type_str(&mut app, "1");
    press(&mut app, KeyCode::Esc);
    let indices = app.filtered_word_indices();
    assert_eq!(indices.len(), 3, "应过滤出三行");
    assert_ne!(indices[1], indices[0] + 1, "过滤后的原始下标应不连续");

    // 点击第 2 个可见行（可见位置 1）
    let area = ratatui::layout::Rect::new(0, 0, 120, 40);
    let targets = typewords_tui::ui::hit::targets(&app, area);
    // 词条列表的目标按可见顺序排列，取第 2 个
    let visible_row = 1usize;
    let target = targets
        .iter()
        .filter(|target| matches!(target.action, typewords_tui::app::Action::WordsMove(_)))
        .nth(visible_row)
        .expect("应有移动目标的行");
    let expected_index = indices[visible_row];
    let expected_word = app.boot.base.study_dict().expect("当前词库").words[expected_index]
        .word
        .clone();

    // 执行该动作
    if let typewords_tui::app::Action::WordsMove(delta) = target.action {
        app.apply_action(typewords_tui::app::Action::WordsMove(delta));
    }
    assert_eq!(app.words_cursor, visible_row, "光标应落在被点的行上");
    let selected = app.boot.base.study_dict().expect("当前词库").words[indices[app.words_cursor]]
        .word
        .clone();
    assert_eq!(selected, expected_word, "选中的应是那一行显示的词条");
}

/// `o` 排序只改本次运行里的顺序，不重写词条文件（issue #24 P3-3）。
///
/// `words_sort` 不是存档字段（重启恒为「原序」），早先却把顺序写进词条文件：
/// 重启后页头说「原序」、实际是字母序，两边本来就不一致，代价是每按一次 `o`
/// 整本词库重写一遍（2607 词 51 ms、2 万词 126 ms，还没算 fsync）。
#[test]
fn sorting_words_is_view_only_and_keeps_the_dict_file_untouched() {
    let fixture = common::Fixture::new();
    let mut app = typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    let asset_file = fixture
        .assets()
        .join("dicts")
        .join("en")
        .join("word")
        .join("toy.json");
    let asset_before = std::fs::read(&asset_file).expect("内置词库");
    // 排序一旦落盘，写的是**数据目录**里的副本（`Catalog::dict_write_file` 永远
    // 落在 home，内置词库一个字节都不改）；启动时还没有这个文件，正好拿它判定
    // 「到底有没有写盘」。只盯资源目录会让这条用例恒真——那本来就不是写入点。
    let user_file = fixture
        .home()
        .join("dicts")
        .join("en")
        .join("word")
        .join("toy.json");
    assert!(!user_file.exists(), "启动时不该已有数据目录副本");

    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Char('w'));
    // 原序 → 正序 → 倒序：fixture 的词是 word00..word11，倒序能看出顺序真的变了。
    press(&mut app, KeyCode::Char('o'));
    press(&mut app, KeyCode::Char('o'));

    let dict = app.boot.base.study_dict().expect("当前词库");
    let words: Vec<&str> = dict.words.iter().map(|word| word.word.as_str()).collect();
    let mut expected = words.clone();
    expected.sort_by_cached_key(|word| std::cmp::Reverse(word.to_lowercase()));
    assert_eq!(words, expected, "倒序应把词条按字母倒着排好");

    assert!(
        !user_file.exists(),
        "排序是视图操作，不该把词表写进数据目录"
    );
    assert_eq!(
        std::fs::read(&asset_file).expect("内置词库"),
        asset_before,
        "更不该碰内置词库"
    );
}

/// 换掉词表（切词典 / 重新载入）之后，排序方式要复位成「原序」。
///
/// 排序不落盘，重新载入拿回的是词条文件里的顺序；页头若还挂着上一次的「倒序」，
/// 就是在说谎。
#[test]
fn reopening_a_dict_resets_the_sort_label_to_normal() {
    let fixture = common::Fixture::new();
    let mut app = typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Char('w'));
    assert_eq!(app.screen, typewords_tui::app::Screen::Words);
    press(&mut app, KeyCode::Char('o'));
    press(&mut app, KeyCode::Char('o'));
    assert_eq!(app.words_sort.label(), "倒序");

    // 回词库页再重新打开同一本词库：词表从词条文件重新载入。
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.screen, typewords_tui::app::Screen::DictPicker);
    press(&mut app, KeyCode::Char('w'));
    assert_eq!(app.screen, typewords_tui::app::Screen::Words);
    assert_eq!(
        app.words_sort.label(),
        "原序",
        "词表重新载入后，页头不能还挂着上一次的排序"
    );

    let dict = app.boot.base.study_dict().expect("当前词库");
    let words: Vec<&str> = dict.words.iter().map(|word| word.word.as_str()).collect();
    let mut expected = words.clone();
    expected.sort_unstable();
    assert_eq!(
        words, expected,
        "重载后应按词条文件里的顺序（fixture 是升序）"
    );
}
/// 同一本内置词典原地重开：词表没被换掉，排序标签不该被清。
///
/// 内置词典的词条在存档里，`set_study_index` 指回同一个下标时词表原样不动；
/// 这时若把标签复位成「原序」，页头就反过来开始说谎了。
#[test]
fn reopening_the_same_builtin_dict_keeps_the_sort_label() {
    let fixture = common::Fixture::new();
    let mut app = typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    // 词库页第一行是内置词典「收藏」。
    app.activate_dict(0);
    assert_eq!(app.screen, typewords_tui::app::Screen::Home);

    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Char('w'));
    assert_eq!(app.screen, typewords_tui::app::Screen::Words);
    press(&mut app, KeyCode::Char('o'));
    assert_eq!(app.words_sort.label(), "正序");

    press(&mut app, KeyCode::Esc);
    assert_eq!(app.screen, typewords_tui::app::Screen::DictPicker);
    press(&mut app, KeyCode::Char('w'));
    assert_eq!(app.screen, typewords_tui::app::Screen::Words);
    assert_eq!(
        app.words_sort.label(),
        "正序",
        "同一本内置词典原地重开，词表没换，排序不该被清"
    );
}
/// 清除所有数据同样会换掉词表（`ensure_study_dict` 重新载入一本），排序要复位。
#[test]
fn clearing_all_data_resets_the_sort_label() {
    let fixture = common::Fixture::new();
    let mut app = typewords_tui::app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Char('w'));
    press(&mut app, KeyCode::Char('o'));
    press(&mut app, KeyCode::Char('o'));
    assert_eq!(app.words_sort.label(), "倒序");

    app.clear_all_data();
    assert_eq!(
        app.words_sort.label(),
        "原序",
        "清除所有数据后词表是重新载入的，排序方式要复位"
    );
}
