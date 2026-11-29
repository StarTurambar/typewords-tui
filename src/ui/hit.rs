//! 鼠标命中检测：只读布局，返回 Action。

use ratatui::layout::Rect;

use crate::app::{Action, App, Screen};
use crate::ui::shell::{self, Nav};

pub use super::target::Target;

/// 是否有弹层打开。
///
/// 全仓唯一实现：鼠标命中（本文件）、焦点让位（`ui::focus::enabled`）与
/// 渲染遮罩（`ui::render`）都读它。漏掉一个弹层，鼠标点击就会穿透到下层
/// 页面，把弹层里的编辑对象和下层光标搅乱；新增弹层时只改这里一处。
pub(crate) fn modal_open(app: &App) -> bool {
    app.confirm.is_some()
        || app.edit.is_some()
        || app.summary.is_some()
        || app.word_edit.is_some()
        || app.mode_picker.is_some()
        || app.group_picker.is_some()
        || app.collect_picker.is_some()
}

pub fn targets(app: &App, area: Rect) -> Vec<Target> {
    if modal_open(app) {
        return super::overlays::targets(app, area);
    }

    // 练习 / 跟打中的帮助页整屏显示（不画侧栏），命中区也要按整屏算。
    if app.screen == Screen::Help && app.in_typing_session() {
        return super::help::targets(app, super::help::fullscreen_content(area));
    }

    // 独占整屏的页面不画侧栏，也不能注册侧栏的命中区——
    // 否则点屏幕上根本没画东西的位置会触发「跳回主页」。
    if is_fullscreen(app.screen) {
        return match app.screen {
            Screen::Practice => super::practice::targets(app, area),
            Screen::ArticlePractice => super::articles::practice_targets(app, area),
            _ => Vec::new(),
        };
    }

    let shell = shell::layout(area, Nav::from_screen(app.screen));
    let mut targets = Vec::new();
    for (screen, rect) in &shell.nav_targets {
        targets.push(Target::new(*rect, Action::Navigate(*screen)));
    }
    if let Some(quit) = shell.quit_target {
        targets.push(Target::new(quit, Action::QuitRequest));
    }

    match app.screen {
        Screen::Home => targets.extend(super::home::targets(app, shell.content)),
        Screen::DictPicker => targets.extend(super::dict_picker::targets(app, shell.content)),
        Screen::Settings => targets.extend(super::settings::targets(app, shell.content)),
        Screen::AdvFsrs => targets.extend(super::adv_fsrs::targets(app, shell.content)),
        Screen::Shortcuts => targets.extend(super::shortcuts::targets(app, shell.content)),
        Screen::Words => targets.extend(super::words::targets(app, shell.content)),
        // 帮助页正文是只读说明，只有分页标签与右侧滚动条的轨道可点。
        //
        // 早期实现把整块内容区注册成 `HelpBack`：点终端窗口聚焦、点空白、
        // 点文字都会直接跳回主页，帮助页根本留不住——鼠标点击应当只作用于
        // 画出来的控件，和设置页 / 词库页的约定一致。键盘的「任意键返回」
        // 仍由 keymap 提供，不经过命中检测。
        Screen::Help => targets.extend(super::help::targets(app, shell.content)),
        Screen::Stats => targets.extend(super::stats::targets(app, shell.content)),
        Screen::Flows => targets.extend(super::flows::targets(app, shell.content)),
        Screen::Articles => targets.extend(super::articles::targets(app, shell.content)),
        Screen::WordTest => targets.extend(super::word_test::targets(app, shell.content)),
        Screen::Practice | Screen::ArticlePractice => {}
    }
    targets
}

/// 该页面是否独占整屏（不画侧栏 / 顶栏 / 底栏）。
///
/// 与 `Screen::content_kind` 是正交的两个维度：这里只回答「画不画外壳」，
/// 焦点导航问的是「内容区有没有页面光标」。单词测试页是现成的反例——套外壳
/// （不是整屏）但同样不参与焦点导航。
pub(crate) fn is_fullscreen(screen: Screen) -> bool {
    matches!(screen, Screen::Practice | Screen::ArticlePractice)
}

pub fn action_at(app: &App, area: Rect, column: u16, row: u16) -> Option<Action> {
    if modal_open(app) {
        return super::overlays::target_action(app, area, column, row);
    }
    targets(app, area)
        .into_iter()
        .find(|target| target.contains(column, row))
        .map(|target| target.action)
}

/// 滚轮 → 页面自己的滚动 / 光标动作。
///
/// 单栏页面只有一种滚动，不必看指针位置；文章页是双栏，指针在哪一栏就滚
/// 哪一栏（见 `ui::articles::wheel_action`）。
pub fn wheel_action(app: &App, area: Rect, column: u16, row: u16, delta: i32) -> Option<Action> {
    if modal_open(app) {
        return None;
    }
    match app.screen {
        Screen::DictPicker => Some(Action::DictMove(delta)),
        Screen::Settings => Some(Action::SettingsMove(delta)),
        Screen::Stats => Some(Action::StatsScroll(delta)),
        Screen::Help => Some(Action::HelpScroll(delta)),
        Screen::Words => Some(Action::WordsMove(delta)),
        Screen::Shortcuts => Some(Action::ShortcutMove(delta)),
        Screen::AdvFsrs => Some(Action::AdvFsrsMove(delta)),
        Screen::Flows => Some(Action::FlowMove(delta)),
        // 左右两栏的语义不同：左栏换书、右栏选文章。在这里一律按「换书」
        // 处理会让右侧列表的滚轮把整本书换掉，文章光标也跟着丢。
        Screen::Articles => {
            let shell = shell::layout(area, Nav::from_screen(app.screen));
            super::articles::wheel_action(shell.content, column, row, delta)
        }
        _ => None,
    }
}
