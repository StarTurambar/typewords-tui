//! TestBackend 渲染快照（只断言关键文本与不 panic）。

mod common;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use typewords_tui::app;
use unicode_width::UnicodeWidthStr;

// 渲染与取行的共用实现放在 tests/common/mod.rs：同一份缓冲有两种投影
// （按字符的文本视图、按显示列的单元格视图），覆盖矩阵也要用。
use common::{render_text, rendered_row};

#[test]
fn home_screen_renders() {
    let fixture = common::Fixture::new();
    let app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    let text = render_text(&app, 100, 30);
    assert!(text.contains("Type Words"));
    assert!(text.contains("今日任务"));
    assert!(text.contains("测试词库"));
}

#[test]
fn practice_screen_renders_big_word() {
    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.start_practice();
    let text = render_text(&app, 100, 30);
    // 大字字体用方块字符拼字
    assert!(
        text.contains('█') || text.contains('▀') || text.contains('▄'),
        "练习页应使用方块字符渲染大字单词"
    );
    assert!(text.contains("输入完成后按空格键继续"));
    assert!(text.contains("释义"));
}

/// 默写模式必须渲染遮罩占位，而不是真实字形。
///
/// 旧断言只数 `█` 的个数：正常大字字形同样由 `█ / ▀ / ▄` 拼成，删掉遮罩、
/// 直接显示单词时用例仍然绿（本批里后果最重的测试假绿）。这里把练习页实际
/// 渲染的大字与「同一词、同一空间」的两份预期逐行对比：一份是遮罩占位，
/// 一份是真实字形——任何一侧去掉遮罩都会红。
#[test]
fn masked_mode_renders_placeholder_blocks() {
    use ratatui::layout::Rect;
    use typewords_tui::ui::bigtext::{self, BigLetter};
    use typewords_tui::ui::practice;

    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.boot.settings.word_practice_mode =
        typewords_tui::domain::types::WordPracticeMode::DictationOnly;
    app.start_practice();

    let area = Rect::new(0, 0, 100, 30);
    let theme = app.theme();
    let session = app.session.as_ref().expect("练习会话");
    let layout = practice::layout(&app, session, area, &theme);
    let word = session.current_word().word.clone();
    let count = word.chars().count();
    assert!(count > 0, "当前词不能为空");

    // 行数决定字号：遮罩与真实字形必须用同一份字号才有可比性。
    let max_height = layout.big.len();
    let render = |masked: bool| {
        let letters: Vec<BigLetter> = (0..count)
            .map(|_| BigLetter::new(if masked { theme.dim } else { theme.fg }, masked))
            .collect();
        bigtext::render_word(&word, &letters, layout.inner_width, max_height)
            .expect("默认词库应能用大字渲染")
    };
    let lines = |lines: &[ratatui::text::Line<'static>]| -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect()
    };

    let masked = lines(&render(true));
    let normal = lines(&render(false));
    let actual = lines(&layout.big);

    assert_eq!(actual, masked, "默写模式应渲染空心方框占位：{actual:?}");
    assert_ne!(
        actual, normal,
        "默写模式泄露了真实字形（删掉遮罩时这条必须红）：{actual:?}"
    );
    // 最终屏幕也要证明画的是遮罩，而不只是 `layout.big` 这份中间结果。
    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| app.render(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let word_area = layout.word_area;
    let mut screen_rows = Vec::new();
    for y in word_area.y..word_area.bottom() {
        let mut row = String::new();
        for x in word_area.x..word_area.right() {
            row.push_str(buffer.cell((x, y)).map(|cell| cell.symbol()).unwrap_or(" "));
        }
        screen_rows.push(row.trim().to_string());
    }
    for line in &masked {
        let needle = line.trim();
        assert!(
            screen_rows.iter().any(|row| row == needle),
            "最终屏幕应画出遮罩行: {needle:?}"
        );
    }
    for line in &normal {
        let needle = line.trim();
        if masked
            .iter()
            .any(|masked_line| masked_line.trim() == needle)
        {
            continue;
        }
        assert!(
            !screen_rows.iter().any(|row| row == needle),
            "最终屏幕不应画出真实字形: {needle:?}"
        );
    }

    // 占位是空心方框：含内部空白，且只由半块字符组成。
    let masked_text = masked.join("\n");
    assert!(
        masked.iter().any(|line| line.contains(' ')),
        "占位符应为空心方框，实际 {masked_text:?}"
    );
    assert!(
        masked.iter().all(|line| line
            .chars()
            .all(|character| matches!(character, '█' | '▀' | '▄' | ' '))),
        "占位符不应包含字形像素: {masked_text:?}"
    );
}

/// 已输入正确的字母用 good 色，下一个待输入用 accent，其余用 fg。
///
/// 旧断言只要求「整屏任意 cell 是 good 色」——进度条、别的页脚都可能
/// 用 good，输入着色的回归根本锁不住。
#[test]
fn typed_letters_are_colored() {
    use ratatui::layout::Rect;
    use typewords_tui::ui::practice;

    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.start_practice();
    let word = app.session.as_ref().unwrap().current_word().word.clone();
    let first = word.chars().next().unwrap();
    app.on_key(KeyEvent::new(KeyCode::Char(first), KeyModifiers::NONE));

    let theme = app.theme();
    let area = Rect::new(0, 0, 100, 30);
    let session = app.session.as_ref().expect("练习会话");
    let layout = practice::layout(&app, session, area, &theme);
    let count = word.chars().count();
    assert!(count >= 3, "夹具词应至少 3 个字母");

    // 大字每一行按「字母 span / 字距 span」交替；字距是纯空格。
    for line in &layout.big {
        let letters: Vec<_> = line
            .spans
            .iter()
            .filter(|span| !span.content.chars().all(|character| character == ' '))
            .collect();
        assert_eq!(letters.len(), count, "每个字母应占一个 span: {line:?}");
        assert_eq!(
            letters[0].style.fg,
            Some(theme.good),
            "已输入正确的第一个字母应用 good 色"
        );
        assert_eq!(
            letters[1].style.fg,
            Some(theme.accent),
            "下一个待输入字母应用 accent 色"
        );
        assert_eq!(
            letters[2].style.fg,
            Some(theme.fg),
            "再往后的字母应用 fg 色"
        );
    }

    let expected_good: usize = layout
        .big
        .iter()
        .flat_map(|line| line.spans.iter())
        .filter(|span| span.style.fg == Some(theme.good))
        .map(|span| span.content.chars().count())
        .sum();
    assert!(expected_good > 0, "应至少有一个 good 色字母");

    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| app.render(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let word_area = layout.word_area;
    let mut good_cells = 0usize;
    for y in word_area.y..word_area.bottom() {
        for x in word_area.x..word_area.right() {
            if buffer.cell((x, y)).map(|cell| cell.fg) == Some(theme.good) {
                good_cells += 1;
            }
        }
    }
    assert_eq!(
        good_cells, expected_good,
        "good 色应恰好覆盖已输入正确的那个字母块，不能是整屏任意 cell"
    );
}

/// 按键切页后，外壳与页面标题都还在。
///
/// 这条用例只覆盖「按键切了屏、外壳还在」：导航标签在**每个**页面都会画，
/// 所以只断言标签的话，页面正文整个空白它照样绿（早先叫
/// all_screens_render_without_panic，名不副实）。这里补一条正文文案，
/// 真正的 13 屏 × 5 尺寸矩阵在 tests/ui_matrix.rs。
#[test]
fn shell_screens_render_their_titles() {
    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    for (code, nav, body) in [
        (KeyCode::Char('t'), "统计", "学习日历"),
        (KeyCode::Char('d'), "词库", "全部词库"),
        (KeyCode::Char('s'), "设置", "默认练习模式"),
        (KeyCode::Char('?'), "帮助", "快捷键"),
    ] {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        for (width, height) in [(80u16, 24u16), (120, 40)] {
            let text = render_text(&app, width, height);
            assert!(
                text.contains(nav),
                "{width}x{height}：导航标签 {nav} 渲染失败"
            );
            assert!(
                text.contains(body),
                "{width}x{height}：{nav} 页正文应出现「{body}」\n{text}"
            );
        }
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    }
}

#[test]
fn shortcuts_screen_renders() {
    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
    app.screen = app::Screen::Shortcuts;
    for (width, height) in [(80u16, 24u16), (120, 40)] {
        let text = render_text(&app, width, height);
        assert!(
            text.contains("快捷键") || text.contains("改绑"),
            "快捷键页应渲染"
        );
        assert!(text.contains("显示单词"), "应列出动作名称");
    }
}

#[test]
fn tiny_terminal_shows_hint() {
    let fixture = common::Fixture::new();
    let app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    let text = render_text(&app, 40, 10);
    assert!(text.contains("终端太小"));
}

/// 设置项必须按分区归位：主题 / 音标 / 大字单词属于「通用」，
/// 键音 / 发音属于「音频」。
///
/// 早期实现把 `SETTING_ROWS` 的顺序和 `SECTIONS` 的分区起点对不上，
/// 「主题」「音标」「大字单词」被划进了「音频」分区。
#[test]
fn settings_rows_follow_their_documented_sections() {
    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
    let text = render_text(&app, 100, 40);
    let lines: Vec<&str> = text.lines().collect();

    // 找到每个分区标题所在行
    let section_row = |title: &str| lines.iter().position(|line| line.contains(title));

    let general = section_row("通用").expect("应有通用分区");
    let audio = section_row("音频").expect("应有音频分区");
    let review = section_row("复习").expect("应有复习分区");

    let row_of = |label: &str| {
        lines
            .iter()
            .position(|line| line.contains(label))
            .unwrap_or_else(|| panic!("设置页应有「{label}」行"))
    };

    assert!(
        general < row_of("主题") && row_of("主题") < audio,
        "主题应在通用分区"
    );
    assert!(
        general < row_of("音标") && row_of("音标") < audio,
        "音标应在通用分区"
    );
    assert!(
        general < row_of("大字单词") && row_of("大字单词") < audio,
        "大字单词应在通用分区"
    );
    assert!(
        audio < row_of("键音") && row_of("键音") < review,
        "键音应在音频分区"
    );
    assert!(
        audio < row_of("单词发音") && row_of("单词发音") < review,
        "单词发音应在音频分区"
    );
    assert!(
        audio < row_of("文章朗读")
            && row_of("单词发音") < row_of("文章朗读")
            && row_of("文章朗读") < review,
        "文章朗读应在音频分区，且排在单词发音之后"
    );
}

/// 两个破坏性动作的右侧提示必须各自成立：「清除所有数据」不可撤销，
/// 不能和「清空当前练习进度」共用一句「按 Enter 重置」被弱化成普通重置。
///
/// 早期实现 `setting_value` 对 `SettingKind::Action(_)` 用统一文案，
/// 用户从行内看不出两者严重性不同。
#[test]
fn destructive_action_rows_hint_their_own_consequence() {
    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
    let theme = app.theme();
    // 一屏放下全部 39 行，两个动作项才都在画面里。
    let (reset_text, reset_colors) = rendered_row(&app, 100, 60, "清空当前练习进度");
    let (clear_text, clear_colors) = rendered_row(&app, 100, 60, "清除所有数据");

    assert!(
        reset_text.contains("按 Enter 重置"),
        "清空练习进度只重置断点缓存，仍提示重置：{reset_text}"
    );
    assert!(
        !reset_colors.contains(&theme.bad),
        "普通重置不该用危险色：{reset_text}"
    );

    assert!(
        clear_text.contains("按 Enter 清除"),
        "清除所有数据应提示「清除」而不是「重置」：{clear_text}"
    );
    assert!(
        !clear_text.contains("重置"),
        "不可撤销的清除不能写成重置：{clear_text}"
    );
    assert!(
        clear_text.contains("不可撤销"),
        "行内要点明该动作不可撤销：{clear_text}"
    );
    assert!(
        clear_colors.contains(&theme.bad),
        "清除所有数据是危险动作，提示应用 bad 色：{clear_text}"
    );

    // 最小终端（60×20）里滚到最后一屏：提示要整句显示，不能被截成半句。
    let last = app::SETTING_ROWS.len() - 1;
    while app.settings_cursor < last {
        app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }
    let (narrow_text, _) = rendered_row(&app, 60, 20, "清除所有数据");
    assert!(
        narrow_text.contains("按 Enter 清除 · 不可撤销"),
        "60 列下提示被截断了：{narrow_text}"
    );
}

#[test]
fn usage_tips_can_be_hidden() {
    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.start_practice();
    let with_tips = render_text(&app, 100, 30);
    assert!(with_tips.contains("提示："), "默认应显示使用提示");

    app.boot.settings.show_usage_tips = false;
    let without_tips = render_text(&app, 100, 30);
    assert!(!without_tips.contains("提示："), "关闭后不应显示使用提示");
}

#[test]
fn cjk_text_wraps_within_width() {
    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.start_practice();
    let text = render_text(&app, 80, 24);
    // 每一行的显示宽度不应超过终端宽度
    for (index, line) in text.lines().enumerate() {
        let width = UnicodeWidthStr::width(line);
        assert!(width <= 80, "第 {index} 行超出宽度: {width}");
    }
}
/// 主页的三层表面各自落在该落的位置上，而不是「整屏任意 cell」。
///
/// 旧断言只要屏幕上存在某种颜色就算过：背景铺错、hero 没画、强调色
/// 跑到别处都不会红。
#[test]
fn home_uses_theme_surfaces() {
    use ratatui::layout::Rect;
    use typewords_tui::ui::{home, shell};

    let fixture = common::Fixture::new();
    let app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    let theme = app.theme();
    let area = Rect::new(0, 0, 100, 30);
    let shell_layout = shell::layout(area, shell::Nav::Home);
    let per_day = app
        .boot
        .base
        .study_dict()
        .map(|dict| dict.per_day())
        .unwrap_or(0);
    let mode_name =
        typewords_tui::domain::constants::practice_mode_name(app.boot.settings.word_practice_mode);
    // 渲染用的是 shell 的 `content`（body 再左右各缩进 2 列）。
    let layout = home::layout(&app, shell_layout.content, per_day, mode_name);

    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| app.render(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let bg_at = |x: u16, y: u16| buffer.cell((x, y)).map(|cell| cell.bg);

    assert_eq!(
        bg_at(layout.hero.x + 2, layout.hero.y + 2),
        Some(theme.panel),
        "hero 面板应使用 panel"
    );
    assert_eq!(
        bg_at(layout.hero.x, layout.hero.y + 1),
        Some(theme.accent),
        "hero 左侧强调条应使用 accent"
    );
    assert_eq!(
        bg_at(layout.divider.x, layout.divider.y),
        Some(theme.border),
        "hero 中间分隔线应使用 border"
    );
    assert_eq!(
        bg_at(layout.hero.x + 2, layout.hero.bottom()),
        Some(theme.bg),
        "hero 之外的正文背景应使用 bg"
    );

    let minus = layout.goal_minus.expect("每日目标应有 [-]");
    let plus = layout.goal_plus.expect("每日目标应有 [+]");
    for (rect, label) in [(minus, "[-]"), (plus, "[+]")] {
        assert_eq!(
            buffer.cell((rect.x, rect.y)).map(|cell| cell.fg),
            Some(theme.accent_alt),
            "每日目标按钮 {label} 应使用 accent_alt"
        );
    }
}

#[test]
fn home_compact_renders_at_min_size() {
    let fixture = common::Fixture::new();
    let app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    let text = render_text(&app, 60, 20);
    assert!(text.contains("Type Words"));
    assert!(text.contains("测试词库"));
    assert!(text.contains("今日任务"));
}

/// `docs/themes.md` 的内置色板表：主题 id → token → 颜色。
///
/// 期望值必须来自**独立于代码**的来源：只拿 `builtin_specs()` 去校验
/// `app.theme()`，两边读的是同一份 spec，色板写错、id 拼错都仍然相等
/// （issue #25 TQ-4 的自证循环）。这里直接解析用户文档里的色板表。
fn documented_palette() -> std::collections::BTreeMap<
    String,
    std::collections::BTreeMap<String, typewords_tui::theme::ThemeColor>,
> {
    use std::collections::BTreeMap;
    use typewords_tui::theme::ThemeColor;

    const THEMES_DOC: &str = include_str!("../docs/themes.md");
    let mut lines = THEMES_DOC.lines();
    let header = lines
        .find(|line| line.trim_start().starts_with("| token |"))
        .expect("docs/themes.md 应有内置色板表");
    let themes: Vec<String> = header
        .split('|')
        .map(str::trim)
        .filter(|cell| !cell.is_empty())
        .skip(1)
        .map(str::to_string)
        .collect();
    assert!(themes.len() >= 6, "色板表应列出全部内置主题: {themes:?}");

    let mut palette: BTreeMap<String, BTreeMap<String, ThemeColor>> = BTreeMap::new();
    for theme in &themes {
        palette.insert(theme.clone(), BTreeMap::new());
    }
    for line in lines {
        let trimmed = line.trim();
        if !trimmed.starts_with('|') {
            break;
        }
        let cells: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        let token = cells.get(1).copied().unwrap_or("").trim_matches('`');
        if token.is_empty() || token.starts_with('-') {
            continue;
        }
        for (index, theme) in themes.iter().enumerate() {
            let value = cells.get(index + 2).copied().unwrap_or("");
            let color = ThemeColor::parse(value).unwrap_or_else(|error| {
                panic!("docs/themes.md 里 {theme}.{token} 不是合法颜色 {value:?}: {error}")
            });
            palette
                .get_mut(theme)
                .expect("主题已登记")
                .insert(token.to_string(), color);
        }
    }
    palette
}

/// 6 套内置主题的 id / 中文名必须与文档一致。
const BUILTIN_THEME_LABELS: &[(&str, &str)] = &[
    ("dark", "深色"),
    ("light", "浅色"),
    ("high-contrast", "高对比"),
    ("midnight", "午夜墨"),
    ("paper", "纸墨"),
    ("ikb", "克莱因蓝"),
];

/// 6 套内置主题必须各自生效，且渲染用的就是 `docs/themes.md` 里的色板。
///
/// 旧断言拿 `app.theme().bg` 与同一份 registry 渲染出的 cell 比——主题 id
/// 拼错、加载失败回退深色时两边仍然相等，是自证循环。这里把 13 个 token
/// 逐项与文档色板表比对，id / 中文名用固定表校验；改错任何一个色值或 id
/// 都会先在这条用例上红。
#[test]
fn all_builtin_themes_render_home() {
    use typewords_tui::theme::builtin_specs;

    let palette = documented_palette();
    let specs = builtin_specs();
    assert_eq!(
        specs.len(),
        BUILTIN_THEME_LABELS.len(),
        "内置主题数量与设置页循环顺序应一致"
    );
    assert_eq!(
        specs.len(),
        palette.len(),
        "内置主题数量应与 docs/themes.md 的色板表一致"
    );

    let mut rendered_bg = Vec::new();
    for spec in &specs {
        let documented = palette
            .get(&spec.id)
            .unwrap_or_else(|| panic!("docs/themes.md 的色板表里没有内置主题 {}", spec.id));
        let expected = [
            documented["bg"],
            documented["panel"],
            documented["element"],
            documented["border"],
            documented["fg"],
            documented["muted"],
            documented["dim"],
            documented["accent"],
            documented["accent_alt"],
            documented["warn"],
            documented["good"],
            documented["bad"],
            documented["selection"],
        ];
        let actual = [
            spec.colors.bg,
            spec.colors.panel,
            spec.colors.element,
            spec.colors.border,
            spec.colors.fg,
            spec.colors.muted,
            spec.colors.dim,
            spec.colors.accent,
            spec.colors.accent_alt,
            spec.colors.warn,
            spec.colors.good,
            spec.colors.bad,
            spec.colors.selection,
        ];
        assert_eq!(
            actual, expected,
            "主题 {} 的 13 个 token 应与 docs/themes.md 一致",
            spec.id
        );

        let label = BUILTIN_THEME_LABELS
            .iter()
            .find(|(id, _)| *id == spec.id)
            .map(|(_, label)| *label)
            .unwrap_or_else(|| panic!("docs/themes.md 应登记内置主题 {} 的中文名", spec.id));
        assert_eq!(spec.label(), label, "主题 {} 的中文名不对", spec.id);

        let fixture = common::Fixture::new();
        let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
        app.boot.settings.theme = spec.id.clone();
        assert_eq!(
            app.theme_label(),
            label,
            "主题 {} 应按 id 命中内置主题，而不是回退深色",
            spec.id
        );
        let expected_theme = typewords_tui::ui::Theme::from_spec(spec);
        assert_eq!(
            app.theme().bg,
            expected_theme.bg,
            "主题 {} 的背景色应来自文档色板",
            spec.id
        );

        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| app.render(frame)).unwrap();
        assert!(
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .any(|cell| cell.bg == expected_theme.bg),
            "主题 {} 的背景应被渲染",
            spec.id
        );
        rendered_bg.push(expected_theme.bg);
    }
    // 六套主题的 bg 两两不同：复制粘贴色板时这条会先红。
    let mut unique = rendered_bg.clone();
    unique.sort_by_key(|color| format!("{color:?}"));
    unique.dedup();
    assert_eq!(unique.len(), rendered_bg.len(), "内置主题的 bg 不应重复");
}

#[test]
fn overlay_screens_render() {
    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();

    app.summary = Some(app::SummaryData {
        spend_ms: 65_000,
        accuracy: 90,
        new_words: 5,
        review: 2,
        wrong: 1,
        last_learn_index: 5,
        length: 12,
        complete: false,
        ..Default::default()
    });
    let text = render_text(&app, 100, 30);
    assert!(text.contains("今日任务完成"));
    app.summary = None;

    app.edit = Some(app::EditState {
        target: app::EditTarget::PerDay,
        buffer: "20".to_string(),
    });
    let text = render_text(&app, 100, 30);
    assert!(text.contains("修改"));
    app.edit = None;

    app.confirm = Some(app::ConfirmState::new(
        "退出测试？",
        app::ConfirmAction::Quit,
    ));
    let text = render_text(&app, 100, 30);
    assert!(text.contains("确认"));
}

/// 文章跟打的结算与单词会话共用弹层，但文案、指标与按钮都是文章口径。
#[test]
fn article_summary_renders_article_labels() {
    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.summary = Some(app::SummaryData {
        kind: app::SummaryKind::Article {
            article_id: 11,
            title: "第一篇".to_string(),
        },
        spend_ms: 95_000,
        accuracy: 80,
        wrong: 1,
        last_learn_index: 5,
        length: 5,
        complete: true,
        ..Default::default()
    });
    let text = render_text(&app, 100, 30);
    assert!(text.contains("文章跟打完成"), "文章结算标题不对: {text}");
    assert!(text.contains("第一篇"), "应显示文章标题: {text}");
    assert!(text.contains("完成 5 / 5 句"), "应显示句子进度: {text}");
    assert!(text.contains("错句 1"), "应显示错句数: {text}");
    assert!(text.contains("返回列表"), "主按钮应回文章列表: {text}");
    assert!(text.contains("重打本篇"), "重学按钮应重打本篇: {text}");
    assert!(
        !text.contains("今日任务完成"),
        "文章结算不该套用单词会话标题: {text}"
    );
}

/// 主页两个代表性目标：命中行里必须写着按钮 / 入口的文案。
///
/// 这条只覆盖主页 100×30 的两个目标——「同一份布局同时服务绘制与命中」这条
/// 不变量早先由它独力背书，覆盖面远小于文档承诺。通用矩阵（13 屏 × 5 尺寸 +
/// 7 种弹层）见 tests/ui_matrix.rs。
#[test]
fn home_targets_match_their_rendered_labels() {
    use ratatui::layout::Rect;
    use typewords_tui::app::Action;

    let fixture = common::Fixture::new();
    let app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    let area = Rect::new(0, 0, 100, 30);
    let targets = typewords_tui::ui::hit::targets(&app, area);
    let text = render_text(&app, 100, 30);
    let lines: Vec<&str> = text.lines().collect();

    let start = targets
        .iter()
        .find(|target| target.action == Action::StartPractice)
        .expect("start target");
    let row = lines.get(start.rect.y as usize).copied().unwrap_or("");
    assert!(
        row.contains("开始") || row.contains("继续"),
        "主按钮命中行应包含按钮文案: {row:?}"
    );

    let dicts = targets
        .iter()
        .find(|target| target.action == Action::Navigate(app::Screen::DictPicker))
        .expect("dict nav target");
    let row = lines.get(dicts.rect.y as usize).copied().unwrap_or("");
    assert!(row.contains("词库"), "词库入口命中行应有文案: {row:?}");
}
#[test]
fn help_scrolls_at_min_size() {
    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.on_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    // 最小终端 60×20：帮助页正文必须能滚，滚动条也要画得下。
    let first = render_text(&app, 60, 20);
    assert!(first.contains("练习"));
    app.help_scroll = 20;
    let scrolled = render_text(&app, 60, 20);
    assert!(scrolled.contains("Shift+拖拽") || scrolled.contains("Shift"));
    assert!(scrolled.contains("导航/查看"));
    assert!(
        scrolled.contains('█'),
        "滚动后正文右侧应出现滚动条的滑块: {scrolled}"
    );
}

/// 帮助页覆盖上游的 FAQ / 关于 / 反馈三个页面。
///
/// 分页标签常驻；FAQ 分页回答终端形态下的常见问题，关于与反馈分页给出
/// 项目 / 上游仓库、许可证、当前数据目录与提 issue 需要附带的诊断信息。
#[test]
fn help_tabs_cover_faq_and_about_feedback() {
    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.on_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));

    let shortcuts = render_text(&app, 120, 40);
    for tab in ["快捷键", "常见问题", "关于与反馈"] {
        assert!(shortcuts.contains(tab), "分页条应列出「{tab}」");
    }
    assert!(shortcuts.contains("Ctrl+C"), "快捷键分页应列出练习页键位");

    app.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    let faq = render_text(&app, 120, 40);
    assert!(
        faq.contains("数据保存在哪里"),
        "FAQ 应回答数据保存位置: {faq}"
    );
    assert!(faq.contains("会联网吗"), "FAQ 应回答联网问题");
    assert!(!faq.contains("Ctrl+I"), "FAQ 分页不该还渲染快捷键表: {faq}");

    app.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    // 「关于」分页显示的是 App::paths 里的真实数据目录；换一个短而唯一的
    // 路径，既避免临时路径折行，也能识别「固定显示默认路径 / 回退文案」。
    if let Some(paths) = app.paths.as_mut() {
        paths.home = std::path::PathBuf::from("D:/tw-about-home");
    }
    let about = render_text(&app, 120, 40);
    assert!(
        about.contains("https://github.com/StarTurambar/typewords-tui"),
        "关于分页应给出项目仓库地址: {about}"
    );
    assert!(
        about.contains(&format!("Type Words TUI v{}", env!("CARGO_PKG_VERSION"))),
        "关于分页应显示版本号（侧栏的 v 号不算）: {about}"
    );
    assert!(
        about.contains("数据目录：D:/tw-about-home"),
        "关于分页应显示 App::paths 里的真实数据目录: {about}"
    );
    assert!(
        !about.contains("未解析"),
        "关于分页不该回退到「数据目录未解析」: {about}"
    );
    assert!(
        about.contains("tw doctor"),
        "反馈分页应说明提 issue 要附的诊断信息"
    );
    assert!(about.contains("上游"), "关于分页应说明与上游项目的关系");
}

