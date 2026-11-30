//! 练习页渲染：大字单词 + 信息卡片。
//!
//! 视觉层次：顶部状态行（进度条/错词/计时）→ 居中大字单词 → 释义/例句/词源卡片 → 阶段与按键条。
//!
//! 布局统一由 `layout()` 产出，`render_practice` 与 `targets` 共用同一份矩形，
//! 满足「同一份布局同时服务绘制与命中」的不变量。

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};

use crate::app::{Action, App};
use crate::domain::flow::{FlowDisplayState, FlowProgressStage, display_state};
use crate::domain::i18n::tr;
use crate::domain::session::PracticeSession;
use crate::domain::timer::format_duration;
use crate::domain::types::{Word, WordPracticeType};
use crate::ui::bigtext::{self, BigLetter, GLYPH_WIDTH};
use crate::ui::shell::toast_line;
use crate::ui::target::Target;
use crate::ui::theme::Theme;
use crate::ui::typing_buttons::{self, ButtonBar};
use crate::ui::widgets::{bar_spans, display_width, wrap_text};

/// 信息卡片内容：(标题, 行内容, 最大行数)
pub(crate) type CardSpec = (String, Vec<(String, Color)>, usize);

/// 底部「阶段」区的总高度（含边框）：阶段条 1 + 按钮条 4 + toast 1 + 边框 2。
const FOOTER_HEIGHT: u16 = 8;

/// 练习页布局：绘制与鼠标命中共用同一份矩形。
pub struct PracticeLayout {
    /// 顶部状态行
    pub header: Rect,
    /// 顶部状态行的内容
    pub header_line: Line<'static>,
    /// 状态行里「第 N 组」的命中区域（点击打开跳组弹层）
    pub group_target: Option<Rect>,
    /// 主区域（已扣除词表侧栏）
    pub body: Rect,
    /// 大字单词区
    pub word_area: Rect,
    /// 信息卡片区
    pub cards_area: Rect,
    /// 底部阶段条
    pub footer: Rect,
    /// 底部动作按钮条（工具栏关闭时为 `None`，此时整块底部只剩一行 toast）
    pub button_bar: Option<ButtonBar>,
    /// 词表侧栏（`show_panel` 关闭时为 `None`）
    pub word_list: Option<Rect>,
    /// 词表可见行：(词序号, 矩形)
    pub word_rows: Vec<(usize, Rect)>,
    /// 主区域内容宽度（已扣除卡片边框）
    pub inner_width: usize,
    /// 大字单词渲染结果：其行数决定单词区高度，故在布局阶段一并算出
    pub big: Vec<Line<'static>>,
    /// 信息卡片内容
    pub cards: Vec<CardSpec>,
}

