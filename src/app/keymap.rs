//! 键位映射：非练习页与弹层只产出 Action，不直接改状态。

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{Action, App, FocusDir, Screen};
use crate::domain::shortcut::{BaseKey, ShortcutAction, ShortcutKey};

/// 把终端按键事件转成领域层的键位表示。
///
/// 无法映射的按键（功能键以外的修饰键、媒体键等）返回 `None`。
pub fn to_shortcut_key(key: KeyEvent) -> Option<ShortcutKey> {
    let base = match key.code {
        KeyCode::Char(' ') => BaseKey::Space,
        // 上游 `getShortcutKey` 把字母统一大写，键位表沿用同一约定
        KeyCode::Char(character) => BaseKey::Char(character.to_ascii_uppercase()),
        KeyCode::Enter => BaseKey::Enter,
        KeyCode::Esc => BaseKey::Esc,
        KeyCode::Tab => BaseKey::Tab,
        KeyCode::Backspace => BaseKey::Backspace,
        KeyCode::Delete => BaseKey::Delete,
        KeyCode::Insert => BaseKey::Insert,
        KeyCode::Left => BaseKey::Left,
        KeyCode::Right => BaseKey::Right,
        KeyCode::Up => BaseKey::Up,
        KeyCode::Down => BaseKey::Down,
        KeyCode::Home => BaseKey::Home,
        KeyCode::End => BaseKey::End,
        KeyCode::PageUp => BaseKey::PageUp,
        KeyCode::PageDown => BaseKey::PageDown,
        KeyCode::F(number) => BaseKey::F(number),
        _ => return None,
    };
    Some(ShortcutKey {
        ctrl: key.modifiers.contains(KeyModifiers::CONTROL),
        alt: key.modifiers.contains(KeyModifiers::ALT),
        shift: key.modifiers.contains(KeyModifiers::SHIFT),
        key: base,
    })
}

pub fn overlay_action(app: &App, key: KeyEvent) -> Option<Action> {
    if app.edit.is_some() {
        return edit_action(key);
    }
    if app.confirm.is_some() {
        return confirm_action(key);
    }
    if app.summary.is_some() {
        return summary_action(key);
    }
    if app.mode_picker.is_some() {
        return mode_action(key);
    }
    if app.group_picker.is_some() {
        return group_action(key);
    }
    if app.collect_picker.is_some() {
        return collect_action(key);
    }
    if app.word_edit.is_some() {
        return word_edit_action(key);
    }
    None
}

fn word_edit_action(key: KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Esc => Some(Action::WordsEditCancel),
        KeyCode::Enter => Some(Action::WordsEditSave),
        KeyCode::Tab | KeyCode::Down => Some(Action::WordsEditField(1)),
        KeyCode::BackTab | KeyCode::Up => Some(Action::WordsEditField(-1)),
        KeyCode::Backspace => Some(Action::WordsEditBackspace),
        // 带 Ctrl / Alt 的组合键不是文本输入：`Ctrl+C` 会被终端报成
        // `Char('c')`，不加判断就会把字母 c 写进词条。
        KeyCode::Char(character) if !has_command_modifier(key) => {
            Some(Action::WordsEditChar(character))
        }
        _ => None,
    }
}

fn collect_action(key: KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => Some(Action::CollectCancel),
        KeyCode::Up | KeyCode::Char('k') => Some(Action::CollectMove(-1)),
        KeyCode::Down | KeyCode::Char('j') => Some(Action::CollectMove(1)),
        KeyCode::Enter => Some(Action::CollectSelect),
        _ => None,
    }
}

