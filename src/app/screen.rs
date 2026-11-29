//! 页面分类：内容区到底能做什么。
//!
//! 「新增页面必改点」里大部分已经是穷尽 match（`keymap::screen_action`、
//! `ui::hit::targets`、`ui::mod::render`），编译器会拦住漏接；焦点这一侧过去
//! 靠 `ui::focus::supports_focus` 的白名单加各函数末尾的 `_ =>` 兜底，新增
//! `Screen` 变体时「白名单加了、方向键没接」不会报错，只会表现成「有焦点但
//! 方向键不动」，且现有测试不会红。
//!
//! 现在把分类收成这里的一张穷尽表：`Screen` 加变体时 `content_kind` 编译失败，
//! 焦点白名单、方向键移动与 Enter 激活三处全部从它派生，不再各维护一份名单。
//!
//! 这张表只回答「内容区能做什么」，**不回答「画不画外壳」**：单词测试页走
//! `shell::render`、会画侧栏，但内容区没有页面光标也不参与焦点导航，分类是
//! `NoPageFocus`；练习页与文章跟打页则是整屏且无焦点。外壳与否由
//! `ui::shell` 与 `ui::hit::is_fullscreen` 各自决定，是另一个正交维度
//! （练习 / 跟打中打开的整屏帮助是特例：整屏但不换 Screen）。

use super::Screen;

/// 内容区的交互种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentKind {
    /// 内容区没有页面光标，不参与两栏焦点导航（练习页 / 文章跟打 / 单词测试）。
    ///
    /// 只表示「焦点导航不管这一页」：其中练习页与文章跟打页整屏绘制，单词测试页
    /// 套外壳（画侧栏 / 顶栏 / 底栏），外壳与否见 `ui::hit::is_fullscreen`。
    NoPageFocus,
    /// 内容区是几何目标，方向键按视觉行分带移动（主页）。
    Targets,
    /// 内容区是页面自己的列表光标：↑ / ↓ 移动，Enter 激活。
    List(ListPage),
    /// 内容区是左右两栏列表：↑ / ↓ 在当前栏移动，← / → 换栏（文章页）。
    TwoPane,
    /// 内容区是日历 / 正文，方向键由页面自己解释（统计页）。
    Calendar,
    /// 内容区是只读正文：↑ / ↓ 滚动，Enter 返回（帮助页）。
    Scroll,
}

/// 内容区是「列表光标」的页面。
///
/// 每个变体对应一份页面自己的光标与 Enter 语义，`App::move_selection` 与
/// `App::activate_selection` 对它做穷尽 match——新增列表页必须同时接上这两处。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListPage {
    DictPicker,
    Settings,
    AdvFsrs,
    Flows,
    Words,
    Shortcuts,
}

impl Screen {
    /// 这个页面的内容区能做什么。
    pub fn content_kind(self) -> ContentKind {
        match self {
            Screen::Home => ContentKind::Targets,
            Screen::Articles => ContentKind::TwoPane,
            Screen::Stats => ContentKind::Calendar,
            Screen::Help => ContentKind::Scroll,
            Screen::DictPicker => ContentKind::List(ListPage::DictPicker),
            Screen::Settings => ContentKind::List(ListPage::Settings),
            Screen::AdvFsrs => ContentKind::List(ListPage::AdvFsrs),
            Screen::Flows => ContentKind::List(ListPage::Flows),
            Screen::Words => ContentKind::List(ListPage::Words),
            Screen::Shortcuts => ContentKind::List(ListPage::Shortcuts),
            // 内容区没有页面光标：练习页 / 文章跟打页整屏、单词测试页套外壳，
            // 三者都不参与焦点导航。
            Screen::Practice | Screen::WordTest | Screen::ArticlePractice => {
                ContentKind::NoPageFocus
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 全部 13 个屏幕。新增 `Screen` 变体时这里也要加，否则下面的表少一项；
    /// 真正的强制来自 `content_kind` 的穷尽 match（漏了变体编译不过）。
    const ALL: [(Screen, ContentKind); 13] = [
        (Screen::Home, ContentKind::Targets),
        (Screen::Practice, ContentKind::NoPageFocus),
        (Screen::WordTest, ContentKind::NoPageFocus),
        (Screen::Words, ContentKind::List(ListPage::Words)),
        (Screen::Articles, ContentKind::TwoPane),
        (Screen::ArticlePractice, ContentKind::NoPageFocus),
        (Screen::Flows, ContentKind::List(ListPage::Flows)),
        (Screen::DictPicker, ContentKind::List(ListPage::DictPicker)),
        (Screen::Stats, ContentKind::Calendar),
        (Screen::Settings, ContentKind::List(ListPage::Settings)),
        (Screen::Shortcuts, ContentKind::List(ListPage::Shortcuts)),
        (Screen::AdvFsrs, ContentKind::List(ListPage::AdvFsrs)),
        (Screen::Help, ContentKind::Scroll),
    ];

    #[test]
    fn content_kind_table_is_pinned() {
        for (screen, expected) in ALL {
            assert_eq!(screen.content_kind(), expected, "{screen:?} 的分类变了");
        }
    }

    /// 「不参与焦点导航」的页面就是这三个：期望值是独立列出来的，不是把
    /// `supports_focus` 的实现抄一遍——改分类表或改白名单都会红。
    ///
    /// 顺带守住另一个维度：单词测试页套外壳（`is_fullscreen` 为 false）但同样
    /// 无焦点，两个概念不要被后人合并。
    #[test]
    fn only_the_three_page_cursorless_pages_opt_out_of_focus() {
        let no_focus: Vec<Screen> = ALL
            .iter()
            .map(|(screen, _)| *screen)
            .filter(|screen| !crate::ui::focus::supports_focus(*screen))
            .collect();
        assert_eq!(
            no_focus,
            vec![Screen::Practice, Screen::WordTest, Screen::ArticlePractice]
        );
        assert!(
            !crate::ui::hit::is_fullscreen(Screen::WordTest),
            "单词测试页走 shell::render、会画侧栏，不是整屏页"
        );
    }
}