/// 计算练习页布局。
pub fn layout(app: &App, session: &PracticeSession, area: Rect, theme: &Theme) -> PracticeLayout {
    let display = display_state(
        session.flow(),
        session.cursor(),
        session.data.index,
        session.data.words.len(),
    );
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints(if app.show_toolbar {
            vec![
                Constraint::Length(1),
                Constraint::Min(10),
                Constraint::Length(FOOTER_HEIGHT),
            ]
        } else {
            vec![
                Constraint::Length(1),
                Constraint::Min(10),
                Constraint::Length(1),
            ]
        })
        .split(area);

    let (body, word_list) = if app.show_panel {
        let horizontal = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(30), Constraint::Length(28)])
            .split(outer[1]);
        (horizontal[0], Some(horizontal[1]))
    } else {
        (outer[1], None)
    };

    let inner_width = body.width.saturating_sub(4) as usize;
    // 以本轮最长的单词决定是否 2 倍放大，避免同一轮里字号忽大忽小
    let longest = longest_word_width(&session.data.words);
    let max_letters_for_2x = (inner_width + 2) / (GLYPH_WIDTH * 2 + 2);
    let use_big = app.boot.settings.tui_big_word
        && longest > 0
        && longest <= max_letters_for_2x
        && body.height >= 20;
    let max_big_height = if use_big {
        body.height.saturating_sub(9) as usize
    } else {
        0
    };
    let big = word_lines(app, session, inner_width, max_big_height, theme);
    let cards = card_specs(app, session, theme);
    let cards_height: u16 = cards
        .iter()
        .map(|(_, lines, max_lines)| card_height(inner_width, lines, *max_lines))
        .sum();
    let word_height = (big.len() as u16 + 5)
        .min(body.height.saturating_sub(6))
        .max(6);
    let cards_height = cards_height
        .min(body.height.saturating_sub(word_height + 1))
        .max(3);
    let content = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(word_height),
            Constraint::Length(cards_height),
        ])
        .flex(Flex::Center)
        .split(body);

    // 词表是带边框的 List：内容从边框内侧开始，每行一个词
    let word_rows = word_list
        .map(|rect| {
            let visible = rect.height.saturating_sub(2) as usize;
            session
                .data
                .words
                .iter()
                .enumerate()
                .take(visible)
                .map(|(index, _)| {
                    (
                        index,
                        Rect::new(rect.x, rect.y + 1 + index as u16, rect.width, 1),
                    )
                })
                .collect()
        })
        .unwrap_or_default();

    let (header_line, group_span) = header(app, session, &display, theme);
    let group_target = group_span
        .map(|(start, width)| Rect::new(outer[0].x + start as u16, outer[0].y, width as u16, 1));

    // 阶段条占边框内第一行，按钮条（两行按钮 + 留白 + 一行提示）占接下来的
    // 四行，最后一行留给 toast。按钮条与鼠标命中读同一份矩形。
    let footer = outer[2];
    let footer_inner = Rect::new(
        footer.x + 1,
        footer.y + 1,
        footer.width.saturating_sub(2),
        footer.height.saturating_sub(2),
    );
    let button_bar = app.show_toolbar.then(|| {
        typing_buttons::layout(
            Rect::new(
                footer_inner.x,
                footer_inner.y + 1,
                footer_inner.width,
                typing_buttons::HEIGHT,
            ),
            app.typing_buttons().len(),
        )
    });

    PracticeLayout {
        header: outer[0],
        header_line,
        group_target,
        body,
        word_area: content[0],
        cards_area: content[1],
        footer,
        button_bar,
        word_list,
        word_rows,
        inner_width,
        big,
        cards,
    }
}

/// 练习页的鼠标目标：底部动作按钮、词表侧栏的每一行、状态行里的「第 N 组」。
/// 本轮最长词条的**显示列数**，决定能不能用 2 倍大字。
///
/// 必须按显示宽度而不是字符数：CJK / 全角词条（用户自建词库允许）的列数是
/// 字符数的两倍，「中文」按 `chars().count()` 只算 2 列、实际占 4 列，会误判
/// 「放得下 2 倍大字」。宽度一律走 `unicode-width`，与折行 / 截断 / 命中同一套。
fn longest_word_width(words: &[Word]) -> usize {
    words
        .iter()
        .map(|word| display_width(&word.word))
        .max()
        .unwrap_or(0)
}

pub fn targets(app: &App, area: Rect) -> Vec<Target> {
    let Some(session) = app.session.as_ref() else {
        return Vec::new();
    };
    let theme = app.theme();
    let layout = layout(app, session, area, &theme);
    let mut targets: Vec<Target> = Vec::new();
    // 底部动作按钮与键盘的 Enter 共用同一个 Action（点哪个就执行哪个）。
    if let Some(bar) = &layout.button_bar {
        targets.extend(
            bar.buttons
                .iter()
                .enumerate()
                .map(|(index, rect)| Target::new(*rect, Action::TypingButton(index))),
        );
    }
    targets.extend(
        layout
            .word_rows
            .iter()
            .map(|(index, rect)| Target::new(*rect, Action::PracticeGotoWord(*index))),
    );
    if let Some(rect) = layout.group_target {
        targets.push(Target::new(rect, Action::OpenGroupPicker));
    }
    targets
}

pub(super) fn render_practice(app: &App, frame: &mut Frame, area: Rect, theme: &Theme) {
    let Some(session) = app.session.as_ref() else {
        return;
    };
    let display = display_state(
        session.flow(),
        session.cursor(),
        session.data.index,
        session.data.words.len(),
    );
    let layout = layout(app, session, area, theme);

    frame.render_widget(Paragraph::new(layout.header_line.clone()), layout.header);

    if let Some(word_list) = layout.word_list {
        render_word_list(app, session, frame, word_list, theme);
    }

    word_area(app, session, frame, layout.word_area, theme, &layout.big);
    render_cards(
        frame,
        layout.cards_area,
        &layout.cards,
        layout.inner_width,
        theme,
    );

    if app.show_toolbar {
        render_stage_progress(
            app,
            frame,
            layout.footer,
            theme,
            &display.stages,
            layout.button_bar.as_ref(),
        );
    } else if layout.footer.height > 0 {
        frame.render_widget(Paragraph::new(toast_line(app, theme)), layout.footer);
    }
}