/// 词条管理页的键位。
///
/// 搜索框有焦点时普通按键输入搜索词，`Esc` 结束搜索；没有焦点时按键是动作。
fn words_action(app: &App, key: KeyEvent) -> Option<Action> {
    if app.words_search_focus {
        return match key.code {
            KeyCode::Esc => Some(Action::WordsSearchToggle),
            KeyCode::Backspace => Some(Action::WordsSearchBackspace),
            // 组合键不是搜索词：`Ctrl+C` 会被终端报成 `Char('c')`。
            KeyCode::Char(character) if !has_command_modifier(key) => {
                Some(Action::WordsSearchChar(character))
            }
            _ => None,
        };
    }
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => Some(Action::Back),
        KeyCode::Up | KeyCode::Char('k') => Some(Action::SelectUp),
        KeyCode::Down | KeyCode::Char('j') => Some(Action::SelectDown),
        KeyCode::PageUp => Some(Action::WordsMove(-10)),
        KeyCode::PageDown => Some(Action::WordsMove(10)),
        KeyCode::Home => Some(Action::WordsMove(-100_000)),
        KeyCode::End => Some(Action::WordsMove(100_000)),
        KeyCode::Enter => Some(Action::SelectActivate),
        KeyCode::Char(' ') => Some(Action::WordsToggleMark(
            app.filtered_word_indices()
                .get(app.words_cursor)
                .copied()
                .unwrap_or(usize::MAX),
        )),
        KeyCode::Char('/') => Some(Action::WordsSearchToggle),
        KeyCode::Char('a') => Some(Action::WordsAdd),
        KeyCode::Char('d') => Some(Action::WordsDelete),
        KeyCode::Char('1') => Some(Action::WordsMarkKnow),
        KeyCode::Char('2') => Some(Action::WordsMarkMastered),
        KeyCode::Char('3') => Some(Action::WordsMarkUnknown),
        KeyCode::Char('c') => Some(Action::WordsCopyDict),
        KeyCode::Char('o') => Some(Action::WordsSort),
        KeyCode::Char('n') => Some(Action::WordsNewDict),
        _ => None,
    }
}

fn mode_action(key: KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => Some(Action::ModeCancel),
        KeyCode::Up | KeyCode::Char('k') => Some(Action::ModeMove(-1)),
        KeyCode::Down | KeyCode::Char('j') => Some(Action::ModeMove(1)),
        KeyCode::Enter => Some(Action::ModeSelect),
        _ => None,
    }
}

fn group_action(key: KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => Some(Action::GroupCancel),
        KeyCode::Up | KeyCode::Char('k') => Some(Action::GroupMove(-1)),
        KeyCode::Down | KeyCode::Char('j') => Some(Action::GroupMove(1)),
        KeyCode::PageUp => Some(Action::GroupMove(-10)),
        KeyCode::PageDown => Some(Action::GroupMove(10)),
        KeyCode::Home => Some(Action::GroupMove(-1000)),
        KeyCode::End => Some(Action::GroupMove(1000)),
        KeyCode::Enter => Some(Action::GroupSelect),
        _ => None,
    }
}

fn edit_action(key: KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Esc => Some(Action::EditCancel),
        KeyCode::Enter => Some(Action::EditSave),
        KeyCode::Backspace => Some(Action::EditBackspace),
        // 是否只接受数字由 apply_action 按编辑目标判断。
        // `Ctrl+C` 会被终端报成 `Char('c')`，因此组合键不能当文本。
        KeyCode::Char(character) if !character.is_control() && !has_command_modifier(key) => {
            Some(Action::EditChar(character))
        }
        _ => None,
    }
}

/// 是否是带 `Ctrl` / `Alt` 的组合键。
///
/// 终端把 `Ctrl+C` 报成 `Char('c')` + `CONTROL` 修饰位——只看
/// `KeyCode::Char` 分支会把组合键误当成普通字母。输入类弹层必须用
/// 它把组合键挡在外面。
fn has_command_modifier(key: KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) || key.modifiers.contains(KeyModifiers::ALT)
}

