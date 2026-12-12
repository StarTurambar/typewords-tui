//! 使用仓库内置 CET-4 词库做一次真实数据校验。
//!
//! 资源目录用 `CARGO_MANIFEST_DIR` 定位：早期版本走 `locate_assets(None)`
//! 并在找不到时静默 `return`——开发机设了 `TYPEWORDS_ASSETS` 会悄悄校验
//! 另一套资源，CI / 打包环境缺 `assets/` 时又假绿。真实资源守卫必须在
//! 缺资源时失败。

mod common;

use std::path::Path;

use typewords_tui::bootstrap;
use typewords_tui::domain::catalog::Catalog;
use typewords_tui::domain::rng;
use typewords_tui::domain::rng::shuffle;
use typewords_tui::domain::study_task::create_study_task;
use typewords_tui::paths::Paths;

fn paths_with(home: &Path) -> Paths {
    Paths {
        home: home.to_path_buf(),
        assets: common::repo_assets(),
    }
}

#[test]
fn loads_real_cet4_dict_and_builds_task() {
    let home = tempfile::tempdir().unwrap();
    let paths = paths_with(home.path());
    let mut boot = bootstrap::load(&paths, None).expect("bootstrap");
    boot.ensure_study_dict().expect("study dict");

    let dict = boot.study_dict().expect("dict");
    // 词数不写死：与 `assets/list/word.json` 登记的 length 交叉校验，
    // 词库维护（增删词）时不用改用例，登记漏改才会红。
    let catalog: Vec<serde_json::Value> = serde_json::from_str(
        &std::fs::read_to_string(paths.assets.join("list").join("word.json")).expect("词库目录"),
    )
    .expect("解析词库目录");
    let cet4 = catalog
        .iter()
        .find(|entry| entry["enName"] == "cet4")
        .expect("word.json 应登记 cet4");
    let expected = cet4["length"].as_u64().expect("length 应是数字") as usize;
    assert_eq!(
        dict.words.len(),
        expected,
        "CET-4 词库条数应与 word.json 登记的 length 一致"
    );
    assert!(dict.words.iter().all(|word| !word.word.is_empty()));

    let first = &dict.words[0];
    assert_eq!(first.word, "cancel");
    assert!(!first.trans.is_empty());
    assert!(!first.sentences.is_empty());

    let mut rng = rng::seeded(42);
    let task = create_study_task(&boot.base, &boot.settings, &mut rng);
    assert_eq!(task.task_words.new.len(), 20);
    assert_eq!(task.task_words.review.len(), 0);

    // 随机洗牌后不应丢失单词
    let mut words = dict.words.clone();
    let before: Vec<String> = words.iter().map(|word| word.word.clone()).collect();
    shuffle(&mut rng, &mut words);
    let after: Vec<String> = words.iter().map(|word| word.word.clone()).collect();
    assert_eq!(before.len(), after.len());
    let mut sorted_before = before.clone();
    sorted_before.sort();
    let mut sorted_after = after.clone();
    sorted_after.sort();
    assert_eq!(sorted_before, sorted_after);
}

#[test]
fn real_dict_session_saves_and_reloads() {
    let home = tempfile::tempdir().unwrap();
    let paths = paths_with(home.path());

    let cli = typewords_tui::cli::Cli {
        assets: Some(paths.assets.clone()),
        home: Some(paths.home.clone()),
        dict: None,
        mode: Some("free".to_string()),
        theme: None,
        seed: Some(7),
        reset_practice: false,
        log: None,
        no_log: true,
        log_level: typewords_tui::logging::Level::Info,
        command: None,
    };

    let mut app = typewords_tui::app::build_for_test(paths.clone(), cli.clone()).expect("app");
    app.start_practice();
    assert!(app.session.is_some(), "free 模式应能基于真实词库开始练习");
    app.save_practice_now();

    let mut restored = typewords_tui::app::build_for_test(paths, cli).expect("app");
    assert_eq!(
        restored.screen,
        typewords_tui::app::Screen::Home,
        "启动应停在主页"
    );
    restored.start_practice();
    assert_eq!(restored.screen, typewords_tui::app::Screen::Practice);
    assert!(restored.session.is_some());
}

/// 内置词库登记的 `length` 必须等于词条文件里的实际词数。
///
/// 还没打开过的词库，词库页与主页「推荐」只读目录里的登记值；打开后又按词条数
/// 显示。两者不一致时同一本词库在两处各显示一个数（文章书目当年就栽在同一个坑
/// 里，见下面的文章测试）。这里对每一本内置词库交叉校验一次。
#[test]
fn builtin_word_lists_match_their_registered_length() {
    let home = tempfile::tempdir().unwrap();
    let paths = paths_with(home.path());
    let catalog = Catalog::load(&paths).expect("词库目录");
    assert!(
        !catalog.resources().is_empty(),
        "资源目录应至少登记一本词库"
    );
    for resource in catalog.resources() {
        let words = catalog
            .load_words(resource)
            .unwrap_or_else(|error| panic!("读取《{}》的词条失败: {error:#}", resource.name));
        assert!(!words.is_empty(), "《{}》的词条文件不应为空", resource.name);
        assert_eq!(
            words.len(),
            resource.length,
            "《{}》登记 {} 词，词条文件里有 {} 词",
            resource.name,
            resource.length,
            words.len()
        );
    }
}