/// 顶部状态行。
///
/// 第二个返回值是「第 N 组」提示在行内的位置（起始列与宽度），供鼠标命中用。
fn header(
    app: &App,
    session: &PracticeSession,
    display: &FlowDisplayState,
    theme: &Theme,
) -> (Line<'static>, Option<(usize, usize)>) {
    let dict_name = app
        .boot
        .study_dict()
        .map(|dict| dict.name.clone())
        .unwrap_or_default();
    let total = session.data.words.len();
    let index = (session.data.index + 1).min(total.max(1));
    let percent = if total == 0 {
        0
    } else {
        ((index as f64 / total as f64) * 100.0).round() as u32
    };
    let timer = if app.stat.timer_paused {
        "已暂停".to_string()
    } else {
        format_duration(app.stat.spend)
    };
    let wrong = session.data.wrong_words.len();

    let mut spans = vec![Span::styled(
        format!(" {dict_name} "),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    )];
    let mut column = display_width(&format!(" {dict_name} "));
    if !display.status.is_empty() {
        spans.push(Span::styled("· ", Style::default().fg(theme.dim)));
        spans.push(Span::styled(
            display.status.clone(),
            Style::default().fg(theme.fg),
        ));
        column += display_width("· ") + display_width(&display.status);
    }
    // 「第 N 组」：点击可打开跳组弹层
    let group_label = format!("第 {} 组", app.current_group());
    let group_start = column + 3;
    spans.push(Span::styled("   ", Style::default().fg(theme.dim)));
    spans.push(Span::styled(
        group_label.clone(),
        Style::default()
            .fg(theme.accent_alt)
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled("   ", Style::default().fg(theme.dim)));
    spans.extend(bar(percent, 16, theme.good, theme.dim));
    spans.push(Span::styled(
        format!(" {index}/{total}"),
        Style::default().fg(theme.fg),
    ));
    spans.push(Span::styled("   · ", Style::default().fg(theme.dim)));
    spans.push(Span::styled(
        format!("错词 {wrong}"),
        Style::default().fg(if wrong == 0 { theme.dim } else { theme.bad }),
    ));
    spans.push(Span::styled("   · ", Style::default().fg(theme.dim)));
    spans.push(Span::styled(
        timer,
        Style::default().fg(if app.stat.timer_paused {
            theme.warn
        } else {
            theme.dim
        }),
    ));
    (
        Line::from(spans),
        Some((group_start, display_width(&group_label))),
    )
}

fn bar(percent: u32, width: usize, filled: Color, empty: Color) -> Vec<Span<'static>> {
    let count = ((percent as usize * width) / 100).min(width);
    vec![
        Span::styled("█".repeat(count), Style::default().fg(filled)),
        Span::styled(
            "░".repeat(width.saturating_sub(count)),
            Style::default().fg(empty),
        ),
    ]
}

fn chars_match(input: char, target: char, ignore_case: bool) -> bool {
    if input == target {
        return true;
    }
    ignore_case && input.to_lowercase().eq(target.to_lowercase())
}

fn word_lines(
    app: &App,
    session: &PracticeSession,
    max_width: usize,
    max_height: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let word = session.current_word();
    let view = session.view_state();
    let identify_hidden = session.practice_type() == WordPracticeType::Identify
        && !session.display.show_word_result
        && !view.reveal_all;
    let masked = view.is_word_masked || identify_hidden;
    let typed: Vec<char> = app.typing.input.chars().collect();
    let target: Vec<char> = word.word.chars().collect();
    let ignore_case = app.boot.settings.ignore_case;

    let mut letters = Vec::with_capacity(target.len());
    for (index, character) in target.iter().enumerate() {
        let color = if index < typed.len() {
            if chars_match(typed[index], *character, ignore_case) {
                theme.good
            } else {
                theme.bad
            }
        } else if masked {
            theme.dim
        } else if index == typed.len() {
            theme.accent
        } else {
            theme.fg
        };
        letters.push(BigLetter::new(color, masked && index >= typed.len()));
    }

    if let Some(lines) = bigtext::render_word(&word.word, &letters, max_width, max_height) {
        return lines;
    }

    // 大字字体不支持的字符（如带重音的单词）回退为普通文本
    let mut spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    for (index, character) in target.iter().enumerate() {
        let (text, color, bold) = if index < typed.len() {
            (
                typed[index].to_string(),
                if chars_match(typed[index], *character, ignore_case) {
                    theme.good
                } else {
                    theme.bad
                },
                true,
            )
        } else if masked {
            ("_".to_string(), theme.dim, false)
        } else if index == typed.len() {
            (character.to_string(), theme.accent, true)
        } else {
            (character.to_string(), theme.fg, false)
        };
        let mut style = Style::default().fg(color);
        if bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        spans.push(Span::styled(format!("{text} "), style));
    }
    vec![Line::from(spans)]
}