/// 确认弹层的键位：方向键 / `Tab` 在「确认 / 取消」之间移动选中，
/// `Enter` 执行选中的按钮；`y` / `n` 保留为直接确认 / 取消的快捷键。
///
/// 修复前这里只有「`y` / `Enter` 确认、其它任意键取消」——方向键会直接把
/// 弹层取消掉，用户感觉「方向键选中不了按钮」。
fn confirm_action(key: KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Left | KeyCode::Up | KeyCode::BackTab => Some(Action::ConfirmMove(-1)),
        KeyCode::Right | KeyCode::Down | KeyCode::Tab => Some(Action::ConfirmMove(1)),
        // `j` / `k` 是全站通用的 ↑/↓ 别名：弹层里按它们应该换选中，
        // 而不是落进「其它任意键 → 取消」。
        KeyCode::Char('k') => Some(Action::ConfirmMove(-1)),
        KeyCode::Char('j') => Some(Action::ConfirmMove(1)),
        KeyCode::Enter | KeyCode::Char(' ') => Some(Action::ConfirmActivate),
        KeyCode::Char('y') | KeyCode::Char('Y') => Some(Action::ConfirmAccept),
        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => Some(Action::ConfirmCancel),
        // 其余按键维持「任意键取消」的旧语义：弹层里没有输入语义，
        // 乱按不该把危险操作执行掉。
        _ => Some(Action::ConfirmCancel),
    }
}

/// 结算弹层的键位：方向键 / `Tab` 在三个按钮之间移动选中，`Enter` 执行选中的
/// 按钮；`r` / `q` 保留为「重学 / 重打本篇」「主页」的快捷键。
fn summary_action(key: KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Left | KeyCode::Up | KeyCode::BackTab => Some(Action::SummaryMove(-1)),
        KeyCode::Right | KeyCode::Down | KeyCode::Tab => Some(Action::SummaryMove(1)),
        KeyCode::Char('k') => Some(Action::SummaryMove(-1)),
        KeyCode::Char('j') => Some(Action::SummaryMove(1)),
        KeyCode::Enter | KeyCode::Char(' ') => Some(Action::SummaryActivate),
        KeyCode::Char('r') => Some(Action::SummaryRelearn),
        KeyCode::Char('q') | KeyCode::Esc => Some(Action::SummaryHome),
        _ => None,
    }
}

/// 单词测试页的键位。
///
/// 走键位表（`ChooseA`~`ChooseD` / `WordTestingNext` /
/// `PlayWordPronunciation`），用户改绑后新键位同样生效。默认绑定是 `1`~`4`、
/// 空格与 `Ctrl+P`，与上游 `words-test/[id].vue` 一致。
fn word_test_shortcut_action(app: &App, key: KeyEvent) -> Option<Action> {
    let shortcut = to_shortcut_key(key)?;
    for action in app.shortcuts.actions_for(&shortcut) {
        let action = match action {
            ShortcutAction::ChooseA => Action::WordTestChoose(0),
            ShortcutAction::ChooseB => Action::WordTestChoose(1),
            ShortcutAction::ChooseC => Action::WordTestChoose(2),
            ShortcutAction::ChooseD => Action::WordTestChoose(3),
            ShortcutAction::WordTestingNext => Action::WordTestNext,
            ShortcutAction::PlayWordPronunciation => Action::WordTestSpeak,
            _ => continue,
        };
        return Some(action);
    }
    None
}

/// 所有套外壳页面共用的方向键 / Tab / Enter 焦点语义。
///
/// 返回 None 表示按键不属于焦点导航，继续交给页面自己的键位表。
/// 练习页、文章跟打页、单词测试页不在 `ui::focus` 的支持范围内，因此不受影响。
fn focus_action(app: &App, key: KeyEvent) -> Option<Action> {
    if !crate::ui::focus::enabled(app) {
        return None;
    }
    let plain = !has_command_modifier(key);
    match key.code {
        KeyCode::Up => Some(Action::FocusMove(FocusDir::Up)),
        KeyCode::Down => Some(Action::FocusMove(FocusDir::Down)),
        KeyCode::Left => Some(Action::FocusMove(FocusDir::Left)),
        KeyCode::Right => Some(Action::FocusMove(FocusDir::Right)),
        KeyCode::Char('k') | KeyCode::Char('K') if plain => Some(Action::FocusMove(FocusDir::Up)),
        KeyCode::Char('j') | KeyCode::Char('J') if plain => Some(Action::FocusMove(FocusDir::Down)),
        KeyCode::Tab | KeyCode::BackTab => Some(Action::SwitchFocusPane),
        KeyCode::Enter => Some(Action::ActivateFocus),
        _ => None,
    }
}