/// 帮助页分页标签的命中矩形必须与绘制同源：画在哪就能点在哪。
#[test]
fn help_tab_targets_match_rendered_labels() {
    use typewords_tui::app::Action;

    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.on_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    let area = ratatui::layout::Rect::new(0, 0, 120, 40);
    let targets = typewords_tui::ui::hit::targets(&app, area);

    let backend = TestBackend::new(120, 40);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal.draw(|frame| app.render(frame)).expect("draw");
    let buffer = terminal.backend().buffer();

    for tab in app::HelpTab::ALL {
        let target = targets
            .iter()
            .find(|target| target.action == Action::HelpSelectTab(tab))
            .unwrap_or_else(|| panic!("{tab:?} 应有命中区"));
        // 标签文字从 rect.x + 1 开始（两侧各留 1 列）。
        let first = tab.label().chars().next().expect("label");
        let symbol = buffer
            .cell((target.rect.x + 1, target.rect.y))
            .map(|cell| cell.symbol())
            .unwrap_or("");
        assert!(
            symbol.starts_with(first),
            "{tab:?} 的命中区与绘制文字漂移: rect={:?}, cell={symbol:?}",
            target.rect
        );
    }
}

/// FAQ 是折行后的长文：滚动上限必须按屏幕行算，最后一条答案要能滚出来。
#[test]
fn faq_scrolls_to_the_last_answer() {
    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.on_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    app.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    // 80×24 单栏：FAQ 折行后远超一屏；PgDn 连按到上限。
    for _ in 0..12 {
        app.on_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    }
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    assert!(
        !typewords_tui::ui::hit::targets(&app, area)
            .iter()
            .any(|target| target.action == app::Action::HelpScroll(1)),
        "滚到底后不应再注册 ↓ 命中区"
    );
    let text = render_text(&app, 80, 24);
    assert!(
        text.contains("手机 / 平板能用吗"),
        "FAQ 最后一条问题应能滚到: {text}"
    );
    assert!(
        text.contains("触屏没有对应的输入方式"),
        "FAQ 最后一条答案应能滚到: {text}"
    );
}