fn practice_hint(app: &App, session: &PracticeSession) -> String {
    if session.display.show_word_result
        && app
            .typing
            .is_word_correct(&crate::domain::typing::TypingContext {
                target: &session.current_word().word,
                practice_type: session.practice_type(),
                is_word_masked: true,
                show_word_result: true,
                settings: &PracticeSession::typing_settings(&app.boot.settings),
            })
    {
        return tr("press_space_continue");
    }
    match session.practice_type() {
        WordPracticeType::Identify => tr("choose_or_spell"),
        WordPracticeType::Dictation => {
            if session.display.show_word_result {
                tr("press_space_continue")
            } else {
                tr("press_space_dictation")
            }
        }
        WordPracticeType::Listen => {
            if session.display.show_word_result {
                tr("press_space_continue")
            } else {
                tr("type_word_hint")
            }
        }
        _ => tr("type_word_hint"),
    }
}

fn word_area(
    app: &App,
    session: &PracticeSession,
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    big: &[Line<'static>],
) {
    let word = session.current_word();
    let view = session.view_state();
    let mut lines: Vec<Line<'static>> = Vec::new();

    let phonetic = word.phonetic(app.boot.settings.sound_type == "uk");
    if !phonetic.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("/ {phonetic} /"),
            Style::default().fg(theme.dim),
        )));
    }
    // 状态徽标：本词的错误次数 + 是否已收藏。
    //
    // 收藏是「按了 Enter 画面上什么都没变」的典型：收藏表存在存档里，练习页
    // 既不推进到下一个词、也不改任何可见状态。把状态钉在单词上方（对齐上游
    // 单词下方的星标图标：未收藏空心、已收藏实心），配合操作时的 Toast，
    // 收藏与取消收藏都能当场看见。
    let mut badges: Vec<Span<'static>> = Vec::new();
    let wrong_times = session
        .data
        .wrong_times_map
        .get(&word.word)
        .copied()
        .unwrap_or(0);
    if wrong_times > 0 {
        badges.push(Span::styled(
            format!("错 {wrong_times} 次"),
            Style::default().fg(theme.bad),
        ));
    }
    if session.is_collect(&app.boot.base) {
        badges.push(Span::styled(
            "★ 已收藏",
            Style::default()
                .fg(theme.accent_alt)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let has_badges = !badges.is_empty();
    if has_badges {
        let mut spans: Vec<Span<'static>> = Vec::new();
        for (index, badge) in badges.into_iter().enumerate() {
            if index > 0 {
                spans.push(Span::styled("   ", Style::default().fg(theme.dim)));
            }
            spans.push(badge);
        }
        lines.push(Line::from(spans));
    }
    // 有徽标时不再留空行：徽标行顶替的正是原来「错 N 次」那一行，词区高度
    // 预算与改动前完全一致（最小终端 60×20 下大字不会被多挤掉一行）。
    if !phonetic.is_empty() && !has_badges {
        lines.push(Line::from(""));
    }
    lines.extend(big.iter().cloned());
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        practice_hint(app, session),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    )));

    if app.boot.settings.show_near_word && !view.is_word_masked {
        let previous = session
            .data
            .words
            .get(session.data.index.wrapping_sub(1))
            .filter(|_| session.data.index > 0)
            .map(|item| item.word.as_str())
            .unwrap_or("");
        let next = session
            .data
            .words
            .get(session.data.index + 1)
            .map(|item| item.word.as_str())
            .unwrap_or("");
        let mut parts: Vec<String> = Vec::new();
        if !previous.is_empty() {
            parts.push(format!("← {previous}"));
        }
        if !next.is_empty() {
            parts.push(format!("{next} →"));
        }
        if !parts.is_empty() {
            lines.push(Line::from(Span::styled(
                parts.join("        "),
                Style::default().fg(theme.dim),
            )));
        }
    }

    frame.render_widget(Paragraph::new(lines).alignment(Alignment::Center), area);
}