/// 随仓库分发的内置词库只保留单词 / 音标 / 释义。
///
/// 例句（含译文）、词源、同义词、短语、派生词都是词典的表达性内容，本仓库只分发
/// 事实性的词表本身；CET-4 是早期同步的完整词库，保持原样不在此守卫内。按字段
/// 白名单而不是黑名单来查：黑名单漏一个字段（当年 `synos` / `phrases` 就没覆盖）
/// 就等于没守卫。
#[test]
fn builtin_word_lists_do_not_ship_dictionary_examples() {
    const ALLOWED: [&str; 5] = ["id", "word", "phonetic0", "phonetic1", "trans"];
    let home = tempfile::tempdir().unwrap();
    let paths = paths_with(home.path());
    let catalog = Catalog::load(&paths).expect("词库目录");
    for resource in catalog.resources() {
        if resource.en_name == "cet4" {
            continue;
        }
        let file = catalog.dict_file(resource).expect("内置词库文件");
        let entries: Vec<serde_json::Value> = serde_json::from_str(
            &std::fs::read_to_string(&file)
                .unwrap_or_else(|error| panic!("读取 {} 失败: {error}", file.display())),
        )
        .unwrap_or_else(|error| panic!("解析 {} 失败: {error}", file.display()));
        for entry in entries {
            let word = entry["word"].as_str().unwrap_or_default();
            let object = entry
                .as_object()
                .unwrap_or_else(|| panic!("《{}》的 {word} 不是 JSON 对象", resource.name));
            for key in object.keys() {
                assert!(
                    ALLOWED.contains(&key.as_str()),
                    "《{}》的 {word} 带了 {key}：内置词库只保留单词 / 音标 / 释义",
                    resource.name
                );
            }
            // 只剩五个字段时，释义就是这一条的全部信息；空释义等于给用户一个
            // 只有拼写的词条（`voa.json` 的 truce 曾经如此）。
            assert!(
                object
                    .get("trans")
                    .and_then(|trans| trans.as_array())
                    .is_some_and(|trans| !trans.is_empty()),
                "《{}》的 {word} 没有释义：只保留单词 / 音标 / 释义时不能留空",
                resource.name
            );
        }
    }
}

/// 仓库内置文章书目必须和文章文件对得上：书本行写「N 篇」，就要能列出 N 篇。
///
/// 曾经 `assets/list/article.json` 登记 72 篇、`assets/dicts/en/article/NCE_1.json`
/// 只有 5 篇：文章页的左栏写「72 篇」，右栏却只列出 5 条。
#[test]
fn real_article_catalog_matches_the_article_file() {
    let home = tempfile::tempdir().unwrap();
    let paths = paths_with(home.path());

    // 书目文件里登记的 length 必须就是文章文件里的篇数（数据维护规则）。
    let catalog_file = paths.assets.join("list").join("article.json");
    let catalog: Vec<serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(&catalog_file).expect("文章书目"))
            .expect("解析");
    let books = typewords_tui::domain::article::load_books(&paths).expect("文章书目");
    assert_eq!(books.len(), catalog.len(), "书目与解析结果条数应一致");
    for (book, entry) in books.iter().zip(catalog.iter()) {
        let articles = typewords_tui::domain::article::load_articles(&paths, book)
            .unwrap_or_else(|error| panic!("读取《{}》的文章失败: {error:#}", book.name));
        assert_eq!(
            book.length,
            Some(articles.len()),
            "《{}》显示 {:?} 篇，但文件里有 {} 篇",
            book.name,
            book.length,
            articles.len()
        );
        assert_eq!(
            entry["length"].as_u64().map(|value| value as usize),
            Some(articles.len()),
            "《{}》在 article.json 里登记的 length 应与文章文件一致",
            book.name
        );
    }

    let nce1 = books
        .iter()
        .find(|book| book.en_name == "nce1")
        .expect("应内置《新概念英语1》");
    // 不写死篇数：书目里的 length 已在上面的循环里与文件交叉校验，
    // 这里只确认内置书确实有内容，文章维护（增删篇）时不用改用例。
    let nce1_articles = typewords_tui::domain::article::load_articles(&paths, nce1)
        .expect("读取《新概念英语1》的文章");
    assert!(
        !nce1_articles.is_empty(),
        "《新概念英语1》应至少内置一篇文章"
    );
}