/// 词条编辑弹层打开时，鼠标点击不能穿透到下层页面。
///
/// `hit.rs` 三处弹层判定都漏了 `word_edit`，点击会落到词条列表和侧栏上，
/// 把弹层的编辑对象与下层光标搅乱。
#[test]
fn the_word_edit_overlay_blocks_mouse_clicks() {
    use ratatui::layout::Rect;
    use typewords_tui::app::Action;

    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.on_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    app.on_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
    assert_eq!(app.screen, app::Screen::Words);

    app.open_word_edit(Some(0));
    assert!(app.word_edit.is_some());

    let area = Rect::new(0, 0, 120, 40);
    let targets = typewords_tui::ui::hit::targets(&app, area);
    assert!(
        !targets
            .iter()
            .any(|target| matches!(target.action, Action::WordsMove(_))),
        "弹层打开时不应有词条列表的命中目标"
    );
    assert!(
        !targets
            .iter()
            .any(|target| matches!(target.action, Action::Navigate(_))),
        "弹层打开时不应有侧栏导航的命中目标"
    );
}

/// 模式选择弹层的命中区域必须落在它实际渲染的位置上。
///
/// 早期实现用整屏 `area` 的坐标构造命中矩形，与居中弹层的实际位置完全错位：
/// 点真正显示模式名的那一行没反应，点屏幕左上角反而会误触发。
#[test]
fn mode_picker_targets_match_the_rendered_rows() {
    use ratatui::layout::Rect;
    use typewords_tui::app::Action;

    let fixture = common::Fixture::new();
    let mut app = app::build_for_test(fixture.paths(), fixture.cli()).unwrap();
    app.open_mode_picker();
    let area = Rect::new(0, 0, 120, 40);
    let text = render_text(&app, 120, 40);
    let lines: Vec<&str> = text.lines().collect();

    let targets = typewords_tui::ui::hit::targets(&app, area);
    assert!(!targets.is_empty(), "模式弹层应有命中目标");
    for target in &targets {
        assert!(
            matches!(target.action, Action::ModeMove(_)),
            "模式弹层的目标应是 ModeMove，实际 {:?}",
            target.action
        );
        let row = lines.get(target.rect.y as usize).copied().unwrap_or("");
        // 命中行必须真的显示着模式名，而不是弹层背景或空行。
        assert!(
            row.contains("学习")
                || row.contains("自由练习")
                || row.contains("自测")
                || row.contains("默写")
                || row.contains("听写")
                || row.contains("随机复习")
                || row.contains("复习")
                || row.contains("单词测试")
                || row.contains("自定义流程"),
            "命中行 {} 应显示模式名: {row:?}",
            target.rect.y
        );
    }
}