/// 词频对应的颜色：上游用透明度区分（生僻 0.6 / 次用 0.8 / 常用 1.0），
/// 终端没有透明度，改用主题色的深浅表达。
fn frequency_color(frequency: Option<i64>, theme: &Theme) -> Color {
    match frequency {
        Some(0) => theme.dim,
        Some(1) => theme.muted,
        _ => theme.fg,
    }
}

/// 释义：按词性分组，组内按词频倒序，组间按总词频倒序。
///
/// 对齐上游 `TranslationList.vue`：跳过「【名】」「（人名）」的条目，没有词性的
/// 释义单独成行。
fn translation_lines(word: &Word, theme: &Theme) -> Vec<(String, Color)> {
    let mut groups: Vec<(String, Vec<&crate::domain::types::Trans>)> = Vec::new();
    let mut no_pos: Vec<&crate::domain::types::Trans> = Vec::new();
    for item in &word.trans {
        if item.cn.contains("【名】") || item.cn.contains("（人名）") {
            continue;
        }
        if item.pos.is_empty() {
            no_pos.push(item);
            continue;
        }
        match groups.iter_mut().find(|(pos, _)| *pos == item.pos) {
            Some((_, items)) => items.push(item),
            None => groups.push((item.pos.clone(), vec![item])),
        }
    }
    for (_, items) in groups.iter_mut() {
        items.sort_by_key(|item| std::cmp::Reverse(item.frequency));
    }
    let total = |items: &Vec<&crate::domain::types::Trans>| {
        items.iter().filter_map(|item| item.frequency).sum::<i64>()
    };
    groups.sort_by_key(|(_, items)| std::cmp::Reverse(total(items)));

    let mut lines: Vec<(String, Color)> = Vec::new();
    if !no_pos.is_empty() {
        let text = no_pos
            .iter()
            .map(|item| item.cn.clone())
            .collect::<Vec<_>>()
            .join("  ");
        let color = frequency_color(no_pos.iter().filter_map(|item| item.frequency).max(), theme);
        lines.push((text, color));
    }
    for (pos, items) in groups {
        let text = items
            .iter()
            .map(|item| item.cn.clone())
            .collect::<Vec<_>>()
            .join("  ");
        let color = frequency_color(items.iter().filter_map(|item| item.frequency).max(), theme);
        lines.push((format!("{pos}  {text}"), color));
    }
    lines
}

/// 例句 / 短语：英文一行、中文一行。
fn sub_content_lines(
    items: &[crate::domain::types::WordSubContent],
    theme: &Theme,
) -> Vec<(String, Color)> {
    let mut content: Vec<(String, Color)> = Vec::new();
    for item in items.iter().take(2) {
        content.push((item.c.clone(), theme.fg));
        if !item.cn.is_empty() {
            content.push((item.cn.clone(), theme.dim));
        }
    }
    content
}

fn card_specs(app: &App, session: &PracticeSession, theme: &Theme) -> Vec<CardSpec> {
    if session.practice_type() == WordPracticeType::Identify && !session.display.show_word_result {
        return identify_specs(app, session, theme);
    }

    let word = session.current_word();
    let view = session.view_state();
    let mut cards: Vec<CardSpec> = Vec::new();

    if view.is_show_translate && !word.trans.is_empty() {
        let content = translation_lines(&word, theme);
        cards.push((" 释义 ".to_string(), content, 4));
    }

    if app.show_meta && !word.sentences.is_empty() {
        let content = sub_content_lines(&word.sentences, theme);
        cards.push((" 例句 ".to_string(), content, 4));
    }

    if app.show_meta && !word.phrases.is_empty() {
        let content = sub_content_lines(&word.phrases, theme);
        cards.push((" 短语 ".to_string(), content, 3));
    }

    if app.show_meta && !word.synos.is_empty() {
        let mut content: Vec<(String, Color)> = Vec::new();
        for syno in word.synos.iter().take(2) {
            let mut text = format!("{} {}", syno.pos, syno.cn);
            if !syno.ws.is_empty() {
                text.push_str(&format!("（{}）", syno.ws.join("、")));
            }
            content.push((text, theme.fg));
        }
        cards.push((" 近义词 ".to_string(), content, 3));
    }

    if app.show_meta && app.boot.settings.show_etymology_and_rel_words {
        let mut content: Vec<(String, Color)> = Vec::new();
        if let Some(etymology) = word.etymology.first() {
            content.push((format!("{}：{}", etymology.t, etymology.d), theme.dim));
        }
        if !word.rel_words.root.is_empty() {
            content.push((format!("词根：{}", word.rel_words.root), theme.dim));
        }
        for group in word.rel_words.rels.iter().take(1) {
            let words: Vec<String> = group
                .words
                .iter()
                .take(3)
                .map(|item| item.c.clone())
                .collect();
            if !words.is_empty() {
                content.push((format!("{} {}", group.pos, words.join("、")), theme.dim));
            }
        }
        if !content.is_empty() {
            cards.push((" 词源 ".to_string(), content, 3));
        }
    }

    // 单词笔记：练习页可显示与编辑
    if let Some(note) = app.boot.base.note_data.get(&word.word) {
        let text = note.replace('\n', " ");
        cards.push((" 笔记 ".to_string(), vec![(text, theme.accent_alt)], 2));
    }

    cards
}