/// 帮助页的分页键：`←` / `→`（`h` / `l` 别名）在三个分页间移动，到边停住。
///
/// 分页是帮助页自己的横向操作，优先于通用焦点导航——否则 `←` / `→` 会被
/// 焦点模型解释成「移动选中 / 跨栏」，用户看不出帮助页还有另外两页。
///
/// 焦点在导航栏时例外：窄屏顶栏靠 `←` / `→` 换页签，宽屏 `→` 用于回到
/// 内容区；若这里继续拦截，帮助页里一旦 Tab 进导航栏就无法再移动选中。
/// 此时只保留 `h` / `l` 别名切分页。
///
/// 分页到边的那一下不归本函数：`screen_action` 先用 `help_tab_at_edge` 判断，
/// 放行给焦点模型，`←` 才能像其它页面一样从内容区最左回到侧栏。
fn help_tab_action(app: &App, key: KeyEvent) -> Option<Action> {
    // 带 Ctrl / Alt 的箭头 / h / l 不当作分页：练习中打开的整屏帮助里
    // 「任意键返回」应继续生效（Alt+←/→ 是练习页的上下组键）。
    if has_command_modifier(key) {
        return None;
    }
    if crate::ui::focus::pane(app) == Some(crate::ui::focus::Pane::Nav) {
        return match key.code {
            KeyCode::Char('h') => Some(Action::HelpSelectTab(app.help_tab.prev())),
            KeyCode::Char('l') => Some(Action::HelpSelectTab(app.help_tab.next())),
            _ => None,
        };
    }
    match key.code {
        KeyCode::Left | KeyCode::Char('h') => Some(Action::HelpSelectTab(app.help_tab.prev())),
        KeyCode::Right | KeyCode::Char('l') => Some(Action::HelpSelectTab(app.help_tab.next())),
        _ => None,
    }
}

/// 分页是否已经到边（第一页再 `←`、最后一页再 `→`）。
///
/// 到边时这两下方向键不属于分页条：要留给焦点模型做「内容区 ↔ 导航栏」的
/// 跨界，否则帮助页的 `←` 永远回不到侧栏——其它页面在内容区最左按 `←`
/// 就进侧栏，帮助页却像被卡住。只认裸箭头：`h` / `l` 不是焦点键，到边
/// 仍要吞掉，不能落到「任意键返回」。
fn help_tab_at_edge(app: &App, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Left => app.help_tab.prev() == app.help_tab,
        KeyCode::Right => app.help_tab.next() == app.help_tab,
        _ => false,
    }
}