fn render_cards(
    frame: &mut Frame,
    area: Rect,
    specs: &[CardSpec],
    inner_width: usize,
    theme: &Theme,
) {
    let mut y = area.y;
    let mut remaining = area.height;
    for (title, content, max_lines) in specs {
        if remaining < 3 {
            break;
        }
        let height = card_height(inner_width, content, *max_lines)
            .min(remaining)
            .max(3);
        let rect = Rect {
            x: area.x,
            y,
            width: area.width,
            height,
        };
        render_card(frame, rect, title, content, *max_lines, theme);
        y += height;
        remaining = remaining.saturating_sub(height);
    }
}

fn identify_specs(app: &App, session: &PracticeSession, theme: &Theme) -> Vec<CardSpec> {
    let Some(question) = session.question() else {
        return Vec::new();
    };
    let mut content: Vec<(String, Color)> = Vec::new();
    if app.boot.settings.show_word_question {
        for (index, candidate) in question.candidates.iter().enumerate() {
            let marker = ["A", "B", "C", "D"].get(index).copied().unwrap_or("?");
            let translation = candidate
                .word
                .trans
                .iter()
                .take(2)
                .map(|item| format!("{}{}", item.pos, item.cn))
                .collect::<Vec<_>>()
                .join("；");
            let selected = app.identify_select == Some(index);
            let color = if selected {
                if question.correct_index == index {
                    theme.good
                } else {
                    theme.bad
                }
            } else {
                theme.fg
            };
            let shown = if app.identify_select.is_some() {
                format!("    {}", candidate.word.word)
            } else {
                String::new()
            };
            content.push((format!("{marker}   {translation}{shown}"), color));
        }
    } else {
        content.push((
            "1 我认识    2 不认识    3 已掌握    或直接拼写".to_string(),
            theme.dim,
        ));
    }
    vec![(" 选择答案 ".to_string(), content, 4)]
}

fn card_height(inner_width: usize, content: &[(String, Color)], max_lines: usize) -> u16 {
    let total: usize = content
        .iter()
        .map(|(text, _)| wrap_text(text, inner_width).len())
        .sum();
    (total.min(max_lines) + 2) as u16
}

fn render_card(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    content: &[(String, Color)],
    max_lines: usize,
    theme: &Theme,
) {
    let inner_width = area.width.saturating_sub(3) as usize;
    // 同时受内容行数上限与卡片实际高度限制
    let capacity = max_lines.min(area.height.saturating_sub(2) as usize);
    let mut rendered: Vec<(String, Color)> = Vec::new();
    let mut total = 0usize;
    for (text, color) in content {
        for line in wrap_text(text, inner_width) {
            total += 1;
            if rendered.len() < capacity {
                rendered.push((format!(" {line}"), *color));
            }
        }
    }
    if total > rendered.len()
        && let Some(last) = rendered.last_mut()
    {
        last.0.push('…');
    }

    let lines: Vec<Line<'static>> = rendered
        .into_iter()
        .map(|(text, color)| Line::from(Span::styled(text, Style::default().fg(color))))
        .collect();
    frame.render_widget(Paragraph::new(lines).block(card_block(title, theme)), area);
}

fn card_block(title: &str, theme: &Theme) -> Block<'static> {
    practice_block(title, theme)
}

fn practice_block(title: &str, theme: &Theme) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border))
        .style(Style::default().bg(theme.panel))
        .title(Span::styled(
            title.to_string(),
            Style::default().fg(theme.dim),
        ))
}

/// 阶段条：每个节点一个名字 + 8 格进度条。
fn stage_line(stages: &[FlowProgressStage], theme: &Theme) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    if stages.is_empty() {
        spans.push(Span::styled("练习", Style::default().fg(theme.dim)));
    }
    for stage in stages {
        let color = if stage.active {
            theme.accent
        } else if stage.percentage >= 100 {
            theme.good
        } else {
            theme.dim
        };
        let name = if stage.name.is_empty() {
            String::from("练习")
        } else {
            stage.name.clone()
        };
        spans.push(Span::styled(format!("{name} "), Style::default().fg(color)));
        spans.extend(bar_spans(stage.percentage, 8, color, theme.dim));
        spans.push(Span::styled(
            format!(" {}%   ", stage.percentage),
            Style::default().fg(theme.dim),
        ));
    }
    Line::from(spans)
}

/// 底部阶段区：阶段条 + 动作按钮 + 操作提示 + toast。
///
/// 动作按钮要画成独立控件（不是一个折行字符串），所以这里先铺边框，再逐行
/// 画内容。按钮矩形来自 [`layout`]，与鼠标命中、键盘选中完全同源。
///
/// 按钮上的键名从键位表取，用户改绑后跟着变；按钮没覆盖到的键位（空格继续、
/// `? 帮助`）写在提示行里，与两个练习页共用的常量同源。
fn render_stage_progress(
    app: &App,
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    stages: &[FlowProgressStage],
    bar: Option<&ButtonBar>,
) {
    frame.render_widget(practice_block(" 阶段 ", theme), area);
    let inner = Rect::new(
        area.x + 1,
        area.y + 1,
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    );
    frame.render_widget(
        Paragraph::new(stage_line(stages, theme)),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    if let Some(bar) = bar {
        // 按钮没覆盖到的键位（继续 / 帮助）写在提示行；键名同样从键位表取。
        let tail = format!("空格 继续 · {} 帮助", crate::ui::TUI_HELP_KEY);
        typing_buttons::render(
            frame,
            app,
            theme,
            bar,
            app.typing_buttons(),
            app.typing_button,
            &tail,
        );
    }
    // toast 固定在最后一行：上面是阶段条与按钮条，不会和它抢位置。
    let toast_y = inner.bottom().saturating_sub(1);
    if toast_y > inner.y {
        frame.render_widget(
            Paragraph::new(toast_line(app, theme)),
            Rect::new(inner.x, toast_y, inner.width, 1),
        );
    }
}

fn render_word_list(
    app: &App,
    session: &PracticeSession,
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
) {
    let items: Vec<ratatui::widgets::ListItem> = session
        .data
        .words
        .iter()
        .enumerate()
        .map(|(index, word)| {
            let active = index == session.data.index;
            let excluded = session.data.exclude_words.contains(&word.word);
            let wrong = session
                .data
                .wrong_words
                .iter()
                .any(|item| item.word == word.word);
            let color = if active {
                theme.accent
            } else if wrong {
                theme.bad
            } else if excluded {
                theme.dim
            } else {
                theme.fg
            };
            let marker = if active { "▶" } else { " " };
            ratatui::widgets::ListItem::new(Line::from(Span::styled(
                format!("{marker} {:>3}. {}", index + 1, word.word),
                Style::default().fg(color),
            )))
        })
        .collect();
    let _ = app;
    frame.render_widget(
        ratatui::widgets::List::new(items).block(practice_block(" 词表 ", theme)),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CJK 词条按显示列数算：「中文」是 2 个字符、4 列。
    ///
    /// 用 `chars().count()` 时会得到 2，于是比 `max_letters_for_2x` 时误判
    /// 「放得下 2 倍大字」，实际渲染溢出到普通文本。
    #[test]
    fn longest_word_width_counts_cjk_as_two_columns() {
        let words = vec![Word::new("cat"), Word::new("中文")];
        assert_eq!(longest_word_width(&words), 4);
    }

    #[test]
    fn longest_word_width_is_zero_for_an_empty_round() {
        assert_eq!(longest_word_width(&[]), 0);
    }
}