pub fn screen_action(app: &App, key: KeyEvent) -> Option<Action> {
    // 练习 / 跟打中打开的帮助页是整屏只读页：分页与滚动之外任意键返回。
    if app.screen == Screen::Help && app.in_typing_session() {
        if let Some(action) = help_tab_action(app, key) {
            return Some(action);
        }
        return match key.code {
            KeyCode::Up | KeyCode::Char('k') => Some(Action::HelpScroll(-1)),
            KeyCode::Down | KeyCode::Char('j') => Some(Action::HelpScroll(1)),
            KeyCode::PageUp => Some(Action::HelpScroll(-5)),
            KeyCode::PageDown => Some(Action::HelpScroll(5)),
            _ => Some(Action::HelpBack),
        };
    }
    // 菜单帮助页不在练习中：`←` / `→` 切分页，方向键 / Tab / Enter 走统一的
    // 焦点语义，其余按键保持「任意键返回」（数字键也返回，不切页）。
    if app.screen == Screen::Help {
        // 分页已经到边时这一下 `←` / `→` 不再属于分页条：交给下面的焦点模型，
        // 宽屏内容区最左再按 `←` 就能回侧栏（与其它页面「到左边缘 `←` 进侧栏」
        // 同一套语义）。整屏帮助没有侧栏，到边仍由 `help_tab_action` 吞掉。
        //
        // 焦点导航被暂时让位时（词条搜索框仍有焦点等 `focus::enabled` 为假
        // 的状态）不能放行：`focus_action` 返回 None，末尾的 `HelpBack` 兜底
        // 会把边上的 `←` / `→` 变成退出帮助页；此时仍按分页键吞掉。
        let edge_belongs_to_focus = help_tab_at_edge(app, key) && crate::ui::focus::enabled(app);
        if !edge_belongs_to_focus && let Some(action) = help_tab_action(app, key) {
            return Some(action);
        }
        return match key.code {
            KeyCode::PageUp => Some(Action::HelpScroll(-5)),
            KeyCode::PageDown => Some(Action::HelpScroll(5)),
            _ => focus_action(app, key).or(Some(Action::HelpBack)),
        };
    }

    // 数字切页只在没有会话、且当前页不占用数字键时生效
    let digits_are_page_switches = matches!(
        app.screen,
        Screen::Home | Screen::DictPicker | Screen::Stats | Screen::Settings | Screen::Articles
    );
    if app.session.is_none()
        && digits_are_page_switches
        && key.modifiers.is_empty()
        && let KeyCode::Char(character @ '1'..='6') = key.code
    {
        let screen = match character {
            '1' => Screen::Home,
            '2' => Screen::Articles,
            '3' => Screen::DictPicker,
            '4' => Screen::Stats,
            '5' => Screen::Help,
            _ => Screen::Settings,
        };
        return Some(Action::Navigate(screen));
    }

    // 统一的焦点键：方向键移动选中、Tab 换栏、Enter 触发。各页面只需保留
    // 自己的特有键位（词库 +/-、统计翻页、设置空格……）。
    if let Some(action) = focus_action(app, key) {
        return Some(action);
    }

    match app.screen {
        Screen::Home => match key.code {
            KeyCode::Esc => Some(Action::ClearFocus),
            KeyCode::Char('f') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                Some(Action::OpenFlows)
            }
            KeyCode::Char('f') => Some(Action::StartFreePractice),
            KeyCode::Char('d') => Some(Action::Navigate(Screen::DictPicker)),
            KeyCode::Char('s') => Some(Action::Navigate(Screen::Settings)),
            KeyCode::Char('t') => Some(Action::Navigate(Screen::Stats)),
            KeyCode::Char('m') => Some(Action::OpenModePicker),
            KeyCode::Char('a') => Some(Action::OpenArticles),
            KeyCode::Char('?') => Some(Action::Navigate(Screen::Help)),
            KeyCode::Char('q') => Some(Action::QuitRequest),
            KeyCode::Char('+') | KeyCode::Char('=') => Some(Action::AdjustDaily(5)),
            KeyCode::Char('-') => Some(Action::AdjustDaily(-5)),
            _ => None,
        },
        // 列表 / 卡片型页面：方向键与 Enter 已由 focus_action 接管，
        // 这里只留页面特有操作。
        Screen::DictPicker => match key.code {
            KeyCode::Esc | KeyCode::Char('q') => Some(Action::Back),
            KeyCode::Char('+') | KeyCode::Char('=') => Some(Action::AdjustDaily(5)),
            KeyCode::Char('-') => Some(Action::AdjustDaily(-5)),
            KeyCode::Char('w') => Some(Action::OpenSelectedWords),
            KeyCode::Char('a') => Some(Action::OpenArticles),
            KeyCode::Char('n') => Some(Action::WordsNewDict),
            _ => None,
        },
        Screen::Stats => match key.code {
            KeyCode::Esc | KeyCode::Char('q') => Some(Action::Back),
            KeyCode::PageUp => Some(Action::StatsScroll(-5)),
            KeyCode::PageDown => Some(Action::StatsScroll(5)),
            KeyCode::Char(',') => Some(Action::StatsMonthMove(-1)),
            KeyCode::Char('.') => Some(Action::StatsMonthMove(1)),
            KeyCode::Char('v') => Some(Action::StatsToggleView),
            _ => None,
        },
        Screen::Settings => match key.code {
            KeyCode::Esc | KeyCode::Char('q') => Some(Action::Back),
            // 空格是设置页的附加「修改」键：与 Enter 走同一个焦点动作，
            // 焦点在导航栏时就是切换页面，不会隔着焦点去改下面的设置项。
            KeyCode::Char(' ') => Some(Action::ActivateFocus),
            _ => None,
        },
        Screen::Flows => match key.code {
            KeyCode::Esc => {
                if app.flow_editing {
                    Some(Action::FlowEdit)
                } else {
                    Some(Action::Back)
                }
            }
            // Tab 已改为换栏，流程编辑的「下一个节点」换到 `]`。
            KeyCode::Char(']') => Some(Action::FlowNextNode),
            // 新建副本 / 删除流程都会改「启用中的流程」并落盘；编辑态下它们是
            // 误按（编辑键位里没有），放过去会静默换掉正在编辑的对象。
            KeyCode::Char('n') if !app.flow_editing => Some(Action::FlowDuplicate),
            KeyCode::Char('e') => Some(Action::FlowEdit),
            KeyCode::Delete if !app.flow_editing => Some(Action::FlowDelete),
            // h / l：在当前节点内左右移动步骤光标（节点光标由 ↑/↓ 移动）。
            KeyCode::Char('h') if app.flow_editing => Some(Action::FlowStepMove(-1)),
            KeyCode::Char('l') if app.flow_editing => Some(Action::FlowStepMove(1)),
            KeyCode::Char('a') if app.flow_editing => Some(Action::FlowAddStep),
            KeyCode::Char('d') if app.flow_editing => Some(Action::FlowRemoveStep),
            KeyCode::Char('s') if app.flow_editing => Some(Action::FlowToggleShuffle),
            KeyCode::Char('g') if app.flow_editing => Some(Action::FlowToggleWordLoop),
            _ => None,
        },
        // 文章页双栏：←/→ 在书本栏与文章栏之间切换；到左栏最左边再 ← 进导航栏。
        Screen::Articles => match key.code {
            KeyCode::Esc | KeyCode::Char('q') => Some(Action::Back),
            _ => None,
        },
        // 跟打页的按键不走 Action：它和练习页一样是高频键入路径，
        // 由 `App::on_article_practice_key` 直接分流（键位表 → TUI 键位 → 输入）。
        Screen::ArticlePractice => None,
        Screen::Words => words_action(app, key),
        Screen::WordTest => match key.code {
            KeyCode::Esc | KeyCode::Char('q') => Some(Action::WordTestExit),
            _ => word_test_shortcut_action(app, key),
        },
        // 高级 FSRS 子屏：方向键 / Enter 走统一的焦点语义（见 focus_action），
        // 这里只留翻页与空格「修改」。
        Screen::AdvFsrs => match key.code {
            KeyCode::Esc | KeyCode::Char('q') => Some(Action::Back),
            KeyCode::Char(' ') => Some(Action::ActivateFocus),
            KeyCode::PageUp => Some(Action::AdvFsrsMove(-10)),
            KeyCode::PageDown => Some(Action::AdvFsrsMove(10)),
            KeyCode::Home => Some(Action::AdvFsrsMove(-1000)),
            KeyCode::End => Some(Action::AdvFsrsMove(1000)),
            _ => None,
        },
        Screen::Shortcuts => match key.code {
            KeyCode::Esc | KeyCode::Char('q') => Some(Action::Back),
            KeyCode::PageUp => Some(Action::ShortcutMove(-10)),
            KeyCode::PageDown => Some(Action::ShortcutMove(10)),
            KeyCode::Home => Some(Action::ShortcutMove(-100)),
            KeyCode::End => Some(Action::ShortcutMove(100)),
            KeyCode::Char(' ') => Some(Action::ActivateFocus),
            KeyCode::Delete => Some(Action::ShortcutClear),
            KeyCode::Char('r') => Some(Action::ShortcutReset),
            KeyCode::Char('R') => Some(Action::ShortcutResetAll),
            _ => None,
        },
        // 不可达：帮助页在上面两个 `Screen::Help` 分支里已经无条件 `return`，
        // 键位全在那里。保留这一行只为让 match 保持穷尽——新增 `Screen` 变体时
        // 编译器会在这里报错，逼你确认新页面走不走 `screen_action`。
        // 想给帮助页加键，请改上面两个分支；改这里不会有任何效果。
        Screen::Help => Some(Action::HelpBack),
        Screen::Practice => None,
    }
}
